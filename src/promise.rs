//! The files in `.pinky`. Each is named after the code it vouches for.

use std::fs;
use std::process::Command;

use jiff::ZonedDateTime;
use rootcause::Result;
use rootcause::prelude::ResultExt;

use crate::git::Repo;
use crate::transcript::Transcript;

pub const DIR: &str = ".pinky";

/// Collapses promises in GitHub's diffs.
const ATTRIBUTES: &str = "*.txt linguist-generated\n";

pub struct Record<'a> {
    pub id: &'a str,
    pub command: &'a str,
    pub versions: &'a [String],
    pub started: &'a ZonedDateTime,
    pub finished: &'a ZonedDateTime,
}

pub struct Saved {
    pub path: String,
    /// False if this code already had a promise, which is then left as it was.
    pub new: bool,
}

pub fn path(id: &str) -> String {
    format!("{DIR}/{id}.txt")
}

pub fn is_ours(path: &str) -> bool {
    path.strip_prefix(DIR).is_some_and(|rest| rest.starts_with('/'))
}

pub fn is_promise(path: &str) -> bool {
    path.strip_prefix(DIR)
        .and_then(|rest| rest.strip_prefix('/'))
        .and_then(|name| name.strip_suffix(".txt"))
        .is_some_and(|id| id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Writes the promise and deletes every other one.
pub fn save(repo: &Repo, record: &Record, transcript: Transcript) -> Result<Saved> {
    let path = path(record.id);
    let file = repo.root().join(&path);
    let new = !file.exists();
    if new {
        let dir = repo.root().join(DIR);
        fs::create_dir_all(&dir).context_with(|| format!("can't create {DIR}"))?;
        let attributes = dir.join(".gitattributes");
        if !attributes.exists() {
            fs::write(attributes, ATTRIBUTES)?;
        }
        let mut draft = tempfile::Builder::new().permissions(readable()).tempfile_in(&dir)?;
        std::io::Write::write_all(&mut draft, render(repo, record, transcript).as_bytes())?;
        draft.persist(&file).context_with(|| format!("can't write {path}"))?;
    }
    remove_where(repo, |other| other != path)?;
    repo.stage_promises().context("the promise was written but could not be staged")?;
    Ok(Saved { path, new })
}

/// Deletes the promise for `id`, and says whether there was one.
pub fn remove(repo: &Repo, id: &str) -> Result<bool> {
    let path = path(id);
    let removed = remove_where(repo, |other| other == path)?;
    if removed {
        repo.stage_promises()?;
    }
    Ok(removed)
}

fn remove_where(repo: &Repo, matches: impl Fn(&str) -> bool) -> Result<bool> {
    let dir = repo.root().join(DIR);
    if !dir.exists() {
        return Ok(false);
    }
    let mut removed = false;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = format!("{DIR}/{}", entry.file_name().to_string_lossy());
        if is_promise(&path) && matches(&path) {
            fs::remove_file(entry.path())?;
            removed = true;
        }
    }
    Ok(removed)
}

fn render(repo: &Repo, record: &Record, transcript: Transcript) -> String {
    let seconds = record.finished.duration_since(record.started).as_secs_f64();
    let mut header = vec![
        "pinky-promise: 1".to_owned(),
        format!("code: {}", record.id),
        format!("command: {}", record.command),
        "exit: 0".to_owned(),
        format!("started: {}", record.started.strftime("%Y-%m-%d %H:%M:%S %:z")),
        format!("duration: {seconds:.1}s"),
        format!("machine: {}", machine()),
    ];
    for command in record.versions {
        header.push(format!("version: {command}: {}", first_line(repo, command)));
    }
    header.push("output:".to_owned());
    transcript.finish(record.started, &header)
}

fn machine() -> String {
    let Ok(info) = nix::sys::utsname::uname() else { return "unknown".to_owned() };
    [info.nodename(), info.sysname(), info.release(), info.machine()]
        .map(|field| field.to_string_lossy())
        .join(" ")
}

fn first_line(repo: &Repo, command: &str) -> String {
    let output = Command::new("sh").args(["-c", command]).current_dir(repo.root()).output();
    match output {
        Ok(output) if output.status.success() => {
            String::from_utf8_lossy(&output.stdout).lines().next().unwrap_or_default().to_owned()
        }
        _ => "unavailable".to_owned(),
    }
}

fn readable() -> fs::Permissions {
    std::os::unix::fs::PermissionsExt::from_mode(0o644)
}
