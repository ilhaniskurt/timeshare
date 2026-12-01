//! The world of the `setup` and `update` tests: fake `cargo` and `claude` scripts, and the
//! test binary registered as a local-path cargo install.
//!
//! SAFETY: the real binary runs `cargo` and `claude` from PATH. Every command of this
//! world has a clean environment, the fakes first on PATH, and temp HOME, `CARGO_HOME`,
//! config and state dirs, so the real `cargo install --force` and the real Claude Code
//! config are never reached.

use super::pty::{Pty, SCRIPT};
use super::{BIN, TestResult, git_repo, host_path, launch, timeshare, write_script};
use assert_cmd::Command;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use tempfile::TempDir;

const PLUGINS: &str = r#"[
  {"id": "timeshare@timeshare", "version": "0.1.0", "scope": "user", "enabled": true}
]"#;

/// A fake `cargo`. `@D@` is the dir of the fake. A `cargo install --root R` (the schema
/// probe) writes an `R/bin/timeshare` that answers `doctor --json` with the schema in
/// `$D/schema`.
pub(crate) const FAKE_CARGO: &str = r#"#!/bin/sh
D='@D@'
echo "cargo $*" >> "$D/log"
if [ "$1" = install ]; then
  prev=""
  root=""
  for a in "$@"; do
    if [ "$prev" = "--root" ]; then root="$a"; fi
    prev="$a"
  done
  if [ -n "$root" ]; then
    mkdir -p "$root/bin"
    S=$(cat "$D/schema")
    cat > "$root/bin/timeshare" <<EOF
#!/bin/sh
echo '{"ok":true,"data":{"state_schema":$S}}'
EOF
    chmod +x "$root/bin/timeshare"
  elif [ -f "$D/cargo_fail" ]; then
    echo 'error: could not compile timeshare-cli' >&2
    exit 101
  fi
fi
"#;

/// A fake `cargo` that works like [`FAKE_CARGO`] and draws a progress bar as real cargo does
/// through a pipe: lines with `\r` and no newline, with a pause between them. The bar goes
/// to 6/6 in about two seconds; `$D/lines` holds the extra first lines of the source.
pub(crate) const PROGRESS_CARGO: &str = r#"#!/bin/sh
D='@D@'
echo "cargo $*" >> "$D/log"
if [ "$1" = install ]; then
  prev=""
  root=""
  for a in "$@"; do
    if [ "$prev" = "--root" ]; then root="$a"; fi
    prev="$a"
  done
  if [ -f "$D/lines" ]; then cat "$D/lines" >&2; fi
  for i in 1 2 3 4 5 6; do
    printf '    Building [=====>      ] %s/6: crate%s, other   \r' "$i" "$i" >&2
    sleep 0.35
  done
  printf '\n' >&2
  if [ -n "$root" ] && [ -f "$D/probe_fail" ]; then
    echo 'error: could not compile the probe' >&2
    exit 101
  fi
  if [ -n "$root" ]; then
    mkdir -p "$root/bin"
    S=$(cat "$D/schema")
    cat > "$root/bin/timeshare" <<EOF
#!/bin/sh
echo '{"ok":true,"data":{"state_schema":$S}}'
EOF
    chmod +x "$root/bin/timeshare"
  elif [ -f "$D/cargo_fail" ]; then
    echo 'error: could not compile timeshare-cli' >&2
    exit 101
  fi
fi
"#;

/// A fake `claude` that logs each argv line and prints canned JSON for the two list calls.
pub(crate) const FAKE_CLAUDE: &str = r#"#!/bin/sh
D='@D@'
echo "$*" >> "$D/log"
case "$*" in
  "plugin marketplace list --json") cat "$D/marketplaces.json" ;;
  "plugin list --json") cat "$D/plugins.json" ;;
  "plugin marketplace update"*)
    if [ -f "$D/claude_fail" ]; then echo 'no network' >&2; exit 1; fi ;;
esac
"#;

/// A fake `claude` like [`FAKE_CLAUDE`] that takes half a second for each command that
/// changes something.
pub(crate) const SLOW_CLAUDE: &str = r#"#!/bin/sh
D='@D@'
echo "$*" >> "$D/log"
case "$*" in
  "plugin marketplace list --json") cat "$D/marketplaces.json" ;;
  "plugin list --json") cat "$D/plugins.json" ;;
  *)
    sleep 0.5
    if [ -f "$D/claude_fail" ]; then echo 'no network' >&2; exit 1; fi ;;
esac
"#;

/// The tests of one binary go one at a time. A thread that forks while another thread has
/// a script open for writing hands the child a writable copy of it, and running the script
/// then fails with `Text file busy` until the child has exec'd.
static SERIAL: Mutex<()> = Mutex::new(());

pub(crate) struct InstallWorld {
    _serial: MutexGuard<'static, ()>,
    pub fake: TempDir,
    pub home: TempDir,
    pub cargo_home: TempDir,
    pub state: TempDir,
    pub repo: TempDir,
    checkout: PathBuf,
}

