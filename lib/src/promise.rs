//! The files in `.pinky`. Each is named after the code it vouches for and the
//! command that passed on it.

use std::fs;

use jiff::ZonedDateTime;
use rootcause::Result;
use rootcause::prelude::ResultExt;
use sha2::{Digest, Sha256};

use crate::git::Repo;
use crate::transcript::Transcript;

pub const DIR: &str = ".pinky";

/// Collapses promises in GitHub's diffs.
const ATTRIBUTES: &str = "*.txt linguist-generated\n";

/// "This command passed on this code."
pub struct Promise {
    code: String,
    command: String,
    directory: String,
    path: String,
}

impl Promise {
    pub fn new(code: &str, command: &[String], directory: &str) -> Self {
        let command = command.iter().map(|arg| quote(arg)).collect::<Vec<_>>().join(" ");
        let run = hex(&Sha256::digest(format!("{directory}\0{command}"))[..4]);
        let path = format!("{DIR}/{code}-{run}.txt");
        Self { code: code.to_owned(), command, directory: directory.to_owned(), path }
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    /// Writes the promise and deletes every other one. Returns false if it was
    /// already there, in which case it is left as it was.
    pub fn save(
        &self,
        repo: &Repo,
        started: &ZonedDateTime,
        finished: &ZonedDateTime,
        transcript: Transcript,
    ) -> Result<bool> {
        let file = repo.root().join(&self.path);
        let new = !file.exists();
        if new {
            let dir = repo.root().join(DIR);
            fs::create_dir_all(&dir).context_with(|| format!("can't create {DIR}"))?;
            let attributes = dir.join(".gitattributes");
            if !attributes.exists() {
                fs::write(attributes, ATTRIBUTES)?;
            }
            let text = transcript.finish(started, &self.header(started, finished));
            let mut draft = tempfile::Builder::new().permissions(readable()).tempfile_in(&dir)?;
            std::io::Write::write_all(&mut draft, text.as_bytes())?;
            draft.persist(&file).context_with(|| format!("can't write {}", self.path))?;
        }
        remove_where(repo, |other| other != self.path)?;
        repo.stage_promises().context("the promise was written but could not be staged")?;
        Ok(new)
    }

    /// Deletes this promise, and says whether it was there. One made by another
    /// command still holds, so it stays.
    pub fn withdraw(&self, repo: &Repo) -> Result<bool> {
        let removed = remove_where(repo, |other| other == self.path)?;
        if removed {
            repo.stage_promises()?;
        }
        Ok(removed)
    }

    fn header(&self, started: &ZonedDateTime, finished: &ZonedDateTime) -> Vec<String> {
        let seconds = finished.duration_since(started).as_secs_f64();
        vec![
            "pinky-promise: 1".to_owned(),
            format!("code: {}", self.code),
            format!("command: {}", self.command),
            format!("directory: {}", self.directory),
            "exit: 0".to_owned(),
            format!("started: {}", started.strftime("%Y-%m-%d %H:%M:%S %:z")),
            format!("duration: {seconds:.1}s"),
            format!("machine: {}", machine()),
            "output:".to_owned(),
        ]
    }
}

pub fn is_ours(path: &str) -> bool {
    path.strip_prefix(DIR).is_some_and(|rest| rest.starts_with('/'))
}

pub fn is_promise(path: &str) -> bool {
    parse(path).is_some()
}

/// Whether the promise at `path` is for `code`, whatever the command.
pub fn covers(path: &str, code: &str) -> bool {
    parse(path) == Some(code)
}

/// The code that the promise at `path` is for.
fn parse(path: &str) -> Option<&str> {
    let name = path.strip_prefix(DIR)?.strip_prefix('/')?.strip_suffix(".txt")?;
    let (code, run) = name.split_once('-')?;
    let is_hex = |text: &str, length| text.len() == length && text.bytes().all(|b| b.is_ascii_hexdigit());
    (is_hex(code, 16) && is_hex(run, 8)).then_some(code)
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

/// Quotes `arg` where a shell would need it, so the command can be pasted back.
fn quote(arg: &str) -> String {
    let plain = |c: char| c.is_alphanumeric() || "-_./=:,@%+".contains(c);
    if !arg.is_empty() && arg.chars().all(plain) {
        return arg.to_owned();
    }
    format!("'{}'", arg.replace('\'', r"'\''"))
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn machine() -> String {
    let Ok(info) = nix::sys::utsname::uname() else { return "unknown".to_owned() };
    [info.nodename(), info.sysname(), info.release(), info.machine()]
        .map(|field| field.to_string_lossy())
        .join(" ")
}

fn readable() -> fs::Permissions {
    std::os::unix::fs::PermissionsExt::from_mode(0o644)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_can_be_pasted_back() {
        let command = ["sh", "-c", "it's && ok", "", "a=b"].map(str::to_owned);
        assert_eq!(Promise::new("", &command, "./").command, r"sh -c 'it'\''s && ok' '' a=b");
    }
}
