//! Runs a command so that it behaves as if pinky weren't there, while copying
//! what it prints.
//!
//! Each output that is a terminal is given to the command as a pseudo-terminal,
//! so it keeps its colours and progress bars. Anything else becomes a pipe, so
//! `pinky run | less` and `2>errors` see what they would have seen.

use std::fs::File;
use std::io::{self, IsTerminal, Read, Write, stderr, stdin, stdout};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use nix::errno::Errno;
use nix::fcntl::{FcntlArg, FdFlag, OFlag, fcntl};
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use nix::pty::{OpenptyResult, Winsize, openpty};
use nix::sys::signal::{Signal, kill};
use nix::sys::termios::{SetArg, Termios, cfmakeraw, tcgetattr, tcsetattr};
use nix::unistd::{Pid, getpgrp, setsid, tcgetpgrp};
use rootcause::Result;
use rootcause::prelude::ResultExt;
use signal_hook::consts::{SIGCHLD, SIGHUP, SIGINT, SIGTERM, SIGWINCH};
use signal_hook::iterator::backend::SignalDelivery;
use signal_hook::iterator::exfiltrator::SignalOnly;

use crate::transcript::{Stream, Transcript};

const CTRL_C: u8 = 3;
/// Once the command has exited, output is over after this long without any.
const QUIET: Duration = Duration::from_millis(50);
/// But something it left running can't hold pinky up for longer than this.
const LINGER: Duration = Duration::from_secs(1);

pub struct Outcome {
    pub code: u8,
    /// Someone stopped the run, so its result says nothing about the code.
    pub interrupted: bool,
    /// All of the output was seen.
    pub complete: bool,
}

struct Source {
    from: File,
    stream: Stream,
}

