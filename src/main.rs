//! A small command-line client for the Iris kernel.

#[path = "cli/render.rs"]
mod render;
#[path = "cli/screen.rs"]
mod screen;

use std::io::{BufRead, IsTerminal};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use crossterm::event::{
    DisableBracketedPaste, EnableBracketedPaste, Event as TermEvent, KeyCode, KeyEventKind,
    KeyModifiers,
};
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::mpsc::{self, UnboundedSender};

use iris::agent::{Agent, AgentOptions, CompactError};
use iris::ask::{AskKind, Reply};
use iris::chatgpt::{Account, Key};
use iris::config::{Auth, Config};
use iris::control::Control;
use iris::event::Event;
use iris::home::Home;
use iris::store::{NewSession, Session};
use iris::tools::{self, Toolbox};

use render::{Piece, Renderer, Style};
use screen::Screen;

const HELP: &str = "\
Usage: iris [options]

  --provider <name>   A provider from config.toml
  --model <id>        Override the provider's model
  --cwd <dir>         Work in this directory (default: the current one)
  --no-folder         Work in a new folder under ~/.iris/workspaces
  --resume <id|last>  Continue a session
  -h, --help          Show this help
  -V, --version       Show the version

Keys: Enter sends (steers a running turn), Tab queues, Esc stops,
Up on an empty line takes back an unsent message, Ctrl+C stops or quits.
Commands: /compact  /status  /stop  /queue <text>  /back  /help  /quit
Any other message is sent instead of an answer.

Data lives in $IRIS_HOME, or ~/.iris. Configure providers in config.toml:

  default = \"claude\"

  [providers.claude]
  protocol = \"anthropic\"   # anthropic, openai-responses, openai-chat, gemini
  base_url = \"https://api.anthropic.com/v1\"
  model = \"<model id>\"
  api_key_env = \"ANTHROPIC_API_KEY\"
";

#[derive(Default)]
struct Args {
    provider: Option<String>,
    model: Option<String>,
    cwd: Option<PathBuf>,
    no_folder: bool,
    resume: Option<String>,
}

fn parse_args(mut list: impl Iterator<Item = String>) -> Result<Option<Args>, String> {
    let mut args = Args::default();
    while let Some(flag) = list.next() {
        let mut value = || list.next().ok_or_else(|| format!("{flag} needs a value"));
        match flag.as_str() {
            "--provider" => args.provider = Some(value()?),
            "--model" => args.model = Some(value()?),
            "--cwd" => args.cwd = Some(value()?.into()),
            "--resume" => args.resume = Some(value()?),
            "--no-folder" => args.no_folder = true,
            "-h" | "--help" => {
                print!("{HELP}");
                return Ok(None);
            }
            "-V" | "--version" => {
                println!("iris {}", env!("CARGO_PKG_VERSION"));
                return Ok(None);
            }
            other => return Err(format!("unknown option {other} (see --help)")),
        }
    }
    if args.no_folder && args.cwd.is_some() {
        return Err("--no-folder and --cwd cannot be used together".into());
    }
    if args.resume.is_some() && (args.no_folder || args.cwd.is_some()) {
        return Err("a resumed session keeps its own folder".into());
    }
    Ok(Some(args))
}

enum Work {
    Run,
    Compact,
}

async fn work(mut agent: Agent, control: Control, mut queue: mpsc::UnboundedReceiver<Work>) {
    let mut changes = control.watch_pending();
    loop {
        let item = tokio::select! {
            item = queue.recv() => match item {
                Some(item) => item,
                None => break,
            },
            // News of a background task starts a turn by itself.
            changed = changes.changed() => {
                if changed.is_err() {
                    break;
                }
                Work::Run
            }
        };
        match item {
            Work::Run => {}
            Work::Compact => {
                if let Err(CompactError::Failed(reason)) = agent.compact_now().await {
                    eprintln!("compaction failed: {reason}\r");
                }
            }
        }
        if control.has_pending() || control.wake_due() || matches!(item, Work::Compact) {
            agent.run_pending().await;
        }
    }
}

