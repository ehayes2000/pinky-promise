//! Turns raw terminal output into the text kept in a promise.
//!
//! Every line starts with the time it was printed. That is useful to a reader,
//! and it is also what lets two branches each replace the promise without a
//! merge conflict. Git calls a deleted and an added file a rename when they are
//! at least 50% similar, and two branches renaming one file differently
//! conflict. It compares files in chunks that end at a newline or after 64
//! bytes, so a time at the start of each line makes that line's first chunk
//! unique to the run. For the same reason long lines are wrapped, so that most
//! of the file is first chunks, and the whole log is capped, because chunk
//! hashes start to collide in big files.

use std::collections::VecDeque;

use jiff::{Timestamp, ZonedDateTime, tz::TimeZone};
use vte::{Params, Parser, Perform};

/// Longest piece of text on one line, in bytes, not counting the time.
const WRAP: usize = 80;
/// The start and the end of the output are kept, up to this many bytes each.
const HALF: usize = 500_000;
/// Longest single line kept, in bytes, before wrapping.
const LONGEST_LINE: usize = 64 * 1024;

#[derive(Clone, Copy)]
pub enum Stream {
    Out,
    Err,
}

pub struct Transcript {
    zone: TimeZone,
    secrets: Vec<Secret>,
    streams: [(Parser, Screen); 2],
    log: Log,
}

pub struct Secret {
    name: String,
    value: String,
}

/// Values of environment variables that look like credentials.
pub fn secrets_from_env() -> Vec<Secret> {
    let mut secrets: Vec<_> = std::env::vars_os()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
        .filter(|(name, value)| {
            let name = name.to_ascii_uppercase();
            let sensitive = ["TOKEN", "KEY", "SECRET", "PASSWORD"].iter().any(|end| name.ends_with(end));
            // Short values would also match ordinary text.
            sensitive && value.len() >= 8
        })
        .map(|(name, value)| Secret { name, value })
        .collect();
    // Longest first, in case one value contains another.
    secrets.sort_by_key(|secret| std::cmp::Reverse(secret.value.len()));
    secrets
}

impl Transcript {
    pub fn new(zone: TimeZone, secrets: Vec<Secret>) -> Self {
        Self { zone, secrets, streams: Default::default(), log: Log::default() }
    }

    pub fn feed(&mut self, stream: Stream, bytes: &[u8]) {
        let (parser, screen) = &mut self.streams[stream as usize];
        screen.now = Timestamp::now();
        parser.advance(screen, bytes);
        for (time, line) in std::mem::take(&mut screen.done) {
            self.log.push(&render_line(&self.zone, time, &self.secrets, &line));
        }
    }

    /// The finished text: `header` stamped with the start time, then the output.
    pub fn finish(mut self, started: &ZonedDateTime, header: &[String]) -> String {
        for (_, screen) in &mut self.streams {
            if !screen.line.is_empty() {
                screen.end_line();
            }
            for (time, line) in std::mem::take(&mut screen.done) {
                self.log.push(&render_line(&self.zone, time, &self.secrets, &line));
            }
        }
        let mut text: String = header
            .iter()
            .flat_map(|line| line.split('\n'))
            .map(|line| render_line(&self.zone, started.timestamp(), &self.secrets, line))
            .collect();
        text += &self.log.into_text();
        text
    }
}

fn render_line(zone: &TimeZone, time: Timestamp, secrets: &[Secret], line: &str) -> String {
    let mut line = line.trim_end().to_owned();
    for secret in secrets {
        if line.contains(&secret.value) {
            line = line.replace(&secret.value, &format!("[redacted {}]", secret.name));
        }
    }
    let stamp = time.to_zoned_datetime(zone.clone()).strftime("%H:%M:%S%.3f").to_string();
    if line.is_empty() {
        return stamp + "\n";
    }
    let mut text = String::new();
    let mut rest = line.as_str();
    while !rest.is_empty() {
        let mark = if text.is_empty() { "" } else { "| " };
        let (piece, tail) = rest.split_at(rest.floor_char_boundary(WRAP));
        text += &format!("{stamp} {mark}{piece}\n");
        rest = tail;
    }
    text
}

/// Follows just enough terminal behaviour to recover plain lines: colours and
/// cursor movement are dropped, and a progress bar that redraws itself with
/// carriage returns leaves only its last state.
#[derive(Default)]
struct Screen {
    now: Timestamp,
    line: String,
    line_started: Timestamp,
    overwrite: bool,
    done: Vec<(Timestamp, String)>,
}

impl Screen {
    fn end_line(&mut self) {
        let time = if self.line.is_empty() { self.now } else { self.line_started };
        self.done.push((time, std::mem::take(&mut self.line)));
        self.overwrite = false;
    }

