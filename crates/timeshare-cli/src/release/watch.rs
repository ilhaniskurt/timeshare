//! Watches the downloads of the `dist` installer, which axoupdater runs as a child of this
//! process and tells us nothing about.
//!
//! The installer script runs `curl URL -o FILE` or `wget URL -O FILE`. This module finds such a
//! child under our own pid in `/proc`, reports the size of FILE, and asks the host once for the
//! total size with a HEAD request. It only reads: it signals nothing, and every failure just
//! leaves the report without an amount.

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use timeshare_app::ports::install::{Amount, InstallObserver, InstallPhase, InstallProgress};

const TICK: Duration = Duration::from_millis(150);
const HEAD_TIMEOUT: Duration = Duration::from_secs(4);
/// A deep tree under us is not an installer: stop looking.
const MAX_PIDS: usize = 512;
/// Ticks with the installer alive and no download seen before the watch says `Installing`: a
/// download that is over between two ticks is never seen, and the installer works on.
const IDLE_TICKS: u32 = 4;

/// Ends a watch: [`Stop::stop`] wakes the sleeping watcher at once.
#[derive(Default)]
pub struct Stop {
    stopped: Mutex<bool>,
    wake: Condvar,
}

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Stop {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn stop(&self) {
        *locked(&self.stopped) = true;
        self.wake.notify_all();
    }

    /// Sleeps up to `d`; true when the watch was stopped.
    fn sleep(&self, d: Duration) -> bool {
        let guard = locked(&self.stopped);
        let (guard, _) = self
            .wake
            .wait_timeout_while(guard, d, |stopped| !*stopped)
            .unwrap_or_else(PoisonError::into_inner);
        *guard
    }
}

/// Stops its [`Stop`] when dropped, also when the work between panics.
pub struct StopOnDrop<'a>(pub &'a Stop);

