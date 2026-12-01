//! Which streams are rich: a terminal, not `--json`, not an agent, `TERM` not `dumb`. Color is
//! rich and `NO_COLOR` unset or empty. The decision is pure; [`Screen::detect`] gathers the facts.

use nix::libc::winsize;
use std::io::{IsTerminal, stderr, stdout};
use std::os::fd::{AsFd, AsRawFd};

/// The width when the terminal gives none.
const DEFAULT_WIDTH: usize = 80;

/// How to write to one stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Look {
    pub rich: bool,
    pub color: bool,
    /// The columns of the terminal; never 0.
    pub width: usize,
}

/// The environment and the command line, as far as they decide a [`Look`].
#[derive(Clone, Copy, Debug)]
pub(crate) struct Hints<'a> {
    pub json: bool,
    pub term: Option<&'a str>,
    pub no_color: Option<&'a str>,
}

impl Look {
    /// A pipe, a file, `--json` or an agent: the text of today, byte for byte.
    pub(crate) const PLAIN: Self = Self {
        rich: false,
        color: false,
        width: DEFAULT_WIDTH,
    };

    /// The look of a stream: rich when it is a terminal, `hints.json` is off, the caller is not
    /// an `agent` and `TERM` is not `dumb`. `width` is asked only for a rich stream.
    pub(crate) fn decide(
        is_tty: bool,
        agent: bool,
        hints: &Hints<'_>,
        width: impl FnOnce() -> usize,
    ) -> Self {
        if !is_tty || agent || hints.json || hints.term == Some("dumb") {
            return Self::PLAIN;
        }
        let width = width();
        Self {
            rich: true,
            color: hints.no_color.is_none_or(str::is_empty),
            width: if width == 0 { DEFAULT_WIDTH } else { width },
        }
    }
}

/// The look of stdout and of stderr.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Screen {
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "the rich output of the commands reads it, in the next commit"
        )
    )]
    pub out: Look,
    pub err: Look,
}

impl Screen {
    /// Looks at the streams, the terminal and the environment. `agent` is asked at most once,
    /// and only when a stream is a terminal and `json` is off.
    pub(crate) fn detect(json: bool, agent: impl FnOnce() -> bool) -> Self {
        let term = std::env::var("TERM").ok();
        let no_color = std::env::var_os("NO_COLOR").map(|v| v.to_string_lossy().into_owned());
        let hints = Hints {
            json,
            term: term.as_deref(),
            no_color: no_color.as_deref(),
        };
        Self::from_parts(
            stdout().is_terminal(),
            stderr().is_terminal(),
            agent,
            &hints,
            |stream| match stream {
                Stream::Out => columns_of(&stdout()),
                Stream::Err => columns_of(&stderr()),
            },
        )
    }

    /// `width_of` is asked for a stream only when that stream is rich.
    fn from_parts(
        out_tty: bool,
        err_tty: bool,
        agent: impl FnOnce() -> bool,
        hints: &Hints<'_>,
        width_of: impl Fn(Stream) -> usize,
    ) -> Self {
        let agent = !hints.json && (out_tty || err_tty) && agent();
        Self {
            out: Look::decide(out_tty, agent, hints, || width_of(Stream::Out)),
            err: Look::decide(err_tty, agent, hints, || width_of(Stream::Err)),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stream {
    Out,
    Err,
}

fn columns_of(stream: &impl AsFd) -> usize {
    window_size(stream).map_or(0, |(cols, _)| cols)
}

mod ioctl {
    use nix::libc::{TIOCGWINSZ, winsize};

    nix::ioctl_read_bad!(
        /// `TIOCGWINSZ`: the size of the terminal behind a file descriptor.
        tiocgwinsz,
        TIOCGWINSZ,
        winsize
    );
}

/// The columns and rows of the terminal behind `stream`; `None` when it is none or does not
/// say. It asks that descriptor and nothing else: no `/dev/tty`, no `tput` child.
pub(crate) fn window_size(stream: &impl AsFd) -> Option<(usize, usize)> {
    let mut size = winsize {
        ws_row: 0,
        ws_col: 0,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: the descriptor is open for the call, and `size` is the `winsize` that the
    // request fills in.
    unsafe { ioctl::tiocgwinsz(stream.as_fd().as_raw_fd(), &raw mut size) }.ok()?;
    Some((usize::from(size.ws_col), usize::from(size.ws_row)))
}

#[cfg(test)]
mod tests;