impl InstallWorld {
    /// The `(name, script)` fakes in one dir, a local-path install of this binary in a
    /// temp `CARGO_HOME`, and the git checkout that the install names.
    #[track_caller]
    pub(crate) fn new(fakes: &[(&str, &str)]) -> TestResult<Self> {
        let serial = SERIAL.lock().unwrap_or_else(PoisonError::into_inner);
        let repo = git_repo(|_| Ok(()))?;
        let world = Self {
            _serial: serial,
            fake: TempDir::new()?,
            home: TempDir::new()?,
            cargo_home: TempDir::new()?,
            state: TempDir::new()?,
            checkout: fs::canonicalize(repo.path())?,
            repo,
        };
        let d = world.fake.path();
        fs::write(d.join("marketplaces.json"), "[]")?;
        fs::write(d.join("plugins.json"), "[]")?;
        fs::write(d.join("schema"), "1")?;
        for (name, script) in fakes {
            let text = script.replace("@D@", &d.display().to_string());
            write_script(&d.join(name), &text)?;
        }

        let cargo = world.cargo_home.path();
        fs::create_dir_all(cargo.join("bin"))?;
        symlink(BIN, cargo.join("bin").join("timeshare"))?;
        let key = format!(
            "timeshare-cli 0.1.0 (path+file://{}/crates/timeshare-cli)",
            world.checkout.display()
        );
        fs::write(
            cargo.join(".crates2.json"),
            serde_json::json!({"installs": {key: {"bins": ["timeshare"]}}}).to_string(),
        )?;
        Ok(world)
    }

    /// The checkout that the cargo install names.
    pub(crate) fn checkout(&self) -> PathBuf {
        self.checkout.clone()
    }

    /// The install that `cargo` recorded is from `source` (`git+https://…#rev`, `registry+…`).
    #[track_caller]
    pub(crate) fn installed_by_cargo_from(&self, source: &str) -> TestResult {
        let key = format!("timeshare-cli 0.1.0 ({source})");
        Ok(fs::write(
            self.cargo_home.path().join(".crates2.json"),
            serde_json::json!({"installs": {key: {"bins": ["timeshare"]}}}).to_string(),
        )?)
    }

    /// Extra lines that [`PROGRESS_CARGO`] prints before its bar.
    #[track_caller]
    pub(crate) fn cargo_prints(&self, text: &str) -> TestResult {
        Ok(fs::write(self.fake.path().join("lines"), text)?)
    }

    /// `timeshare <args>` on a pty of `size` columns and rows, with the fakes first on PATH.
    #[track_caller]
    pub(crate) fn pty(&self, args: &[&str], size: (u16, u16)) -> TestResult<Pty> {
        let path = self.fakes_first();
        Pty::start_command(self.home.path(), size, |dir| {
            let home = self.home.path();
            let mut cmd = launch("python3", home, self.state.path(), home, &path);
            cmd.args(["-I", "-c", SCRIPT])
                .arg(dir)
                .arg("pty")
                .arg(BIN)
                .args(args)
                .env("CARGO_HOME", self.cargo_home.path())
                .env("TERM", "xterm-256color");
            cmd
        })
    }

    /// What `claude plugin marketplace list --json` prints from now on.
    #[track_caller]
    pub(crate) fn marketplaces(&self, json: &str) -> TestResult {
        Ok(fs::write(self.fake.path().join("marketplaces.json"), json)?)
    }

    /// What `claude plugin list --json` prints from now on.
    #[track_caller]
    pub(crate) fn plugins(&self, json: &str) -> TestResult {
        Ok(fs::write(self.fake.path().join("plugins.json"), json)?)
    }

    /// The plugin is installed from `dir`.
    #[track_caller]
    pub(crate) fn installed_from(&self, dir: &Path) -> TestResult {
        self.marketplaces(&format!(
            r#"[{{"name": "timeshare", "source": "directory", "path": "{0}", "installLocation": "{0}"}}]"#,
            dir.display()
        ))?;
        self.plugins(PLUGINS)
    }

    /// Makes a marker file that the fakes look for.
    #[track_caller]
    pub(crate) fn flag(&self, name: &str) -> TestResult {
        Ok(fs::write(self.fake.path().join(name), "")?)
    }

    /// The state schema that the new binary reports.
    #[track_caller]
    pub(crate) fn new_schema(&self, n: u32) -> TestResult {
        Ok(fs::write(self.fake.path().join("schema"), n.to_string())?)
    }

    /// The fakes first, then the `PATH` of the test run.
    pub(crate) fn fakes_first(&self) -> OsString {
        let mut path = self.fake.path().as_os_str().to_owned();
        path.push(":");
        path.push(host_path());
        path
    }

    /// `timeshare <args>` in the temp HOME with `path` as its PATH, and `CARGO_HOME`, the
    /// config and state dirs in temp dirs.
    pub(crate) fn command(&self, path: &OsStr, args: &[&str]) -> Command {
        let home = self.home.path();
        let mut cmd = timeshare(home, self.state.path(), home, path);
        cmd.env("CARGO_HOME", self.cargo_home.path()).args(args);
        Command::from_std(cmd)
    }

    /// Every argv the fakes logged.
    pub(crate) fn log(&self) -> Vec<String> {
        let text = fs::read_to_string(self.fake.path().join("log")).unwrap_or_default();
        text.lines().map(str::to_owned).collect()
    }

    /// The argv lines that change something: not the read-only list calls and not the
    /// schema probe, which builds into a temp `--root`.
    pub(crate) fn mutations(&self) -> Vec<String> {
        self.log()
            .into_iter()
            .filter(|l| !l.ends_with("list --json") && !l.contains(" --root "))
            .collect()
    }
}
