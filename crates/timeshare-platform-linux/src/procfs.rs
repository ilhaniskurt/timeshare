use std::io;

const BOOT_ID: &str = "/proc/sys/kernel/random/boot_id";

/// The fields timeshare reads from `/proc/<pid>/stat`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Stat {
    pub state: char,
    pub ppid: u32,
    pub pgid: u32,
    pub start_ticks: u64,
    /// User-mode CPU time in clock ticks.
    pub utime: u64,
    /// Kernel-mode CPU time in clock ticks.
    pub stime: u64,
    /// User-mode CPU time of waited-for children in clock ticks.
    pub cutime: u64,
    /// Kernel-mode CPU time of waited-for children in clock ticks.
    pub cstime: u64,
    /// Resident set size in pages.
    pub rss: u64,
}

impl Stat {
    /// Zombie (`Z`) or dead (`X`): takes no useful signal, and the pid will be free soon.
    pub(crate) fn is_dead(&self) -> bool {
        matches!(self.state, 'Z' | 'X')
    }
}

/// Why a stat could not be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StatError {
    /// No such process.
    Missing,
    /// Permission denied, a parse failure or another I/O error.
    Unreadable,
}

pub(crate) fn read_stat(pid: u32) -> Result<Stat, StatError> {
    match std::fs::read(format!("/proc/{pid}/stat")) {
        Ok(line) => parse_stat(&line).ok_or(StatError::Unreadable),
        // ESRCH: the process ended while the file was being read.
        Err(e) if e.kind() == io::ErrorKind::NotFound || e.raw_os_error() == Some(libc::ESRCH) => {
            Err(StatError::Missing)
        }
        Err(_) => Err(StatError::Unreadable),
    }
}

/// Parses a stat line. `comm` (field 2) is raw bytes that may contain spaces, `)` and
/// a UTF-8 sequence cut short, so the fields are counted from the last `)`: state is
/// field 3, ppid 4, pgrp 5, utime 14, stime 15, cutime 16, cstime 17, starttime 22, rss 24. Only the part after it must be text.
pub(crate) fn parse_stat(line: &[u8]) -> Option<Stat> {
    let close = line.iter().rposition(|&b| b == b')')?;
    let rest = std::str::from_utf8(&line[close + 1..]).ok()?;
    let fields: Vec<&str> = rest.split_whitespace().collect();
    let field = |n: usize| fields.get(n - 3).copied();
    let mut state = field(3)?.chars();
    let s = state.next()?;
    if state.next().is_some() {
        return None;
    }
    Some(Stat {
        state: s,
        ppid: field(4)?.parse().ok()?,
        pgid: field(5)?.parse().ok()?,
        utime: field(14)?.parse().ok()?,
        stime: field(15)?.parse().ok()?,
        cutime: field(16)?.parse().ok()?,
        cstime: field(17)?.parse().ok()?,
        start_ticks: field(22)?.parse().ok()?,
        rss: field(24)?.parse().ok()?,
    })
}

pub(crate) fn read_boot_id() -> Option<String> {
    let id = std::fs::read_to_string(BOOT_ID).ok()?;
    let id = id.trim();
    (!id.is_empty()).then(|| id.to_owned())
}

/// `/proc/<pid>/comm` without the trailing newline (lossy UTF-8).
pub(crate) fn read_comm(pid: u32) -> Option<String> {
    let raw = std::fs::read(format!("/proc/{pid}/comm")).ok()?;
    Some(
        String::from_utf8_lossy(&raw)
            .trim_end_matches('\n')
            .to_owned(),
    )
}

/// `/proc/<pid>/cmdline` split at NUL (lossy UTF-8). Empty for kernel threads and zombies.
pub(crate) fn read_argv(pid: u32) -> Option<Vec<String>> {
    let raw = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    let raw = raw.strip_suffix(&[0]).unwrap_or(&raw);
    if raw.is_empty() {
        return Some(Vec::new());
    }
    Some(
        raw.split(|&b| b == 0)
            .map(|a| String::from_utf8_lossy(a).into_owned())
            .collect(),
    )
}

