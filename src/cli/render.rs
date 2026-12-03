//! Turns kernel events into terminal text.

use iris::ask::{Ask, AskKind};
use iris::event::Event;
use iris::message::UserKind;

const RESULT_PREVIEW_LINES: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Style {
    Plain,
    Dim,
}

#[derive(Debug, PartialEq)]
pub enum Piece {
    /// Continues the current line.
    Inline(String, Style),
    /// A line of its own.
    Line(String, Style),
}

/// A question and how to answer it.
pub fn ask(ask: &Ask) -> Vec<Piece> {
    let (heading, body, how) = match &ask.kind {
        AskKind::Question { questions } => {
            let mut body = String::new();
            for question in questions {
                body.push_str(&format!("{}\n", question.question));
                for (index, option) in question.options.iter().enumerate() {
                    body.push_str(&format!("  {}. {}\n", index + 1, option.label));
                }
            }
            (
                "A question".to_string(),
                body,
                "type a number or your answer".to_string(),
            )
        }
    };
    vec![
        Piece::Line(clean(&format!("? {heading}")), Style::Plain),
        Piece::Line(clean(body.trim_end()), Style::Dim),
        Piece::Line(clean(&format!("[{how}]")), Style::Plain),
    ]
}

#[derive(Default, PartialEq)]
enum Stream {
    #[default]
    None,
    Text,
    Thinking,
    Command,
}

#[derive(Default)]
pub struct Renderer {
    stream: Stream,
    writing_call: Option<String>,
    usage: Option<(u64, u64, u64)>,
    /// Calls whose output was already shown while they ran.
    streamed: std::collections::HashSet<String>,
}

/// Model and command output must not be able to drive the terminal.
pub fn clean(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect()
}

impl Renderer {
    /// A new kind of streamed output starts on its own line.
    fn switch(&mut self, to: Stream, out: &mut Vec<Piece>) {
        if self.stream != to {
            if self.stream != Stream::None {
                out.push(Piece::Line(String::new(), Style::Plain));
            }
            self.stream = to;
        }
    }

    fn line(&mut self, text: impl Into<String>, style: Style, out: &mut Vec<Piece>) {
        self.switch(Stream::None, out);
        out.push(Piece::Line(clean(&text.into()), style));
    }

    pub fn render(&mut self, event: Event) -> Vec<Piece> {
        let mut out = Vec::new();
        let o = &mut out;
        match event {
            Event::TurnStart
            | Event::Entry { .. }
            | Event::History { .. }
            | Event::Queue { .. }
            | Event::Asks { .. }
            | Event::Goal { .. }
            | Event::Tasks { .. }
            | Event::Agent { .. }
            | Event::Spent { .. } => {}
            Event::Request { .. } => self.writing_call = None,
            Event::UserDelivered { text, kind, .. } => {
                let mark = if kind == UserKind::Steer { "»" } else { "›" };
                self.line(format!("{mark} {text}"), Style::Plain, o);
            }
            Event::TextDelta { text } => {
                self.switch(Stream::Text, o);
                o.push(Piece::Inline(clean(&text), Style::Plain));
            }
            Event::ThinkingDelta { text } => {
                if self.stream != Stream::Thinking {
                    self.switch(Stream::Thinking, o);
                    o.push(Piece::Inline("[thinking] ".into(), Style::Dim));
                }
                o.push(Piece::Inline(clean(&text), Style::Dim));
            }
            Event::ToolArgsDelta { name, .. } => {
                if self.writing_call.as_deref() != Some(&name) && !name.is_empty() {
                    self.line(format!("[writing {name} call]"), Style::Dim, o);
                    self.writing_call = Some(name);
                }
            }
            Event::ToolStart { name, summary, .. } => {
                self.writing_call = None;
                self.line(format!("● {name} {summary}"), Style::Plain, o);
            }
            Event::CommandOutput { id, chunk } => {
                self.streamed.insert(id);
                self.switch(Stream::Command, o);
                o.push(Piece::Inline(clean(&chunk), Style::Dim));
            }
            Event::ToolEnd {
                id,
                name,
                is_error,
                output,
            } => {
                let mark = if is_error { "✗" } else { "✓" };
                if self.streamed.remove(&id) || name == "read_file" && !is_error {
                    let first = output.lines().next().unwrap_or_default();
                    let detail = if name == "read_file" {
                        format!("{} lines", output.lines().count())
                    } else {
                        first.to_string()
                    };
                    self.line(format!("{mark} {name}: {detail}"), Style::Dim, o);
                } else {
                    self.line(format!("{mark} {name}"), Style::Dim, o);
                    let total = output.lines().count();
                    for text in output.lines().take(RESULT_PREVIEW_LINES) {
                        self.line(format!("  {text}"), Style::Dim, o);
                    }
                    if total > RESULT_PREVIEW_LINES {
                        self.line(
                            format!("  … {} more lines", total - RESULT_PREVIEW_LINES),
                            Style::Dim,
                            o,
                        );
                    }
                }
            }
            Event::Usage {
                input,
                output,
                context_window,
            } => self.usage = Some((input, output, context_window)),
            Event::Retry {
                reason,
                attempt,
                max,
                delay_ms,
            } => self.line(
                format!("[retry {attempt}/{max} in {delay_ms} ms: {reason}]"),
                Style::Dim,
                o,
            ),
            Event::CompactStart => self.line("[compacting…]", Style::Dim, o),
            Event::CompactEnd { ok } => {
                let text = if ok {
                    "[compacted]"
                } else {
                    "[compaction did not finish; history unchanged]"
                };
                self.line(text, Style::Dim, o);
            }
            Event::Notice { text } => self.line(format!("[{text}]"), Style::Dim, o),
            Event::Error { text } => self.line(format!("[error] {text}"), Style::Plain, o),
            Event::Interrupted => self.line("[stopped]", Style::Plain, o),
            Event::TurnEnd => {
                if let Some((input, output, window)) = self.usage.take() {
                    let used = (input + output) * 100 / window.max(1);
                    self.line(
                        format!("[tokens {input} in, {output} out · context {used}%]"),
                        Style::Dim,
                        o,
                    );
                }
            }
            Event::Idle => self.line("[idle]", Style::Dim, o),
        }
        out
    }
}