/// What the input side needs.
struct Input {
    control: Control,
    work: UnboundedSender<Work>,
    toolbox: Arc<Toolbox>,
    status: String,
}

enum After {
    Continue,
    Quit,
}

impl Input {
    fn submit(&self, text: String, screen: &mut Screen) -> std::io::Result<After> {
        let say = |screen: &mut Screen, text: String| screen.remark(&text);
        match text.trim() {
            "" => {}
            answer if self.answer(answer) => {}
            "/quit" | "/exit" => return Ok(After::Quit),
            "/help" => say(screen, HELP.into())?,
            "/stop" => self.control.stop(),
            "/compact" => {
                let _ = self.work.send(Work::Compact);
            }
            "/back" => match self.control.take_back() {
                Some(message) => say(screen, format!("[took back: {}]", message.shown()))?,
                None => say(screen, "[nothing to take back]".into())?,
            },
            "/status" => {
                let mut status = self.status.clone();
                for line in self.toolbox.tasks.running_lines() {
                    status.push_str(&format!("\nrunning {line}"));
                }
                say(screen, status)?;
            }
            other => {
                if let Some(queued) = other.strip_prefix("/queue ") {
                    self.queue(queued.to_string(), screen)?;
                } else {
                    if self.control.is_running() {
                        say(screen, format!("[steering: {text}]"))?;
                    }
                    self.control.steer(text);
                    let _ = self.work.send(Work::Run);
                }
            }
        }
        Ok(After::Continue)
    }

    /// Takes `text` as the answer to a waiting question, if it is one.
    fn answer(&self, text: &str) -> bool {
        let gate = self.control.gate();
        let Some(ask) = gate.pending().into_iter().next() else {
            return false;
        };
        let reply = match (&ask.kind, text) {
            (AskKind::Question { questions }, text) if !text.starts_with('/') => {
                // A number picks an option; anything else is the answer.
                let chosen = text
                    .parse::<usize>()
                    .ok()
                    .and_then(|n| n.checked_sub(1))
                    .and_then(|n| questions.first()?.options.get(n))
                    .map_or_else(|| text.to_string(), |option| option.label.clone());
                Reply::Answers {
                    answers: vec![vec![chosen]],
                }
            }
            _ => return false,
        };
        gate.reply(&ask.id, reply)
    }

    fn queue(&self, text: String, screen: &mut Screen) -> std::io::Result<()> {
        if self.control.is_running() {
            screen.remark(&format!("[queued: {text}]"))?;
        }
        self.control.queue(text);
        let _ = self.work.send(Work::Run);
        Ok(())
    }

    fn key(
        &self,
        code: KeyCode,
        modifiers: KeyModifiers,
        screen: &mut Screen,
    ) -> std::io::Result<After> {
        let control_key = modifiers.contains(KeyModifiers::CONTROL);
        match code {
            KeyCode::Char('c') if control_key => {
                if self.control.is_running() {
                    self.control.stop();
                } else if screen.input.is_empty() {
                    return Ok(After::Quit);
                } else {
                    screen.take_input();
                }
            }
            KeyCode::Char('d') if control_key && screen.input.is_empty() => return Ok(After::Quit),
            KeyCode::Char('u') if control_key => {
                screen.take_input();
            }
            KeyCode::Char('j') if control_key => screen.insert("\n"),
            KeyCode::Char(c) if !control_key => screen.insert(&c.to_string()),
            KeyCode::Backspace => screen.backspace(),
            KeyCode::Left => screen.move_left(),
            KeyCode::Right => screen.move_right(),
            KeyCode::Enter => {
                let text = screen.take_input();
                return self.submit(text, screen);
            }
            KeyCode::Tab => {
                let text = screen.take_input();
                if !text.trim().is_empty() {
                    self.queue(text, screen)?;
                }
            }
            KeyCode::Esc => self.control.stop(),
            KeyCode::Up if screen.input.is_empty() => {
                if let Some(message) = self.control.take_back() {
                    screen.set_input(message.shown());
                }
            }
            _ => {}
        }
        screen.refresh()?;
        Ok(After::Continue)
    }
}

