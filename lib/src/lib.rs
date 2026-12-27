//! Run a repo's tests locally and commit evidence that they passed, so CI only
//! has to look for the evidence.

mod cli;
mod exec;
mod git;
mod promise;
mod transcript;

use std::process::ExitCode;

use jiff::ZonedDateTime;
use rootcause::Result;

pub use cli::cli;
use git::Repo;
use promise::Promise;
use transcript::Transcript;

/// Runs `command` and, if it passes, records a promise. Returns its exit code.
fn run(command: &[String]) -> Result<ExitCode> {
    let repo = Repo::discover()?;
    let before = repo.worktree_snapshot()?;
    let promise = Promise::new(before.id(), command, repo.current_dir());

    let started = ZonedDateTime::now();
    let mut transcript = Transcript::new(started.time_zone().clone(), transcript::secrets_from_env());
    let outcome = exec::run(command, &mut transcript)?;
    let finished = ZonedDateTime::now();
    let exit = ExitCode::from(outcome.code);

    if outcome.interrupted {
        eprintln!("pnky: interrupted, promises left as they were");
        return Ok(exit);
    }
    if outcome.code != 0 {
        if promise.withdraw(&repo)? {
            eprintln!("pnky: failed, so its promise for this code was removed");
        } else {
            eprintln!("pnky: failed, no promise recorded");
        }
        return Ok(exit);
    }
    if !outcome.complete {
        eprintln!("pnky: passed, but the output was cut off, so no promise was recorded");
        return Ok(exit);
    }

    let after = repo.worktree_snapshot()?;
    let changed = before.changed_paths(&after);
    if !changed.is_empty() {
        eprintln!(
            "pnky: passed, but files changed during the run, so no promise was recorded: {}",
            summarize(&changed)
        );
        return Ok(exit);
    }

    if !promise.save(&repo, &started, &finished, transcript)? {
        eprintln!("pnky: passed, already promised in {}", promise.path());
        return Ok(exit);
    }
    eprintln!("pnky: promise recorded in {}, commit it with your changes", promise.path());
    let untracked = repo.untracked()?;
    if !untracked.is_empty() {
        eprintln!("pnky: the promise covers untracked files, so commit these too: {}", summarize(&untracked));
    }
    Ok(exit)
}

/// Looks for a promise in the commit `rev` for that commit's own code.
fn check(rev: &str) -> Result<ExitCode> {
    let repo = Repo::discover()?;
    let commit = repo.resolve(rev)?;
    let snapshot = repo.commit_snapshot(&commit)?;
    if let Some(path) = snapshot.promises().iter().find(|path| promise::covers(path, snapshot.id())) {
        println!("pnky: {rev} is promised by {path}");
        return Ok(ExitCode::SUCCESS);
    }

    eprintln!("pnky: no promise for the code in {rev} ({})", snapshot.id());
    for other in snapshot.promises() {
        eprintln!("pnky: {other} is for different code");
    }
    // On a pull request, GITHUB_SHA is GitHub's trial merge of the PR into its base.
    let env = |name| std::env::var(name).unwrap_or_default();
    if env("GITHUB_EVENT_NAME") == "pull_request" && env("GITHUB_SHA") == commit {
        eprintln!(
            "pnky: this is the PR merged into its base, which nobody has tested. Set the checkout step's \
             ref to ${{{{ github.event.pull_request.head.sha }}}}"
        );
    }
    eprintln!("pnky: run your tests with `pnky run <command>` and commit the result");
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
