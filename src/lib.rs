//! Run a repo's tests locally and commit evidence that they passed, so CI only
//! has to look for the evidence.

mod exec;
mod git;
mod promise;
mod transcript;

use std::process::ExitCode;

use clap::{Parser, Subcommand};
use jiff::ZonedDateTime;
use rootcause::Result;
use rootcause::prelude::{ResultExt, bail};
use serde::Deserialize;

use git::Repo;
use promise::Record;
use transcript::Transcript;

const CONFIG: &str = "pinky.toml";

/// Exit code for "pinky itself could not do its job", as opposed to 1, "no promise".
const TROUBLE: u8 = 2;

#[derive(Parser)]
#[command(name = "pinky", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the command from pinky.toml and, if it passes, record a promise
    Run {
        /// Extra arguments for the command. A run with extra arguments is
        /// treated as partial and never records a promise
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Check that a commit contains a promise for its own code (runs no tests)
    Check {
        /// The commit to check
        #[arg(default_value = "HEAD")]
        rev: String,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    /// Shell command that runs every test.
    command: String,
    /// Shell commands whose first line of output is recorded, e.g. `rustc --version`.
    #[serde(default)]
    versions: Vec<String>,
}

pub fn main() -> ExitCode {
    let result = match Cli::parse().command {
        Cmd::Run { args } => run(&args),
        Cmd::Check { rev } => check(&rev),
    };
    result.unwrap_or_else(|error| {
        eprintln!("pinky: something went wrong\n{error}");
        ExitCode::from(TROUBLE)
    })
}

fn run(args: &[String]) -> Result<ExitCode> {
    let repo = Repo::discover()?;
    let path = repo.root().join(CONFIG);
    let text = std::fs::read_to_string(&path).context_with(|| {
        format!("can't read {}. Create it with a line like: command = \"cargo test\"", path.display())
    })?;
    let config: Config = toml::from_str(&text).context_with(|| format!("can't parse {CONFIG}"))?;

    let partial = !args.is_empty();
    let before = if partial { None } else { Some(repo.worktree_snapshot()?) };

    let started = ZonedDateTime::now();
    let mut transcript = Transcript::new(started.time_zone().clone(), transcript::secrets_from_env());
    let outcome = exec::run(&config.command, args, repo.root(), &mut transcript)?;
    let finished = ZonedDateTime::now();
    let exit = ExitCode::from(outcome.code);

    let Some(before) = before else {
        eprintln!("pinky: extra arguments make this a partial run, so no promise was recorded");
        return Ok(exit);
    };
    if outcome.interrupted {
        eprintln!("pinky: interrupted, promises left as they were");
        return Ok(exit);
    }
    if outcome.code != 0 {
        if promise::remove(&repo, before.id())? {
            eprintln!("pinky: failed, so the promise for this code was removed");
        } else {
            eprintln!("pinky: failed, no promise recorded");
        }
        return Ok(exit);
    }
    if !outcome.complete {
        eprintln!("pinky: passed, but the output was cut off, so no promise was recorded");
        return Ok(exit);
    }

    let after = repo.worktree_snapshot()?;
    let changed = before.changed_paths(&after);
    if !changed.is_empty() {
        eprintln!(
            "pinky: passed, but files changed during the run, so no promise was recorded: {}",
            summarize(&changed)
        );
        return Ok(exit);
    }

    let record = Record {
        id: before.id(),
        command: &config.command,
        versions: &config.versions,
        started: &started,
        finished: &finished,
    };
    let saved = promise::save(&repo, &record, transcript)?;
    if !saved.new {
        eprintln!("pinky: passed, already promised in {}", saved.path);
        return Ok(exit);
    }
    eprintln!("pinky: promise recorded in {}, commit it with your changes", saved.path);
    let untracked = repo.untracked()?;
    if !untracked.is_empty() {
        eprintln!(
            "pinky: the promise covers untracked files, so commit these too: {}",
            summarize(&untracked)
        );
    }
    Ok(exit)
}

fn check(rev: &str) -> Result<ExitCode> {
    let repo = Repo::discover()?;
    let commit = repo.resolve(rev)?;
    let snapshot = repo.commit_snapshot(&commit)?;
    if !snapshot.contains(CONFIG) {
        bail!("{rev} has no {CONFIG}");
    }
    let path = promise::path(snapshot.id());
    if snapshot.promises().contains(&path) {
        println!("pinky: {rev} is promised by {path}");
        return Ok(ExitCode::SUCCESS);
    }

    eprintln!("pinky: no promise for the code in {rev} (expected {path})");
    for other in snapshot.promises() {
        eprintln!("pinky: {other} is for different code");
    }
    // On a pull request, GITHUB_SHA is GitHub's trial merge of the PR into its base.
    let env = |name| std::env::var(name).unwrap_or_default();
    if env("GITHUB_EVENT_NAME") == "pull_request" && env("GITHUB_SHA") == commit {
        eprintln!(
            "pinky: this is the PR merged into its base, which nobody has tested. Set the checkout step's \
             ref to ${{{{ github.event.pull_request.head.sha }}}}"
        );
    }
    eprintln!("pinky: run `pinky run` and commit the result");
    Ok(ExitCode::FAILURE)
}

fn summarize(paths: &[String]) -> String {
    const SHOWN: usize = 5;
    let mut text = paths.iter().take(SHOWN).cloned().collect::<Vec<_>>().join(", ");
    if paths.len() > SHOWN {
        text += &format!(" and {} more", paths.len() - SHOWN);
    }
    text
}
