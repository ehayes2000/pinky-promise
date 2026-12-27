//! Identifies code by content, using git's own view of the files.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use rootcause::Result;
use rootcause::option_ext::OptionExt;
use rootcause::prelude::{ResultExt, report};
use sha2::{Digest, Sha256};

use crate::promise;

pub struct Repo {
    root: PathBuf,
    current_dir: String,
}

/// Every file in a commit or working tree, with promises kept apart so that
/// committing one doesn't change the code it is about.
pub struct Snapshot {
    /// Path to "mode blob-id".
    files: BTreeMap<String, String>,
    promises: Vec<String>,
    id: String,
}

impl Repo {
    pub fn discover() -> Result<Self> {
        let output = git(Path::new("."), ["rev-parse", "--show-toplevel", "--show-prefix"])?;
        let (root, current_dir) = output.split_once('\n').context("unexpected output from git")?;
        Ok(Self {
            root: PathBuf::from(root),
            current_dir: format!("./{}", current_dir.trim_end_matches('\n')),
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Where pnky was started, relative to the root: `./` or `./some/dir/`.
    pub fn current_dir(&self) -> &str {
        &self.current_dir
    }

    /// The full id of the commit `rev` names.
    pub fn resolve(&self, rev: &str) -> Result<String> {
        let commit = format!("{rev}^{{commit}}");
        let id = git(&self.root, ["rev-parse", "--verify", "--end-of-options", &commit])
            .context_with(|| format!("can't find commit {rev}"))?;
        Ok(id.trim().to_owned())
    }

    pub fn commit_snapshot(&self, commit: &str) -> Result<Snapshot> {
        // "mode type id\tpath"
        let listing = git(&self.root, ["ls-tree", "-r", "-z", "--full-tree", commit])?;
        Snapshot::parse(&listing, |meta| {
            let mut fields = meta.split(' ');
            Some((fields.next()?, fields.nth(1)?))
        })
    }

    /// What a commit of everything git doesn't ignore would contain. Works on a
    /// copy of the index and a scratch object store, so the repo isn't touched.
    pub fn worktree_snapshot(&self) -> Result<Snapshot> {
        let scratch = tempfile::tempdir()?;
        let index = scratch.path().join("index");
        let objects = scratch.path().join("objects");
        fs::create_dir(&objects)?;

        let real_index = self.git_path("index")?;
        if real_index.exists() {
            fs::copy(&real_index, &index)?;
            // Git compares file times with the index's own to spot files changed
            // right after it was written, so the copy must not look newer.
            let modified = fs::metadata(&real_index)?.modified()?;
            fs::File::options().write(true).open(&index)?.set_modified(modified)?;
        }
        let mut alternates = self.git_path("objects")?.into_os_string();
        if let Some(existing) = std::env::var_os("GIT_ALTERNATE_OBJECT_DIRECTORIES") {
            alternates.push(":");
            alternates.push(existing);
        }

        let git = |args: &[&str]| {
            let mut command = Command::new("git");
            command
                .args(args)
                .env("GIT_INDEX_FILE", &index)
                .env("GIT_OBJECT_DIRECTORY", &objects)
                .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", &alternates);
            capture(command.current_dir(&self.root))
        };
        git(&["add", "--all", "--", "."])?;
        // "mode id stage\tpath"
        let listing = git(&["ls-files", "--stage", "-z"])?;
        Snapshot::parse(&listing, |meta| {
            let mut fields = meta.split(' ');
            Some((fields.next()?, fields.next()?))
        })
    }

    /// Files outside `.pinky` that git neither tracks nor ignores.
    pub fn untracked(&self) -> Result<Vec<String>> {
        let listing = git(&self.root, ["ls-files", "--others", "--exclude-standard", "-z"])?;
        Ok(listing.split_terminator('\0').filter(|path| !promise::is_ours(path)).map(str::to_owned).collect())
    }

    /// Stages the promise directory. A new promise is a new file, which
    /// `git commit -a` would otherwise leave behind.
    pub fn stage_promises(&self) -> Result<()> {
        git(&self.root, ["add", "--all", "--", promise::DIR]).map(drop)
    }

    fn git_path(&self, name: &str) -> Result<PathBuf> {
        let output = git(&self.root, ["rev-parse", "--git-path", name])?;
        Ok(self.root.join(output.trim_end_matches('\n')))
    }
}

impl Snapshot {
    fn parse(listing: &str, fields: impl Fn(&str) -> Option<(&str, &str)>) -> Result<Self> {
        let mut files = BTreeMap::new();
        let mut promises = Vec::new();
        for entry in listing.split_terminator('\0') {
            let (meta, path) = entry.split_once('\t').context("unexpected output from git")?;
            let (mode, blob) = fields(meta).context("unexpected output from git")?;
            if promise::is_ours(path) {
                if promise::is_promise(path) {
                    promises.push(path.to_owned());
                }
            } else {
                files.insert(path.to_owned(), format!("{mode} {blob}"));
            }
        }
        let mut hash = Sha256::new();
        for (path, content) in &files {
            hash.update(format!("{content}\t{path}\0"));
        }
        let id = promise::hex(&hash.finalize()[..8]);
        Ok(Self { files, promises, id })
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    /// Paths of the promises stored alongside this code.
    pub fn promises(&self) -> &[String] {
        &self.promises
    }

    pub fn changed_paths(&self, other: &Self) -> Vec<String> {
        let gone_or_edited =
            self.files.iter().filter(|(path, content)| other.files.get(*path) != Some(*content));
        let added = other.files.iter().filter(|(path, _)| !self.files.contains_key(*path));
        gone_or_edited.chain(added).map(|(path, _)| path.clone()).collect()
    }
}

fn git<const N: usize>(cwd: &Path, args: [impl AsRef<OsStr>; N]) -> Result<String> {
    capture(Command::new("git").args(args).current_dir(cwd))
}

fn capture(command: &mut Command) -> Result<String> {
    let output = command.output().context("can't run git")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(report!("git failed").attach(stderr));
    }
    // Lossy names still differ from each other in practice, and both sides of
    // every comparison go through here.
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}
