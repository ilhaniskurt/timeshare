//! Runs an external tool for the install adapters.

use std::collections::VecDeque;
use std::ffi::OsStr;
use std::io::{self, Read};
use std::path::Path;
use std::process::{Command, Stdio};
use timeshare_app::ports::install::InstallError;

const STDERR_LINES: usize = 20;

/// What one run of an external tool is.
pub(crate) struct Tool<'a> {
    pub name: &'a str,
    pub program: &'a Path,
    /// Names the run in the error text when the tool prints nothing.
    pub label: &'a str,
    /// Environment on top of the caller's; empty when nobody watches.
    pub env: &'a [(&'a str, &'a str)],
    /// Sees each piece of stderr, split at `\n` and `\r`. Returns true for a piece that only
    /// redraws a progress bar: it stays out of the error text.
    pub on_line: Option<&'a dyn Fn(&str) -> bool>,
}

impl<'a> Tool<'a> {
    /// A run that nobody watches: no extra environment, stderr is not streamed.
    pub(crate) fn quiet(tool: &'a str, program: &'a Path, label: &'a str) -> Self {
        Self {
            name: tool,
            program,
            label,
            env: &[],
            on_line: None,
        }
    }
}

/// Runs `program args...` with no stdin and returns its stdout. A failure carries the last
/// stderr lines, or `"{label} exited with {status}"` when stderr is empty.
pub(crate) fn run_tool<S: AsRef<OsStr>>(
    spec: &Tool<'_>,
    args: &[S],
    spawn_error: impl FnOnce(&io::Error) -> String,
) -> Result<Vec<u8>, InstallError> {
    let mut command = Command::new(spec.program);
    command.args(args).stdin(Stdio::null());
    match spec.on_line {
        None if spec.env.is_empty() => run_quiet(spec, command, spawn_error),
        _ => run_streamed(spec, command, spawn_error),
    }
}

fn run_quiet(
    spec: &Tool<'_>,
    mut command: Command,
    spawn_error: impl FnOnce(&io::Error) -> String,
) -> Result<Vec<u8>, InstallError> {
    let out = command
        .output()
        .map_err(|e| InstallError::tool(spec.name, spawn_error(&e)))?;
    if out.status.success() {
        return Ok(out.stdout);
    }
    let mut tail = Tail::new(&|_| false);
    tail.feed(&out.stderr);
    Err(failure(spec, &out.status.to_string(), &tail.finish()))
}

/// The error of a failed run: the tail, or the label and the status when stderr said nothing.
fn failure(spec: &Tool<'_>, status: &str, tail: &[String]) -> InstallError {
    let message = if tail.is_empty() {
        format!("{} exited with {status}", spec.label)
    } else {
        tail.join("\n")
    };
    InstallError::tool(spec.name, message)
}

/// Like `run_quiet`, but stderr goes through [`Tail`] while the tool runs. Both pipes are read
/// to their end, so a grandchild that keeps one open holds this up, as `output()` does.
fn run_streamed(
    spec: &Tool<'_>,
    mut command: Command,
    spawn_error: impl FnOnce(&io::Error) -> String,
) -> Result<Vec<u8>, InstallError> {
    let mut child = command
        .envs(spec.env.iter().copied())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| InstallError::tool(spec.name, spawn_error(&e)))?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let on_line = spec.on_line.unwrap_or(&|_| false);
    let (out, tail) = std::thread::scope(|scope| {
        let reader = scope.spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut pipe) = stdout {
                pipe.read_to_end(&mut buf)?;
            }
            Ok::<_, io::Error>(buf)
        });
        let tail = read_tail(stderr, on_line);
        let out = reader
            .join()
            .unwrap_or_else(|_| Err(io::Error::other("the stdout reader panicked")));
        (out, tail)
    });
    let io_error =
        |e: &io::Error| InstallError::tool(spec.name, format!("cannot read output: {e}"));
    let out = out.map_err(|e| io_error(&e))?;
    let tail = tail.map_err(|e| io_error(&e))?;
    let status = child.wait().map_err(|e| io_error(&e))?;
    if status.success() {
        return Ok(out);
    }
    Err(failure(spec, &status.to_string(), &tail))
}

fn read_tail(stderr: Option<impl Read>, on_line: &dyn Fn(&str) -> bool) -> io::Result<Vec<String>> {
    let mut tail = Tail::new(on_line);
    if let Some(mut pipe) = stderr {
        let mut chunk = [0_u8; 8192];
        loop {
            match pipe.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => tail.feed(chunk.get(..n).unwrap_or_default()),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
    }
    Ok(tail.finish())
}

/// Splits stderr into lines and keeps the last ones that are not progress.
///
/// A piece ends at `\n` or `\r`. A piece that ends in `\r` and is not followed by `\n` was
/// drawn over by what came next: it is a redraw, which `on_line` sees and the error text never
/// has. A piece that ends in `\n` or `\r\n` is a line: it goes to `on_line` and is kept unless
/// `on_line` says it only draws a progress bar. A blank line is kept as it is. The bytes of a
/// piece are converted once it is complete, so a multi-byte character split between two reads
/// survives. Both the quiet and the streamed run use this, so the same stderr gives the same
/// text.
struct Tail<'a> {
    on_line: &'a dyn Fn(&str) -> bool,
    piece: Vec<u8>,
    /// A piece that ended in `\r`: a line when `\n` follows, a redraw otherwise.
    after_cr: Option<String>,
    kept: VecDeque<String>,
}

