//! The command line.

use std::process::ExitCode;

use clap::{Parser, Subcommand};

/// Exit code for "pnky itself could not do its job", as opposed to 1, "no promise".
const TROUBLE: u8 = 2;

#[derive(Parser)]
#[command(name = "pnky", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run a command and, if it passes, record a promise
    Run {
        /// The command and its arguments, as you would type them without pnky
        #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<String>,
    },
    /// Check that a commit contains a promise for its own code (runs no tests)
    Check {
        /// The commit to check
        #[arg(default_value = "HEAD")]
        rev: String,
    },
}

/// The whole program.
pub fn cli() -> ExitCode {
    let result = match Cli::parse().command {
        Cmd::Run { command } => crate::run(&command),
        Cmd::Check { rev } => crate::check(&rev),
    };
    result.unwrap_or_else(|error| {
        eprintln!("pnky: something went wrong\n{error}");
        ExitCode::from(TROUBLE)
    })
}
