//! Drives the real binary in scratch repos.

use std::fs;
use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use tempfile::TempDir;

/// Runs the scratch repo's tests.
const RUN: &[&str] = &["run", "sh", "test.sh"];

struct Repo(TempDir);

impl Repo {
    /// A repo whose tests are the shell script `script`, with one commit and no promise.
    fn new(script: &str) -> Self {
        let repo = Self(tempfile::tempdir().unwrap());
        repo.git(&["init", "-q", "-b", "main"]);
        repo.write("test.sh", script);
        repo.write("a.txt", "0");
        repo.write("b.txt", "0");
        repo.commit("base");
        repo
    }

    fn path(&self) -> &Path {
        self.0.path()
    }

    fn write(&self, path: &str, text: &str) {
        fs::write(self.path().join(path), text).unwrap();
    }

    fn command(&self, program: &str) -> Command {
        let mut command = Command::new(program);
        command
            .current_dir(self.path())
            .stdin(Stdio::null())
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .env_remove("GITHUB_EVENT_NAME");
        for role in ["AUTHOR", "COMMITTER"] {
            command.env(format!("GIT_{role}_NAME"), "t").env(format!("GIT_{role}_EMAIL"), "t@example.com");
        }
        command
    }

    fn try_git(&self, args: &[&str]) -> Output {
        self.command("git").args(args).output().unwrap()
    }

    fn git(&self, args: &[&str]) -> String {
        let output = self.try_git(args);
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    fn commit(&self, message: &str) {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "-m", message]);
    }

    fn pnky(&self, args: &[&str]) -> Output {
        self.command(env!("CARGO_BIN_EXE_pnky")).args(args).output().unwrap()
    }

    fn run_ok(&self) {
        let output = self.pnky(RUN);
        assert!(output.status.success(), "{output:?}");
        assert_eq!(self.promises().len(), 1, "{output:?}");
    }

    fn check(&self) -> Option<i32> {
        self.pnky(&["check"]).status.code()
    }

    fn promises(&self) -> Vec<String> {
        let Ok(entries) = fs::read_dir(self.path().join(".pinky")) else { return Vec::new() };
        entries
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| name.ends_with(".txt"))
            .collect()
    }

    fn promise(&self) -> String {
        let promises = self.promises();
        assert_eq!(promises.len(), 1);
        fs::read_to_string(self.path().join(".pinky").join(&promises[0])).unwrap()
    }
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn a_committed_promise_passes_the_check() {
    let repo = Repo::new("echo all good");
    assert_eq!(repo.check(), Some(1));

    repo.write("a.txt", "1");
    repo.run_ok();
    assert_eq!(repo.check(), Some(1), "an uncommitted promise doesn't count");
    // `commit -a` skips new files unless they were staged.
    repo.git(&["commit", "-q", "-a", "-m", "change"]);
    assert_eq!(repo.check(), Some(0));
    assert_eq!(repo.git(&["status", "--short"]), "");

    let promise = repo.promise();
    assert!(promise.contains(" command: sh test.sh\n") && promise.contains(" all good\n"), "{promise}");

    // The same code under another commit id is still promised.
    repo.git(&["commit", "-q", "--amend", "-m", "reworded"]);
    assert_eq!(repo.check(), Some(0));
    assert_eq!(repo.pnky(&["check", "HEAD~"]).status.code(), Some(1));
}

#[test]
fn checking_a_github_trial_merge_explains_the_fix() {
    let repo = Repo::new("true");
    let head = repo.git(&["rev-parse", "HEAD"]);
    for (sha, hinted) in [(head.trim(), true), ("0000", false)] {
        let mut check = repo.command(env!("CARGO_BIN_EXE_pnky"));
        check.arg("check").env("GITHUB_EVENT_NAME", "pull_request").env("GITHUB_SHA", sha);
        let output = check.output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(stderr(&output).contains("github.event.pull_request.head.sha"), hinted, "{output:?}");
    }
}

#[test]
fn any_later_change_breaks_the_promise() {
    let repo = Repo::new("true");
    for (path, text) in [("a.txt", "1"), ("new.txt", ""), ("test.sh", "exit 0")] {
        repo.run_ok();
        repo.commit("promised");
        assert_eq!(repo.check(), Some(0));
        repo.write(path, text);
        repo.commit("unpromised");
        assert_eq!(repo.check(), Some(1), "{path}");
    }
}