pub fn run(command: &str, args: &[String], cwd: &Path, transcript: &mut Transcript) -> Result<Outcome> {
    let (out_tty, err_tty) = (stdout().is_terminal(), stderr().is_terminal());
    let pty = if out_tty || err_tty { Some(open_pty(out_tty)?) } else { None };
    // In the foreground of a terminal, the command gets the pseudo-terminal as
    // its own and keys go straight to it, Ctrl-C included. Otherwise it stays in
    // our process group and the real terminal signals us both.
    let interactive = pty.is_some() && stdin().is_terminal() && tcgetpgrp(stdin()) == Ok(getpgrp());

    let (receiver, sender) = UnixStream::pair()?;
    let signals = [SIGCHLD, SIGWINCH, SIGINT, SIGTERM, SIGHUP];
    let mut signals = SignalDelivery::with_pipe(receiver, sender, SignalOnly, signals)?;

    let mut shell = Command::new("sh");
    // `"$@"` hands extra arguments over without the shell reinterpreting them.
    let script = if args.is_empty() { command.to_owned() } else { format!("{command} \"$@\"") };
    shell.args(["-c", &script, "sh"]).args(args).current_dir(cwd);
    let slave = || -> Result<Option<Stdio>> {
        Ok(pty.as_ref().map(|pty| pty.slave.try_clone()).transpose()?.map(Stdio::from))
    };
    if interactive {
        shell.stdin(slave()?.unwrap_or(Stdio::inherit()));
        // SAFETY: both calls are async-signal-safe.
        unsafe {
            shell.pre_exec(|| {
                setsid()?;
                if libc::ioctl(0, libc::TIOCSCTTY as _, 0) == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    shell.stdout(if out_tty { slave()?.unwrap_or(Stdio::piped()) } else { Stdio::piped() });
    shell.stderr(if err_tty { slave()?.unwrap_or(Stdio::piped()) } else { Stdio::piped() });

    let raw = if interactive { Some(RawMode::enter()?) } else { None };
    let mut child = shell.spawn().context("can't start sh")?;
    let child_pid = Pid::from_raw(child.id() as i32);

    let mut sources = Vec::new();
    if let Some(pipe) = child.stdout.take() {
        sources.push(Source { from: File::from(OwnedFd::from(pipe)), stream: Stream::Out });
    }
    if let Some(pipe) = child.stderr.take() {
        sources.push(Source { from: File::from(OwnedFd::from(pipe)), stream: Stream::Err });
    }
    // The slave stays open here until the output has been read: closing the last
    // one can throw away what is still buffered.
    let (mut keyboard, _slave) = match pty {
        Some(pty) => {
            let master = File::from(pty.master);
            let stream = if out_tty { Stream::Out } else { Stream::Err };
            sources.push(Source { from: master.try_clone()?, stream });
            (Some(master), Some(pty.slave))
        }
        None => (None, None),
    };
    let window = keyboard.as_ref().map(File::try_clone).transpose()?;
    if !interactive {
        keyboard = None;
    }

    let mut interrupted = false;
    let mut complete = true;
    let mut exited: Option<(ExitStatus, Instant)> = None;
    let mut buffer = vec![0; 64 * 1024];
    loop {
        let timeout = match exited {
            Some((_, at)) if sources.is_empty() || at.elapsed() > LINGER => break,
            Some(_) => PollTimeout::try_from(QUIET)?,
            None => PollTimeout::NONE,
        };
        let real_stdin = stdin();
        let mut fds = vec![readable(signals.get_read().as_fd())];
        fds.extend(sources.iter().map(|source| readable(source.from.as_fd())));
        if keyboard.is_some() {
            fds.push(readable(real_stdin.as_fd()));
        }
        match poll(&mut fds, timeout) {
            Ok(0) => break,
            Err(Errno::EINTR) => continue,
            result => result?,
        };
        let ready: Vec<bool> = fds.iter().map(|fd| fd.any().unwrap_or(true)).collect();
        drop(fds);

        let mut index = 0;
        sources.retain_mut(|source| {
            index += 1;
            if !ready[index] {
                return true;
            }
            match source.from.read(&mut buffer) {
                Ok(0) => false,
                Ok(n) => {
                    transcript.feed(source.stream, &buffer[..n]);
                    // If nobody is reading our output any more, stop reading the
                    // command's, so that it finds out the same way.
                    let delivered = pass_on(source.stream, &buffer[..n]).is_ok();
                    complete &= delivered;
                    delivered
                }
                Err(error) => matches!(error.kind(), io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock),
            }
        });

        if let Some(master) = &mut keyboard
            && ready[ready.len() - 1]
        {
            // Straight from the descriptor: `Stdin` would buffer.
            match nix::unistd::read(stdin(), &mut buffer) {
                Ok(0) | Err(Errno::EIO) => keyboard = None,
                Ok(n) => {
                    interrupted |= buffer[..n].contains(&CTRL_C);
                    // Input the command isn't reading is dropped, as a terminal does.
                    let _ = master.write(&buffer[..n]);
                }
                Err(_) => {}
            }
        }

        if ready[0] {
            for signal in signals.pending() {
                match signal {
                    SIGWINCH => {
                        if let Some(window) = &window {
                            copy_window_size(out_tty, window);
                        }
                    }
                    SIGCHLD => {
                        if exited.is_none() {
                            exited = child.try_wait()?.map(|status| (status, Instant::now()));
                        }
                    }
                    SIGINT => interrupted = true,
                    // Sent to pinky alone, so the command hasn't heard.
                    other => {
                        interrupted = true;
                        if exited.is_none() {
                            let _ = kill(child_pid, Signal::try_from(other)?);
                        }
                    }
                }
            }
        }
    }
    drop(raw);

    let status = match exited {
        Some((status, _)) => status,
        None => child.wait()?,
    };
    let code = match status.signal() {
        Some(signal) => 128 + signal,
        None => status.code().unwrap_or(1),
    };
    // Shells report a command killed by a signal as 128 plus its number.
    interrupted |= [SIGINT, SIGTERM, SIGHUP].contains(&(code - 128));
    Ok(Outcome { code: code as u8, interrupted, complete })
}

fn readable(fd: BorrowedFd<'_>) -> PollFd<'_> {
    PollFd::new(fd, PollFlags::POLLIN)
}

fn pass_on(stream: Stream, bytes: &[u8]) -> io::Result<()> {
    match stream {
        Stream::Out => {
            let mut out = stdout().lock();
            out.write_all(bytes)?;
            out.flush()
        }
        Stream::Err => stderr().lock().write_all(bytes),
    }
}

/// A pseudo-terminal with the size and settings of the real one.
fn open_pty(out_tty: bool) -> Result<OpenptyResult> {
    let settings = if out_tty { tcgetattr(stdout()) } else { tcgetattr(stderr()) }.ok();
    let pty = openpty(None::<&Winsize>, settings.as_ref()).context("can't open a pseudo-terminal")?;
    for fd in [&pty.master, &pty.slave] {
        fcntl(fd, FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC))?;
    }
    let flags = OFlag::from_bits_retain(fcntl(&pty.master, FcntlArg::F_GETFL)?);
    fcntl(&pty.master, FcntlArg::F_SETFL(flags | OFlag::O_NONBLOCK))?;
    copy_window_size(out_tty, &pty.master);
    Ok(pty)
}

fn copy_window_size(out_tty: bool, to: &impl AsRawFd) {
    let from = if out_tty { stdout().as_raw_fd() } else { stderr().as_raw_fd() };
    let mut size = Winsize { ws_row: 0, ws_col: 0, ws_xpixel: 0, ws_ypixel: 0 };
    // SAFETY: both requests take a pointer to a winsize, which outlives the calls.
    unsafe {
        if libc::ioctl(from, libc::TIOCGWINSZ as _, &mut size) == 0 {
            libc::ioctl(to.as_raw_fd(), libc::TIOCSWINSZ as _, &size);
        }
    }
}

/// Sends keys through untouched, and puts the terminal back when dropped.
struct RawMode {
    original: Termios,
}

impl RawMode {
    fn enter() -> Result<Self> {
        let original = tcgetattr(stdin())?;
        let mut raw = original.clone();
        cfmakeraw(&mut raw);
        tcsetattr(stdin(), SetArg::TCSANOW, &raw)?;
        Ok(Self { original })
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        let _ = tcsetattr(stdin(), SetArg::TCSADRAIN, &self.original);
    }
}
