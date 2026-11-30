use std::path::PathBuf;
use timeshare_app::ports::install::{CurrentExe, InstallError, UserPaths};
use timeshare_app::ports::session::EnvSnapshot;

/// Reads the running binary's path from `/proc/self/exe`.
#[derive(Clone, Copy, Debug, Default)]
pub struct ProcSelfExe;

impl CurrentExe for ProcSelfExe {
    fn path(&self) -> Result<PathBuf, InstallError> {
        std::fs::canonicalize("/proc/self/exe")
            .map_err(|e| InstallError::Io(format!("cannot resolve /proc/self/exe: {e}")))
    }
}

/// The user directories from `HOME`, `CARGO_HOME`, `XDG_CONFIG_HOME` and `XDG_STATE_HOME`:
/// each variable, else its default below `HOME` (`/` when `HOME` is not set). No I/O.
pub fn user_paths(env: &EnvSnapshot) -> UserPaths {
    let home = PathBuf::from(env.get("HOME").unwrap_or("/"));
    let pick = |var: &str, rel: &str| env.get(var).map_or_else(|| home.join(rel), PathBuf::from);
    UserPaths {
        cargo_home: pick("CARGO_HOME", ".cargo"),
        config_dir: pick("XDG_CONFIG_HOME", ".config"),
        state_home: pick("XDG_STATE_HOME", ".local/state"),
        home: home.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use timeshare_app::testing::TestResult;

    fn paths(pairs: &[(&str, &str)]) -> UserPaths {
        user_paths(&pairs.iter().copied().collect())
    }

    #[test]
    fn proc_self_exe_is_the_test_binary() -> TestResult {
        let expected = std::fs::canonicalize(std::env::current_exe()?)?;
        assert_eq!(ProcSelfExe.path()?, expected);
        Ok(())
    }

    #[test]
    fn xdg_defaults_and_overrides() {
        let p = paths(&[("HOME", "/h")]);
        assert_eq!(p.home, PathBuf::from("/h"));
        assert_eq!(p.cargo_home, PathBuf::from("/h/.cargo"));
        assert_eq!(p.config_dir, PathBuf::from("/h/.config"));
        assert_eq!(p.state_home, PathBuf::from("/h/.local/state"));

        let p = paths(&[
            ("HOME", "/h"),
            ("CARGO_HOME", "/c"),
            ("XDG_CONFIG_HOME", "/x"),
            ("XDG_STATE_HOME", "/s"),
        ]);
        assert_eq!(p.home, PathBuf::from("/h"));
        assert_eq!(p.cargo_home, PathBuf::from("/c"));
        assert_eq!(p.config_dir, PathBuf::from("/x"));
        assert_eq!(p.state_home, PathBuf::from("/s"));
    }

    #[test]
    fn without_home_the_defaults_are_below_the_root() {
        let p = paths(&[("XDG_CONFIG_HOME", "")]);
        assert_eq!(p.home, PathBuf::from("/"));
        assert_eq!(p.config_dir, PathBuf::from("/.config"));
        assert_eq!(p.state_home, PathBuf::from("/.local/state"));
    }
}