impl Drop for StopOnDrop<'_> {
    fn drop(&mut self) {
        self.0.stop();
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Downloader {
    Curl,
    Wget,
}

fn downloader_of(arg: &[u8]) -> Option<Downloader> {
    match arg.rsplit(|b| *b == b'/').next()? {
        b"curl" => Some(Downloader::Curl),
        b"wget" => Some(Downloader::Wget),
        _ => None,
    }
}

/// Options whose next argument is a value that is not the URL (or the output file). A header
/// value can hold a token: it is skipped here and never leaves this function.
fn takes_value(tool: Downloader, arg: &[u8]) -> bool {
    let common: &[&[u8]] = &[b"-H", b"--header", b"-e", b"--referer", b"-u", b"--user"];
    let curl: &[&[u8]] = &[
        b"-x",
        b"--proxy",
        b"--preproxy",
        b"--proxy-header",
        b"--proxy-user",
        b"--doh-url",
        b"-d",
        b"--data",
        b"-A",
        b"--user-agent",
        b"-X",
        b"-U",
    ];
    let wget: &[&[u8]] = &[b"-U", b"--user-agent", b"--password"];
    common.contains(&arg)
        || match tool {
            Downloader::Curl => curl.contains(&arg),
            Downloader::Wget => wget.contains(&arg),
        }
}

/// True for the option that names the output file: `-o`, `--output`, or a cluster of short
/// flags that ends in it, like `-sSo`.
fn names_output(tool: Downloader, arg: &[u8]) -> bool {
    let (long, short): (&[u8], u8) = match tool {
        Downloader::Curl => (b"--output", b'o'),
        Downloader::Wget => (b"--output-document", b'O'),
    };
    if arg == long {
        return true;
    }
    match arg {
        [b'-', cluster @ ..] if !cluster.starts_with(b"-") => {
            cluster.last() == Some(&short) && cluster.iter().all(u8::is_ascii_alphanumeric)
        }
        _ => false,
    }
}

/// The URL and the output file of a `curl` or `wget` command line, or `None` for any other.
/// The program is `argv[0]`, or `argv[1]` behind an interpreter.
pub fn download_of(argv: &[Vec<u8>]) -> Option<(String, PathBuf)> {
    let (at, tool) = argv
        .iter()
        .take(2)
        .enumerate()
        .find_map(|(i, a)| Some((i, downloader_of(a)?)))?;
    let mut url = None;
    let mut file = None;
    let mut rest = argv.iter().skip(at + 1).map(Vec::as_slice);
    while let Some(arg) = rest.next() {
        let inline = match tool {
            Downloader::Curl => arg.strip_prefix(b"--output="),
            Downloader::Wget => arg.strip_prefix(b"--output-document="),
        };
        if let Some(value) = inline {
            file = Some(value);
        } else if names_output(tool, arg) {
            file = rest.next();
        } else if takes_value(tool, arg) {
            rest.next();
        } else if url.is_none() && (arg.starts_with(b"http://") || arg.starts_with(b"https://")) {
            url = String::from_utf8(arg.to_vec()).ok();
        }
    }
    let file = PathBuf::from(OsString::from_vec(file?.to_vec()));
    Some((url?, file))
}

/// The last path segment of `url`, without query or fragment.
fn name_of(url: &str) -> String {
    let path = url.split(['?', '#']).next().unwrap_or_default();
    path.rsplit('/').next().unwrap_or_default().to_owned()
}

/// The ASCII pids in the text of a `children` file.
fn pids_of(text: &[u8]) -> Vec<u32> {
    text.split(u8::is_ascii_whitespace)
        .filter_map(|n| std::str::from_utf8(n).ok()?.parse().ok())
        .collect()
}

/// The children of `pid`, from `/proc/<pid>/task/*/children`.
fn children_of(pid: u32) -> Vec<u32> {
    let Ok(tasks) = std::fs::read_dir(format!("/proc/{pid}/task")) else {
        return Vec::new();
    };
    tasks
        .flatten()
        .filter_map(|task| std::fs::read(task.path().join("children")).ok())
        .flat_map(|text| pids_of(&text))
        .collect()
}

/// Every descendant of this process.
fn descendants() -> Vec<u32> {
    let mut found = Vec::new();
    let mut seen = HashSet::new();
    let mut queue = VecDeque::from([std::process::id()]);
    while let Some(pid) = queue.pop_front() {
        for child in children_of(pid) {
            if seen.insert(child) && found.len() < MAX_PIDS {
                found.push(child);
                queue.push_back(child);
            }
        }
    }
    found
}

fn argv_of(pid: u32) -> Option<Vec<Vec<u8>>> {
    let raw = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    let mut argv: Vec<Vec<u8>> = raw.split(|b| *b == 0).map(<[u8]>::to_vec).collect();
    if argv.last().is_some_and(Vec::is_empty) {
        argv.pop();
    }
    Some(argv)
}

/// A download in flight among `pids`: the URL and the file it writes.
fn running_download(pids: &[u32], allowed: &impl Fn(&str) -> bool) -> Option<(String, PathBuf)> {
    pids.iter().find_map(|&pid| {
        let (url, file) = download_of(&argv_of(pid)?)?;
        if !allowed(&url) {
            return None;
        }
        let file = if file.is_absolute() {
            file
        } else {
            std::fs::read_link(format!("/proc/{pid}/cwd"))
                .ok()?
                .join(file)
        };
        Some((url, file))
    })
}

/// https always; http only below the base URL of the release host in a test. A URL with
/// credentials in it is never asked for.
fn allowed(url: &str, http_base: &str) -> bool {
    let Some((_, rest)) = url.split_once("://") else {
        return false;
    };
    if rest
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default()
        .contains('@')
    {
        return false;
    }
    let base = http_base.trim_end_matches('/');
    url.starts_with("https://")
        || (base.starts_with("http://")
            && url.strip_prefix(base).is_some_and(|r| r.starts_with('/')))
}

/// The `Content-Length` of a HEAD of `url`, with no credentials, following redirects. An https
/// URL stays on https through every redirect.
fn head_length(url: &str) -> Option<u64> {
    let agent = ureq::Agent::config_builder()
        .timeout_global(Some(HEAD_TIMEOUT))
        .https_only(url.starts_with("https://"))
        .build()
        .new_agent();
    let response = agent.head(url).call().ok()?;
    response
        .headers()
        .get("content-length")?
        .to_str()
        .ok()?
        .parse()
        .ok()
}

/// The totals of the URLs asked so far. A HEAD runs on its own thread, so a slow host never
/// holds up the watcher or the end of the update.
#[derive(Default)]
struct Totals(Arc<Mutex<HashMap<String, Option<u64>>>>);

impl Totals {
    fn of(&self, url: &str) -> Option<u64> {
        let mut known = locked(&self.0);
        if let Some(total) = known.get(url) {
            return *total;
        }
        known.insert(url.to_owned(), None);
        let (map, url) = (Arc::clone(&self.0), url.to_owned());
        // No thread, no total: the report then has no amount to show against.
        std::thread::Builder::new()
            .spawn(move || {
                let total = head_length(&url);
                locked(&map).insert(url, total);
            })
            .ok();
        None
    }
}

/// The `Downloading` report of a download that has `file` so far. A total that is zero or
/// below the bytes already there cannot be right (a compressed transfer, a wrong header).
fn downloading(url: &str, file: &Path, totals: &Totals) -> InstallProgress {
    let bytes = std::fs::metadata(file).map_or(0, |m| m.len());
    let total = totals.of(url).filter(|t| *t > 0 && *t >= bytes);
    InstallProgress::new(InstallPhase::Downloading)
        .amount(Amount::bytes(bytes, total))
        .detail(name_of(url))
}

/// Reports `Downloading` with the bytes of the file while a download child runs, and
/// `Installing` once one has ended or the installer has run a while with none seen, until
/// `stop`. Reports only changes.
pub fn watch_downloads(observer: &dyn InstallObserver, stop: &Stop, http_base: &str) {
    let totals = Totals::default();
    let ok = |url: &str| allowed(url, http_base);
    let mut downloaded = false;
    let mut idle = 0_u32;
    let mut last = None;
    loop {
        let pids = descendants();
        let report = if let Some((url, file)) = running_download(&pids, &ok) {
            downloaded = true;
            idle = 0;
            Some(downloading(&url, &file, &totals))
        } else {
            idle = if pids.is_empty() { 0 } else { idle + 1 };
            (downloaded || idle >= IDLE_TICKS)
                .then(|| InstallProgress::new(InstallPhase::Installing))
        };
        if report.is_some() && report != last {
            if let Some(p) = &report {
                observer.progress(p.clone());
            }
            last = report;
        }
        if stop.sleep(TICK) {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use timeshare_app::testing::TestResult;

    fn argv(parts: &[&str]) -> Vec<Vec<u8>> {
        parts.iter().map(|p| p.as_bytes().to_vec()).collect()
    }

    fn found(parts: &[&str]) -> Option<(String, String)> {
        let (url, file) = download_of(&argv(parts))?;
        Some((url, file.display().to_string()))
    }

    fn pair(url: &str, file: &str) -> (String, String) {
        (url.to_owned(), file.to_owned())
    }

    #[test]
    fn curl_with_output_after_the_url() {
        let a = ["curl", "-sSfL", "https://h/x.tar.xz", "-o", "/tmp/x.tar.xz"];
        assert_eq!(found(&a), Some(pair("https://h/x.tar.xz", "/tmp/x.tar.xz")));
    }

    #[test]
    fn curl_with_a_header_before_the_url_never_returns_the_header() {
        let a = [
            "/usr/bin/curl",
            "-sSfL",
            "--header",
            "Authorization: Bearer secret-token",
            "https://h/x",
            "-o",
            "out",
        ];
        assert_eq!(found(&a), Some(pair("https://h/x", "out")));
        let b = [
            "curl",
            "-H",
            "Authorization: https://not-a-url",
            "https://h/y",
            "--output=o",
        ];
        assert_eq!(found(&b), Some(pair("https://h/y", "o")));
    }

    #[test]
    fn curl_with_a_cluster_ending_in_o() {
        assert_eq!(
            found(&["curl", "-sSo", "f", "http://h/z"]),
            Some(pair("http://h/z", "f"))
        );
    }

    #[test]
    fn wget_with_output_document() {
        assert_eq!(
            found(&["wget", "https://h/x", "-O", "/tmp/f"]),
            Some(pair("https://h/x", "/tmp/f"))
        );
        assert_eq!(
            found(&["wget", "-qO", "f", "https://h/x"]),
            Some(pair("https://h/x", "f"))
        );
        assert_eq!(
            found(&["wget", "--output-document=f", "https://h/x"]),
            Some(pair("https://h/x", "f"))
        );
    }

    #[test]
    fn a_script_run_by_an_interpreter_counts() {
        let a = ["/bin/sh", "/tmp/d/curl", "https://h/x", "-o", "f"];
        assert_eq!(found(&a), Some(pair("https://h/x", "f")));
    }

    #[test]
    fn other_programs_and_incomplete_lines_do_not_count() {
        assert_eq!(found(&["sh", "installer.sh"]), None);
        assert_eq!(found(&["tar", "xf", "https://h/x", "-o", "f"]), None);
        assert_eq!(found(&["curl", "https://h/x"]), None);
        assert_eq!(found(&["curl", "-o", "f"]), None);
        assert_eq!(found(&[]), None);
    }

    #[test]
    fn a_file_name_that_is_not_utf8_is_kept_as_bytes() -> TestResult {
        let mut a = argv(&["curl", "https://h/x", "-o"]);
        a.push(vec![b'f', 0xff]);
        let (_, file) = download_of(&a).ok_or("no download found")?;
        assert_eq!(file.into_os_string().into_vec(), vec![b'f', 0xff]);
        Ok(())
    }

    #[test]
    fn urls_are_checked_before_a_head() {
        assert!(allowed("https://github.com/x", "https://github.com"));
        assert!(!allowed("http://github.com/x", "https://github.com"));
        assert!(allowed("http://127.0.0.1:8/x", "http://127.0.0.1:8"));
        assert!(!allowed("http://127.0.0.1:80/x", "http://127.0.0.1:8"));
        assert!(!allowed("http://other/x", "http://127.0.0.1:8"));
    }

    #[test]
    fn a_url_with_credentials_is_never_asked_for() {
        assert!(!allowed("https://user:pw@h/x", "https://h"));
        assert!(!allowed("https://tok@h/x", "https://h"));
        assert!(allowed("https://h/x@y?a=b@c", "https://h"));
        assert!(!allowed("http://u@127.0.0.1:8/x", "http://127.0.0.1:8"));
    }

    #[test]
    fn options_that_take_a_value_never_leak_it_as_the_url() {
        let a = [
            "curl",
            "--preproxy",
            "https://p/x",
            "--doh-url",
            "https://d/x",
            "https://h/f",
            "-o",
            "o",
        ];
        assert_eq!(found(&a), Some(pair("https://h/f", "o")));
    }

    #[test]
    fn the_stop_guard_ends_the_watch_when_the_work_ends_early_or_panics() {
        let waits = |stop: &Stop| while !stop.sleep(Duration::from_secs(30)) {};
        let start = std::time::Instant::now();
        let stop = Stop::new();
        std::thread::scope(|scope| {
            scope.spawn(|| waits(&stop));
            let _guard = StopOnDrop(&stop);
        });
        let again = Stop::new();
        let unwound = std::panic::catch_unwind(|| {
            std::thread::scope(|scope| {
                scope.spawn(|| waits(&again));
                let _guard = StopOnDrop(&again);
                std::panic::resume_unwind(Box::new("the work failed"));
            });
        });
        assert!(unwound.is_err());
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "{:?}",
            start.elapsed()
        );
    }

    #[test]
    fn the_name_is_the_last_segment_without_a_query() {
        assert_eq!(name_of("https://h/a/b/x.tar.xz?token=1#f"), "x.tar.xz");
    }

    #[test]
    fn children_files_are_parsed_as_bytes() {
        assert_eq!(pids_of(b"12 345 6\n"), vec![12, 345, 6]);
        assert_eq!(pids_of(b"\xff 7 x"), vec![7]);
        assert_eq!(pids_of(b""), Vec::<u32>::new());
    }

    proptest! {
        #[test]
        fn no_command_line_panics_and_a_header_value_never_comes_back(
            args in prop::collection::vec(prop::collection::vec(any::<u8>(), 0..12), 0..8),
            secret in "[a-zA-Z0-9]{8,16}",
        ) {
            let mut line = vec![b"curl".to_vec(), b"--header".to_vec(), format!("https://{secret}").into_bytes()];
            line.extend(args);
            if let Some((url, file)) = download_of(&line) {
                prop_assert!(!url.contains(&secret));
                prop_assert!(!file.to_string_lossy().contains(&secret));
            }
        }
    }
}