impl<'a> Tail<'a> {
    fn new(on_line: &'a dyn Fn(&str) -> bool) -> Self {
        Self {
            on_line,
            piece: Vec::new(),
            after_cr: None,
            kept: VecDeque::new(),
        }
    }

    fn feed(&mut self, bytes: &[u8]) {
        for &b in bytes {
            if !self.resolve_cr(b) {
                self.byte(b);
            }
        }
    }

    /// Settles a piece that ended in `\r` by the byte after it. True when `b` was the `\n` of
    /// a `\r\n` and is used up.
    fn resolve_cr(&mut self, b: u8) -> bool {
        let Some(piece) = self.after_cr.take() else {
            return false;
        };
        if b == b'\n' {
            self.line(piece);
            return true;
        }
        self.redraw(&piece);
        false
    }

    fn byte(&mut self, b: u8) {
        match b {
            b'\n' => {
                let text = self.take_piece();
                self.line(text);
            }
            b'\r' => self.after_cr = Some(self.take_piece()),
            _ => self.piece.push(b),
        }
    }

    fn take_piece(&mut self) -> String {
        let text = String::from_utf8_lossy(&self.piece).into_owned();
        self.piece.clear();
        text
    }

    fn redraw(&self, text: &str) {
        if !text.trim().is_empty() {
            (self.on_line)(text.trim());
        }
    }

    fn line(&mut self, text: String) {
        let progress = !text.trim().is_empty() && (self.on_line)(text.trim());
        if !progress {
            if self.kept.len() == STDERR_LINES {
                self.kept.pop_front();
            }
            self.kept.push_back(text);
        }
    }

    fn finish(mut self) -> Vec<String> {
        // A last piece that ends in `\r` has no line after it to overwrite it: it is a line
        // (unless the observer says it is a bar), as it is for a run that nobody watches.
        if let Some(piece) = self.after_cr.take() {
            self.line(piece);
        }
        if !self.piece.is_empty() {
            let text = self.take_piece();
            self.line(text);
        }
        self.kept.into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::fmt::Write as _;

    fn bar(line: &str) -> bool {
        line.starts_with("Building [")
    }

    fn tail_of(chunks: &[&[u8]]) -> Vec<String> {
        let mut tail = Tail::new(&bar);
        for c in chunks {
            tail.feed(c);
        }
        tail.finish()
    }

    #[test]
    fn a_bar_overwritten_by_an_error_leaves_the_error() {
        let text = b"   Compiling a v1\n    Building [==>   ] 0/1: a   \rerror[E1]: bad\n  --> x\n";
        assert_eq!(
            tail_of(&[text]),
            ["   Compiling a v1", "error[E1]: bad", "  --> x"]
        );
    }

    #[test]
    fn blank_lines_stay_and_crlf_adds_none() {
        assert_eq!(
            tail_of(&[b"a\n\nb\r\n\r\nc  \r\nd"]),
            ["a", "", "b", "", "c  ", "d"]
        );
    }

    #[test]
    fn a_piece_ended_by_a_bare_cr_is_a_redraw_and_never_kept_unless_it_ends_the_output() {
        let seen = std::cell::RefCell::new(Vec::new());
        let note = |l: &str| {
            seen.borrow_mut().push(l.to_owned());
            false
        };
        let mut tail = Tail::new(&note);
        tail.feed(b"real\n Downloading 3 crates   \r Fetch 1 complete\rerror: x\n tail \r");
        assert_eq!(tail.finish(), ["real", "error: x", " tail "]);
        assert_eq!(
            *seen.borrow(),
            [
                "real",
                "Downloading 3 crates",
                "Fetch 1 complete",
                "error: x",
                "tail"
            ]
        );
    }

    #[test]
    fn a_last_piece_ended_by_a_bare_cr_is_kept_but_a_bar_is_not() {
        assert_eq!(
            tail_of(&[b"error: boom\rcould not run\r"]),
            ["could not run"]
        );
        assert_eq!(tail_of(&[b"a\nboom\r"]), ["a", "boom"]);
        assert_eq!(tail_of(&[b"a\n    Building [==>] 1/2: x\r"]), ["a"]);
    }

    #[test]
    fn a_character_split_between_reads_survives() {
        let bytes = "wür\n".as_bytes();
        let (a, b) = bytes.split_at(2);
        assert_eq!(tail_of(&[a, b]), ["wür"]);
    }

    #[test]
    fn only_the_last_lines_are_kept() {
        let mut text = String::new();
        for i in 1..=30 {
            writeln!(text, "line {i}").ok();
        }
        let kept = tail_of(&[text.as_bytes()]);
        assert_eq!(kept.len(), STDERR_LINES);
        assert_eq!(kept.first().map(String::as_str), Some("line 11"));
    }

    #[test]
    fn invalid_utf8_is_converted_lossily() {
        assert_eq!(tail_of(&[b"a\xffb\n"]), ["a\u{fffd}b"]);
    }

    proptest! {
        #[test]
        fn chunking_does_not_change_the_result(
            bytes in prop::collection::vec(any::<u8>(), 0..200),
            cut in 0_usize..200,
        ) {
            let cut = cut.min(bytes.len());
            let (a, b) = bytes.split_at(cut);
            prop_assert_eq!(tail_of(&[a, b]), tail_of(&[&bytes]));
        }
    }
}
