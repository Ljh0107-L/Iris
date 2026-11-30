//! The background process the desktop app talks to.

use std::process::ExitCode;

use iris::daemon;
use iris::home::Home;

const HELP: &str = "\
Usage: irisd <command>

  attach     Connect stdin and stdout to the daemon, starting it if needed
  serve      Run the daemon in the foreground
  version    Print the version and protocol

Data lives in $IRIS_HOME, or ~/.iris.
";

#[tokio::main]
async fn main() -> ExitCode {
    let command = std::env::args().nth(1).unwrap_or_default();
    if command == "version" {
        println!("{} protocol {}", daemon::VERSION, daemon::PROTOCOL);
        return ExitCode::SUCCESS;
    }
    if !matches!(command.as_str(), "attach" | "serve") {
        eprint!("{HELP}");
        return ExitCode::from(2);
    }
    let result = match Home::from_env() {
        Ok(home) if command == "serve" => daemon::serve(home).await,
        Ok(home) => daemon::attach(home).await,
        Err(error) => Err(error),
    };
    match result {
        Ok(()) => {
            // The attach side may still be blocked reading stdin.
            std::process::exit(0)
        }
        Err(error) => {
            eprintln!("irisd: {error}");
            ExitCode::FAILURE
        }
    }
}