#[test]
fn a_forgotten_file_fails_the_check_but_an_ignored_one_does_not() {
    let repo = Repo::new("true");
    repo.write(".gitignore", "*.log\n");
    repo.write("debug.log", "noise");
    repo.write("forgotten.txt", "");
    let output = repo.pnky(RUN);
    assert!(stderr(&output).contains("commit these too: .gitignore, forgotten.txt\n"), "{output:?}");
    repo.git(&["add", ".gitignore"]);
    repo.git(&["commit", "-q", "-m", "incomplete"]);
    assert_eq!(repo.check(), Some(1));
    repo.commit("complete");
    assert_eq!(repo.check(), Some(0));
}

#[test]
fn rerunning_leaves_one_promise_and_a_clean_tree() {
    let repo = Repo::new("date; echo $$");
    repo.run_ok();
    repo.commit("promised");
    let before = repo.promise();
    repo.run_ok();
    assert_eq!(repo.promise(), before);
    assert_eq!(repo.git(&["status", "--short"]), "");

    for text in ["1", "2", "3"] {
        repo.write("a.txt", text);
        repo.run_ok();
    }
    assert_ne!(repo.promise(), before);
}

#[test]
fn a_failure_only_removes_a_promise_for_the_same_code() {
    let repo = Repo::new("exit ${CODE:-0}");
    let fail = || repo.command(env!("CARGO_BIN_EXE_pnky")).args(RUN).env("CODE", "7").output().unwrap();
    assert_eq!(fail().status.code(), Some(7));
    assert!(repo.promises().is_empty());

    repo.run_ok();
    let before = repo.promise();
    repo.write("a.txt", "1");
    assert_eq!(fail().status.code(), Some(7));
    assert_eq!(repo.promise(), before);

    repo.write("a.txt", "0");
    assert_eq!(fail().status.code(), Some(7));
    assert!(repo.promises().is_empty());
}

#[test]
fn a_different_command_replaces_the_promise_only_if_it_passes() {
    let repo = Repo::new("true");
    repo.run_ok();
    let before = repo.promise();
    assert_eq!(repo.pnky(&["run", "false"]).status.code(), Some(1));
    assert_eq!(repo.promise(), before);

    assert!(repo.pnky(&["run", "echo", "it's", "fine"]).status.success());
    let after = repo.promise();
    assert!(after.contains(r" command: echo 'it'\''s' fine"), "{after}");
}

#[test]
fn arguments_reach_the_command_untouched() {
    let repo = Repo::new("printf '<%s>' \"$@\"");
    let args = ["sh", "test.sh", "one two", "--flag", "--", "--help", "$HOME", ""];
    for start in [&["run"][..], &["run", "--"]] {
        let output = repo.pnky(&[start, &args].concat());
        assert_eq!(String::from_utf8_lossy(&output.stdout), "<one two><--flag><--><--help><$HOME><>");
    }
}

#[test]
fn files_changed_by_the_run_prevent_a_promise() {
    let repo = Repo::new("date > a.txt; echo x > made.txt");
    let output = repo.pnky(RUN);
    assert!(output.status.success() && repo.promises().is_empty());
    assert!(stderr(&output).contains("recorded: a.txt, made.txt\n"), "{output:?}");
}

#[test]
fn runs_in_the_current_directory_but_covers_the_whole_repo() {
    let repo = Repo::new("");
    let dir = repo.path().join("deep/er");
    fs::create_dir_all(&dir).unwrap();
    repo.write("deep/er/here.txt", "");
    let pnky = |args: &[&str]| {
        repo.command(env!("CARGO_BIN_EXE_pnky"))
            .args(args)
            .current_dir(&dir)
            .output()
            .unwrap()
            .status
            .success()
    };
    assert!(pnky(&["run", "test", "-f", "here.txt"]));
    assert!(repo.promise().contains(" directory: ./deep/er/\n"));
    repo.commit("promised");
    assert!(pnky(&["check"]));
    repo.write("a.txt", "changed");
    repo.commit("unpromised");
    assert!(!pnky(&["check"]));
}