    fn put(&mut self, c: char) {
        if std::mem::take(&mut self.overwrite) {
            self.line.clear();
        }
        if self.line.is_empty() {
            self.line_started = self.now;
        }
        if self.line.len() < LONGEST_LINE {
            self.line.push(c);
        }
    }
}

impl Perform for Screen {
    fn print(&mut self, c: char) {
        self.put(c);
    }

    fn execute(&mut self, byte: u8) {
        match byte {
            b'\n' => self.end_line(),
            b'\r' => self.overwrite = true,
            b'\t' => self.put('\t'),
            0x08 => drop(self.line.pop()),
            _ => {}
        }
    }

    fn csi_dispatch(&mut self, params: &Params, _: &[u8], _: bool, action: char) {
        let whole_line = params.iter().next().is_some_and(|p| p == [2]);
        if action == 'K' && (self.overwrite || whole_line) {
            self.line.clear();
            self.overwrite = false;
        }
    }
}

/// Keeps the start and end of the output and drops the middle.
#[derive(Default)]
struct Log {
    head: String,
    tail: VecDeque<String>,
    tail_bytes: usize,
    dropped: usize,
}

impl Log {
    /// `text` is one or more whole lines.
    fn push(&mut self, text: &str) {
        if self.tail.is_empty() && self.head.len() + text.len() <= HALF {
            self.head += text;
            return;
        }
        self.tail_bytes += text.len();
        self.tail.push_back(text.to_owned());
        while self.tail_bytes > HALF {
            let Some(oldest) = self.tail.pop_front() else { break };
            self.tail_bytes -= oldest.len();
            self.dropped += 1;
        }
    }

    fn into_text(self) -> String {
        let mut text = self.head;
        if self.dropped > 0 {
            text += &format!("[{} lines left out]\n", self.dropped);
        }
        text.extend(self.tail);
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn transcript(secrets: Vec<Secret>) -> Transcript {
        Transcript::new(TimeZone::UTC, secrets)
    }

    /// The recorded output with the time taken off each line.
    fn plain(transcript: Transcript) -> Vec<String> {
        let text = transcript.finish(&Timestamp::UNIX_EPOCH.to_zoned_datetime(TimeZone::UTC), &[]);
        text.lines().map(|line| line.get(13..).unwrap_or_default().to_owned()).collect()
    }

    #[test]
    fn colours_and_progress_bars_become_plain_lines() {
        let mut t = transcript(vec![]);
        t.feed(Stream::Out, b"\x1b[32mok\x1b[0m one\r\n 10%\r 50%\r100%\r\n");
        t.feed(Stream::Out, b"building...\r\x1b[Kdone\n\x1b]0;title\x07last");
        assert_eq!(plain(t), ["ok one", "100%", "done", "last"]);
    }

    #[test]
    fn text_split_between_reads_is_joined() {
        let mut t = transcript(vec![]);
        for byte in "caf\u{e9} \x1b[1;31mred\x1b[0m\n".as_bytes() {
            t.feed(Stream::Out, &[*byte]);
        }
        assert_eq!(plain(t), ["caf\u{e9} red"]);
    }

    #[test]
    fn streams_do_not_mix_within_a_line() {
        let mut t = transcript(vec![]);
        t.feed(Stream::Out, b"out ");
        t.feed(Stream::Err, b"err\n");
        t.feed(Stream::Out, b"put\n");
        assert_eq!(plain(t), ["err", "out put"]);
    }

    #[test]
    fn long_lines_wrap_without_splitting_characters() {
        let line = "\u{2500}".repeat(100);
        let mut t = transcript(vec![]);
        t.feed(Stream::Out, format!("{line}\n").as_bytes());
        let lines = plain(t);
        assert!(lines.len() > 1 && lines.iter().all(|l| l.len() <= WRAP + 2));
        let joined: String = lines.iter().map(|l| l.trim_start_matches("| ")).collect();
        assert_eq!(joined, line);
    }

    #[test]
    fn secrets_are_redacted() {
        let secret = Secret { name: "API_TOKEN".into(), value: "hunter2hunter2".into() };
        let mut t = transcript(vec![secret]);
        t.feed(Stream::Out, b"auth: \x1b[1mhunter2hun\x1b[0mter2!\n");
        assert_eq!(plain(t), ["auth: [redacted API_TOKEN]!"]);
    }

    #[test]
    fn big_logs_keep_both_ends() {
        let mut t = transcript(vec![]);
        for i in 0..100_000 {
            t.feed(Stream::Out, format!("line {i}\n").as_bytes());
        }
        let text = t.finish(&ZonedDateTime::now(), &[]);
        assert!(text.len() < 2 * HALF + 100);
        assert!(text.contains("line 0\n") && text.contains("line 99999\n"));
        assert!(text.contains(" lines left out]\n") && !text.contains("line 50000\n"));
    }
}