/// The target of `/proc/<pid>/exe`; `None` when it cannot be read (another user's process).
pub(crate) fn read_exe(pid: u32) -> Option<String> {
    let path = std::fs::read_link(format!("/proc/{pid}/exe")).ok()?;
    Some(path.to_string_lossy().into_owned())
}

/// Pids of every process listed in `/proc` now.
pub(crate) fn pids() -> io::Result<Vec<u32>> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir("/proc")? {
        if let Some(pid) = entry?.file_name().to_str().and_then(|n| n.parse().ok()) {
            out.push(pid);
        }
    }
    Ok(out)
}
#[cfg(test)]
mod tests {
    use super::*;
    use timeshare_app::testing::TestResult;

    fn line(comm: &[u8]) -> Vec<u8> {
        let mut l = b"4242 (".to_vec();
        l.extend_from_slice(comm);
        l.extend_from_slice(
            b") S 1 777 777 0 -1 4194560 100 0 0 3 7 11 5 13 20 0 1 0 98765 1000 10\n",
        );
        l
    }

    fn want(state: char) -> Stat {
        Stat {
            state,
            ppid: 1,
            pgid: 777,
            start_ticks: 98765,
            utime: 7,
            stime: 11,
            cutime: 5,
            cstime: 13,
            rss: 10,
        }
    }

    /// Fields 13, 16 and 17 (child fault and child CPU counters) are non-zero and distinct
    /// in the fixture, so a column off by one reads a wrong value here.
    #[test]
    fn fields_are_counted_from_the_last_paren() {
        assert_eq!(parse_stat(&line(b"sleep")), Some(want('S')));
        assert_eq!(parse_stat(&line(b"a) b")), Some(want('S')));
        assert_eq!(parse_stat(&line(b") ) Z 9 9 (")), Some(want('S')));
    }

    #[test]
    fn comm_cut_mid_utf8_still_parses() {
        // "жжжжжжж" plus the first byte of another "ж": comm is cut at 15 bytes.
        let mut comm = "жжжжжжж".as_bytes().to_vec();
        comm.push(0xd0);
        assert!(std::str::from_utf8(&comm).is_err());
        assert_eq!(parse_stat(&line(&comm)), Some(want('S')));
    }

    #[test]
    fn truncated_or_garbled_lines_do_not_parse() -> TestResult {
        assert_eq!(parse_stat(b"4242 (sleep) S 1 777"), None);
        assert_eq!(parse_stat(b"no paren at all"), None);
        let negative = String::from_utf8(line(b"x"))?.replace("98765", "-1");
        assert_eq!(parse_stat(negative.as_bytes()), None);
        let mut bad = line(b"x");
        let at = bad.len() - 3;
        bad[at] = 0xff;
        assert_eq!(parse_stat(&bad), None);
        Ok(())
    }

    #[test]
    fn zombie_and_dead_states_are_dead() {
        for (state, dead) in [('Z', true), ('X', true), ('S', false), ('R', false)] {
            assert_eq!(want(state).is_dead(), dead, "state {state}");
        }
    }
}

#[cfg(test)]
mod properties {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn bytes_without_a_closing_paren_never_parse(
            line in prop::collection::vec(any::<u8>(), 0..200),
        ) {
            prop_assert!(parse_stat(&line).is_none() || line.contains(&b')'));
        }

        #[test]
        fn a_written_line_parses_back_for_any_comm(
            comm in prop::collection::vec(any::<u8>(), 0..16),
            state in prop::char::range('A', 'Z'),
            (ppid, pgid) in any::<(u32, u32)>(),
            [utime, stime, cutime, cstime] in any::<[u64; 4]>(),
            (start_ticks, rss) in any::<(u64, u64)>(),
        ) {
            let mut line = b"4242 (".to_vec();
            line.extend_from_slice(&comm);
            let tail = format!(
                ") {state} {ppid} {pgid} 0 -1 0 0 0 0 0 0 {utime} {stime} {cutime} {cstime} \
                 20 0 1 0 {start_ticks} 1000 {rss} 0\n"
            );
            line.extend_from_slice(tail.as_bytes());

            let want = Stat { state, ppid, pgid, start_ticks, utime, stime, cutime, cstime, rss };
            prop_assert_eq!(parse_stat(&line), Some(want));
        }
    }
}