#[test]
fn trouble_is_not_reported_as_a_missing_promise() {
    let repo = Repo::new("true");
    assert_eq!(repo.pnky(&["check", "nonsense"]).status.code(), Some(2));
    assert_eq!(repo.pnky(&["run"]).status.code(), Some(2));
    let output = repo.pnky(&["run", "no-such-program"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(stderr(&output).contains("can't run `no-such-program`"), "{output:?}");
}

/// Prints `lines` lines of `width` characters that are the same on every run.
fn chatty(lines: usize, width: usize) -> String {
    format!(
        "awk 'BEGIN {{ for (i = 0; i < {lines}; i++) {{ s = \"test case_\" i \" \"; \
         while (length(s) < {width}) s = s (i * 7919 + length(s)) \" \"; print substr(s, 1, {width}) }} }}'"
    )
}

/// Two branches that each replace the promise several times must merge cleanly
/// every way GitHub offers.
fn branches_merge(script: &str) {
    let repo = Repo::new(script);
    repo.run_ok();
    repo.commit("promised");
    for (branch, file) in [("left", "a.txt"), ("right", "b.txt")] {
        repo.git(&["checkout", "-q", "-b", branch, "main"]);
        for text in ["1", "2"] {
            repo.write(file, text);
            repo.run_ok();
            repo.commit(branch);
        }
        assert_eq!(repo.check(), Some(0));
    }

    let bare = tempfile::tempdir().unwrap();
    let bare_path = bare.path().to_str().unwrap();
    repo.git(&["clone", "-q", "--bare", ".", bare_path]);
    let server = repo.try_git(&["-C", bare_path, "merge-tree", "--write-tree", "left", "right"]);
    assert!(server.status.success(), "server-side: {}", String::from_utf8_lossy(&server.stdout));

    for merge in
        [&["merge", "-q", "left", "-m", "m"][..], &["merge", "--squash", "left"], &["rebase", "left"]]
    {
        repo.git(&["checkout", "-q", "-B", "result", "right"]);
        let output = repo.try_git(merge);
        assert!(output.status.success(), "{merge:?}: {}", String::from_utf8_lossy(&output.stdout));
        if merge.contains(&"--squash") {
            repo.git(&["commit", "-q", "-m", "squashed"]);
        }
        assert_eq!(repo.check(), Some(1), "nobody ran the merged code");
        repo.run_ok();
        repo.commit("promised again");
        assert_eq!(repo.check(), Some(0));
    }
}

#[test]
fn branches_merge_with_no_output() {
    branches_merge("true");
}

#[test]
fn branches_merge_with_short_lines() {
    branches_merge(&chatty(500, 30));
}

#[test]
fn branches_merge_with_long_lines() {
    branches_merge(&chatty(300, 1000));
}

#[test]
fn branches_merge_with_a_full_log_of_short_lines() {
    branches_merge(&chatty(60_000, 20));
}

#[test]
fn branches_merge_with_a_full_log_of_long_lines() {
    branches_merge(&chatty(15_000, 80));
}

#[test]
fn piped_streams_stay_separate_and_input_gets_through() {
    let repo = Repo::new("cat; echo oops >&2; test -t 1 || echo piped");
    let mut child = repo
        .command(env!("CARGO_BIN_EXE_pnky"))
        .args(RUN)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"typed\n").unwrap();
    let output = child.wait_with_output().unwrap();
    assert_eq!(String::from_utf8_lossy(&output.stdout), "typed\npiped\n");
    assert!(stderr(&output).starts_with("oops\npnky: "), "{output:?}");
}

#[test]
fn a_reader_that_stops_early_does_not_hang_or_promise() {
    let repo = Repo::new("yes | head -n 200000");
    let script = format!("'{}' run sh test.sh | head -n 1", env!("CARGO_BIN_EXE_pnky"));
    let output = repo.command("sh").args(["-c", &script]).output().unwrap();
    assert_eq!(output.stdout, b"y\n");
    assert!(repo.promises().is_empty(), "{output:?}");
}

#[test]
fn a_process_left_running_does_not_hold_up_the_exit() {
    let repo = Repo::new("sleep 20 & echo started");
    let start = Instant::now();
    repo.run_ok();
    assert!(start.elapsed() < Duration::from_secs(10));
}

#[test]
fn killing_pnky_stops_the_command_and_keeps_the_promise() {
    let repo = Repo::new("test -z \"$SLOW\" || exec sleep 20");
    repo.run_ok();
    let start = Instant::now();
    let mut child = repo
        .command(env!("CARGO_BIN_EXE_pnky"))
        .args(RUN)
        .env("SLOW", "1")
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(500));
    Command::new("kill").arg(child.id().to_string()).status().unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(128 + 15));
    assert!(start.elapsed() < Duration::from_secs(10));
    assert_eq!(repo.promises().len(), 1);
}