enum Source {
    Key(TermEvent),
    Line(String),
    Closed,
}

fn read_input(interactive: bool) -> mpsc::UnboundedReceiver<Source> {
    let (sender, receiver) = mpsc::unbounded_channel();
    std::thread::spawn(move || {
        if interactive {
            while let Ok(event) = crossterm::event::read() {
                if sender.send(Source::Key(event)).is_err() {
                    return;
                }
            }
        } else {
            for line in std::io::stdin().lock().lines() {
                let Ok(line) = line else { break };
                if sender.send(Source::Line(line)).is_err() {
                    return;
                }
            }
        }
        let _ = sender.send(Source::Closed);
    });
    receiver
}

/// Restores the terminal however the program leaves.
struct RawMode;

impl RawMode {
    fn enter() -> std::io::Result<RawMode> {
        crossterm::terminal::enable_raw_mode()?;
        let _ = crossterm::execute!(std::io::stdout(), EnableBracketedPaste);
        Ok(RawMode)
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        let _ = crossterm::execute!(std::io::stdout(), DisableBracketedPaste);
        let _ = crossterm::terminal::disable_raw_mode();
    }
}

async fn run(args: Args) -> Result<(), String> {
    let home = Home::from_env().map_err(|error| error.to_string())?;
    let config = Config::load(&home.config_file())?;
    let (name, mut provider) = config.provider(args.provider.as_deref()).map_err(|error| {
        format!(
            "{error}\nConfiguration file: {} (see --help)",
            home.config_file().display()
        )
    })?;
    if let Some(model) = args.model {
        provider.select(&model);
    }
    let api_key = match provider.auth {
        Auth::Key => Key::Fixed(provider.key()?),
        Auth::Chatgpt => Key::Chatgpt(Arc::new(Account::open(&home))),
    };

    let session = match args.resume.as_deref() {
        Some(id) => {
            let id = match id {
                "last" => Session::latest(&home).ok_or("there is no session to resume")?,
                id => id.to_string(),
            };
            Session::open(&home, &id).map_err(|error| format!("cannot resume {id}: {error}"))?
        }
        None => {
            let cwd = match (args.no_folder, args.cwd) {
                (true, _) => None,
                (false, Some(dir)) => Some(dir),
                (false, None) => Some(std::env::current_dir().map_err(|e| e.to_string())?),
            };
            Session::create(
                &home,
                NewSession {
                    cwd,
                    tools: tools::specs(),
                },
            )
            .map_err(|error| format!("cannot start a session: {error}"))?
        }
    };

    let status = format!(
        "session {}\n{name} · {} · {}\n{}",
        session.id(),
        provider.protocol.name(),
        provider.model,
        session.meta.cwd.display(),
    );
    let resumed = session.history().len();

    let control = Control::default();
    let mut questions = control.gate().watch();
    let mut asked: Option<String> = None;
    let (events, mut incoming) = mpsc::unbounded_channel::<Event>();
    let agent = Agent::new(
        session,
        AgentOptions {
            provider,
            api_key,
            limits: config.limits.clone(),
            hidden_env: config.secret_env_names(),
        },
        control.clone(),
        events,
    )?
    .with_mcp(config.mcp_servers.clone(), config.secret_env_names());
    let toolbox = agent.toolbox();
    let (work_sender, work_receiver) = mpsc::unbounded_channel();
    let worker = tokio::spawn(work(agent, control.clone(), work_receiver));
    let input = Input {
        control: control.clone(),
        work: work_sender,
        toolbox: toolbox.clone(),
        status: status.clone(),
    };

    let interactive = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
    let _raw = interactive
        .then(RawMode::enter)
        .transpose()
        .map_err(|error| error.to_string())?;
    let mut screen = Screen::new(interactive);
    let mut renderer = Renderer::default();
    let mut banner = format!("Iris · {status}");
    if resumed > 0 {
        banner.push_str(&format!("\nresumed with {resumed} history entries"));
    }
    let io = |error: std::io::Error| error.to_string();
    screen
        .print(vec![Piece::Line(banner, Style::Dim)])
        .map_err(io)?;

    let mut source = read_input(interactive);
    let mut interrupt = signal(SignalKind::interrupt()).map_err(io)?;
    let mut terminate = signal(SignalKind::terminate()).map_err(io)?;
    let mut hangup = signal(SignalKind::hangup()).map_err(io)?;
    let mut input_closed = false;
    // Set when work has been handed over and `Idle` has not come back.
    let mut busy = false;
    loop {
        // With the input gone, background work the model waits for is still
        // seen through.
        if input_closed
            && !busy
            && !control.has_pending()
            && !control.is_running()
            && !control.wake_due()
            && (control.is_held() || control.wakes_exhausted() || !toolbox.tasks.waiting())
        {
            break;
        }
        tokio::select! {
            biased;
            _ = interrupt.recv() => break,
            _ = terminate.recv() => break,
            _ = hangup.recv() => break,
            Some(event) = incoming.recv() => {
                if event == Event::Idle {
                    busy = false;
                    // Only a program reading the pipe needs to be told.
                    if interactive {
                        continue;
                    }
                }
                screen.print(renderer.render(event)).map_err(io)?;
            }
            Ok(()) = questions.changed() => {
                let next = control.gate().pending().into_iter().next();
                if next.as_ref().map(|ask| &ask.id) != asked.as_ref() {
                    asked = next.as_ref().map(|ask| ask.id.clone());
                    if let Some(ask) = next {
                        screen.print(render::ask(&ask)).map_err(io)?;
                        // Nobody can answer once the input has ended.
                        if input_closed {
                            control.gate().reply(&ask.id, Reply::Skip);
                        }
                    }
                }
            }
            item = source.recv(), if !input_closed => {
                let after = match item {
                    Some(Source::Line(line)) => {
                        let starts_work = !line.trim().is_empty()
                            && (!line.starts_with('/')
                                || line.starts_with("/queue ")
                                || line.trim() == "/compact");
                        busy |= starts_work;
                        input.submit(line, &mut screen).map_err(io)?
                    }
                    Some(Source::Key(TermEvent::Key(key))) if key.kind != KeyEventKind::Release => {
                        input.key(key.code, key.modifiers, &mut screen).map_err(io)?
                    }
                    Some(Source::Key(TermEvent::Paste(text))) => {
                        screen.insert(&text.replace('\r', "\n"));
                        screen.refresh().map_err(io)?;
                        After::Continue
                    }
                    Some(Source::Key(TermEvent::Resize(..))) => {
                        screen.refresh().map_err(io)?;
                        After::Continue
                    }
                    Some(Source::Key(_)) => After::Continue,
                    Some(Source::Closed) | None => {
                        input_closed = true;
                        if let Some(ask) = control.gate().pending().first() {
                            control.gate().reply(&ask.id, Reply::Skip);
                        }
                        After::Continue
                    }
                };
                if matches!(after, After::Quit) {
                    break;
                }
            }
        }
    }

    // Quit means gone: nothing Iris started keeps running.
    control.quit();
    toolbox.processes.kill_all();
    drop(input);
    let _ = tokio::time::timeout(std::time::Duration::from_secs(3), worker).await;
    toolbox.processes.kill_all();
    while let Ok(event) = incoming.try_recv() {
        screen.print(renderer.render(event)).map_err(io)?;
    }
    screen.close().map_err(io)?;
    Ok(())
}

#[tokio::main]
async fn main() -> ExitCode {
    let args = match parse_args(std::env::args().skip(1)) {
        Ok(Some(args)) => args,
        Ok(None) => return ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("iris: {error}");
            return ExitCode::from(2);
        }
    };
    match run(args).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("iris: {error}");
            ExitCode::FAILURE
        }
    }
}