/// Runs `pnky run` in a terminal of its own and returns what the terminal
/// showed. `keys` are typed once `prompt` has appeared.
fn in_terminal(repo: &Repo, prompt: &str, keys: &[u8]) -> (String, Option<i32>) {
    let size = nix::pty::Winsize { ws_row: 33, ws_col: 101, ws_xpixel: 0, ws_ypixel: 0 };
    let pty = nix::pty::openpty(&size, None).unwrap();
    let slave = || Stdio::from(OwnedFd::try_clone(&pty.slave).unwrap());
    let mut command = repo.command(env!("CARGO_BIN_EXE_pnky"));
    command.args(RUN).stdin(slave()).stdout(slave()).stderr(slave());
    unsafe {
        command.pre_exec(|| {
            nix::unistd::setsid()?;
            assert_eq!(libc::ioctl(0, libc::TIOCSCTTY as _, 0), 0);
            Ok(())
        });
    }
    let mut child = command.spawn().unwrap();

    let mut master = fs::File::from(OwnedFd::try_clone(&pty.master).unwrap());
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buffer = [0; 4096];
        while let Ok(n @ 1..) = master.read(&mut buffer) {
            if sender.send(buffer[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    let mut shown = Vec::new();
    let mut typed = keys.is_empty();
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Ok(bytes) = receiver.recv_timeout(Duration::from_millis(100)) {
            shown.extend(bytes);
        } else if child.try_wait().unwrap().is_some() {
            break;
        }
        if !typed && String::from_utf8_lossy(&shown).contains(prompt) {
            fs::File::from(OwnedFd::try_clone(&pty.master).unwrap()).write_all(keys).unwrap();
            typed = true;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!("timed out after: {}", String::from_utf8_lossy(&shown));
        }
    }
    (String::from_utf8_lossy(&shown).into_owned(), child.wait().unwrap().code())
}

#[test]
fn in_a_terminal_the_command_sees_a_terminal() {
    let repo = Repo::new(
        "test -t 0 && test -t 1 && test -t 2 && stty size && printf '\\033[32mgreen\\033[0m\\n' && \
         printf 'name? ' && read name && echo \"hi $name\" && sleep 0.2 && exit 3",
    );
    let (shown, code) = in_terminal(&repo, "name? ", b"eric\r");
    assert!(shown.contains("33 101\r\n\x1b[32mgreen\x1b[0m\r\nname? eric\r\nhi eric\r\n"), "{shown:?}");
    assert_eq!(code, Some(3));
}

#[test]
fn a_promise_made_in_a_terminal_is_plain_text() {
    let repo = Repo::new("printf ' 50%%\\r100%%\\r\\n\\033[1;32mok\\033[0m\\n'");
    let (_, code) = in_terminal(&repo, "", b"");
    assert_eq!(code, Some(0));
    let promise = repo.promise();
    let output: Vec<_> = promise.lines().skip_while(|line| !line.ends_with(" output:")).skip(1).collect();
    assert_eq!(output.len(), 2, "{promise}");
    assert!(output[0].ends_with(" 100%") && output[1].ends_with(" ok"), "{promise}");
}

#[test]
fn ctrl_c_reaches_the_command_and_keeps_the_promise() {
    let repo = Repo::new("test ! -t 1 || { echo waiting; exec sleep 20; }");
    repo.run_ok();
    let (shown, code) = in_terminal(&repo, "waiting", b"\x03");
    assert_eq!(code, Some(130), "{shown:?}");
    assert!(shown.contains("interrupted"), "{shown:?}");
    assert_eq!(repo.promises().len(), 1);
}
