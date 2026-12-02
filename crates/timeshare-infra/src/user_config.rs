//! The user config, `~/.config/timeshare/config.toml`, and the settings that it and the
//! env overrides give.

use std::ops::RangeInclusive;
use std::path::Path;
use std::time::Duration;
use timeshare_app::deps::Settings;
use timeshare_app::ports::session::{EnvSnapshot, env};
use toml::{Table, Value};

const MAX_INSTANCES_ENV: &str = "TIMESHARE_MAX_INSTANCES";
const TELEMETRY_ENV: &str = "TIMESHARE_TELEMETRY";

/// The settings a caller runs with, and what was ignored on the way to them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadedSettings {
    pub settings: Settings,
    pub telemetry_on: bool,
    /// One line per value that was ignored.
    pub warnings: Vec<String>,
}

/// The defaults, with the user config at `config_path` and then the env overrides applied.
/// A value that does not parse keeps what was there and gives one warning.
pub fn load_settings(config_path: &Path, env: &EnvSnapshot) -> LoadedSettings {
    let mut settings = Settings {
        user_config_path: config_path.to_path_buf(),
        ..Settings::default()
    };
    let mut warnings = Vec::new();
    let file = match read_user_config(config_path) {
        Ok((file, skipped)) => {
            let path = config_path.display();
            warnings.extend(
                skipped
                    .into_iter()
                    .map(|w| format!("ignoring part of {path}: {w}")),
            );
            file
        }
        Err(why) => {
            warnings.push(format!("ignoring {}: {why}", config_path.display()));
            UserConfig::default()
        }
    };
    apply_file(&mut settings, &file, &mut warnings);
    apply_env(&mut settings, env, &mut warnings);
    LoadedSettings {
        settings,
        telemetry_on: telemetry_enabled(file.telemetry, env),
        warnings,
    }
}

fn invalid(what: &str, value: &str) -> String {
    format!("ignoring invalid {what} {value:?}")
}

fn apply_file(s: &mut Settings, file: &UserConfig, warnings: &mut Vec<String>) {
    if let Some(range) = &file.port_range {
        match parse_port_range(range) {
            Some(r) => s.port_range = r,
            None => warnings.push(invalid("port_range in config.toml", range)),
        }
    }
    if let Some(n) = file.max_instances {
        match max_instances(n) {
            Ok(max) => s.max_instances = max,
            Err(()) => warnings.push(invalid("max_instances in config.toml", &n.to_string())),
        }
    }
    if let Some(text) = &file.default_linger {
        match humantime::parse_duration(text) {
            Ok(d) => s.default_linger = d,
            Err(_) => warnings.push(invalid("defaults.linger in config.toml", text)),
        }
    }
    if let Some(text) = &file.agent_linger {
        match humantime::parse_duration(text) {
            Ok(d) => s.agent_linger = d,
            Err(_) => warnings.push(invalid("defaults.agent_linger in config.toml", text)),
        }
    }
}

fn apply_env(s: &mut Settings, env: &EnvSnapshot, warnings: &mut Vec<String>) {
    if let Some(range) = env.get(env::PORT_RANGE) {
        match parse_port_range(range) {
            Some(r) => s.port_range = r,
            None => warnings.push(invalid(env::PORT_RANGE, range)),
        }
    }
    if let Some(v) = env.get(MAX_INSTANCES_ENV) {
        match v.trim().parse().map_err(|_| ()).and_then(max_instances) {
            Ok(max) => s.max_instances = max,
            Err(()) => warnings.push(invalid("max_instances in TIMESHARE_MAX_INSTANCES", v)),
        }
    }
    let knobs: [(&str, &mut Duration); 3] = [
        (env::HOLDER_CHECK_MS, &mut s.holder_check),
        (env::STOP_GRACE_MS, &mut s.stop_grace),
        (env::IDLE_PARK_MS, &mut s.liveness.idle_park),
    ];
    for (var, slot) in knobs {
        if let Some(v) = env.get(var) {
            match v.parse() {
                Ok(ms) => *slot = Duration::from_millis(ms),
                Err(_) => warnings.push(invalid(var, v)),
            }
        }
    }
    if let Some(v) = env.get(TELEMETRY_ENV)
        && switch(v).is_none()
    {
        warnings.push(invalid(TELEMETRY_ENV, v));
    }
}

/// `-1` is no limit, `n >= 1` is `n`; anything else is invalid.
fn max_instances(n: i64) -> Result<Option<u32>, ()> {
    match n {
        -1 => Ok(None),
        1.. => u32::try_from(n).map(Some).map_err(|_| ()),
        _ => Err(()),
    }
}

/// Whether telemetry is on: a valid `TIMESHARE_TELEMETRY` wins, then `DO_NOT_TRACK=1`
/// turns it off, then the config file `[telemetry] enabled`, else on.
fn telemetry_enabled(file: Option<bool>, env: &EnvSnapshot) -> bool {
    if let Some(on) = env.get(TELEMETRY_ENV).and_then(switch) {
        return on;
    }
    if env.get("DO_NOT_TRACK").map(str::trim) == Some("1") {
        return false;
    }
    file.unwrap_or(true)
}

/// `0|1|false|true|off|on`, in any case.
fn switch(v: &str) -> Option<bool> {
    match v.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "on" => Some(true),
        "0" | "false" | "off" => Some(false),
        _ => None,
    }
}

/// `"20000-29999"` to `20000..=29999`; the low end must not be above the high end.
fn parse_port_range(s: &str) -> Option<RangeInclusive<u16>> {
    let (lo, hi) = s.split_once('-')?;
    let (lo, hi): (u16, u16) = (lo.trim().parse().ok()?, hi.trim().parse().ok()?);
    (lo <= hi && lo > 0).then_some(lo..=hi)
}

/// The values the user config sets. Each is `None` when absent or of the wrong type.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UserConfig {
    /// Top-level `port_range`, such as `"20000-29999"`.
    pub port_range: Option<String>,
    /// `[telemetry] enabled`.
    pub telemetry: Option<bool>,
    /// `[limits] max_instances`; `-1` is no limit.
    pub max_instances: Option<i64>,
    /// `[defaults] linger`, a duration such as `"10m"`.
    pub default_linger: Option<String>,
    /// `[defaults] agent_linger`, a duration such as `"2m"`.
    pub agent_linger: Option<String>,
}

/// Reads the user config at `path`. A missing file is the default. A file that cannot be
/// read or parsed is `Err`. Unknown keys and values of the wrong type are skipped, each
/// with one warning.
pub fn read_user_config(path: &Path) -> Result<(UserConfig, Vec<String>), String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok((UserConfig::default(), Vec::new()));
        }
        Err(e) => return Err(e.to_string()),
    };
    let table: Table = text.parse().map_err(|e: toml::de::Error| e.to_string())?;
    let mut config = UserConfig::default();
    let mut warnings = Vec::new();
    for (key, value) in &table {
        match key.as_str() {
            "port_range" => {
                config.port_range = string(key, value, "a string such as \"20000-29999\"")
                    .map_err(|w| warnings.push(w))
                    .ok();
            }
            "telemetry" | "limits" | "defaults" => {
                read_section(key, value, &mut config, &mut warnings);
            }
            _ => warnings.push(format!("unknown key {key}")),
        }
    }
    Ok((config, warnings))
}

/// Reads the keys of the table `value` under the top-level key `key`.
fn read_section(key: &str, value: &Value, config: &mut UserConfig, warnings: &mut Vec<String>) {
    let Value::Table(section) = value else {
        warnings.push(format!("{key} must be a table"));
        return;
    };
    for (name, value) in section {
        let full = format!("{key}.{name}");
        match (full.as_str(), value) {
            ("telemetry.enabled", Value::Boolean(b)) => config.telemetry = Some(*b),
            ("telemetry.enabled", _) => warnings.push(wrong(&full, "true or false")),
            ("limits.max_instances", Value::Integer(n)) => {
                config.max_instances = Some(*n);
            }
            ("limits.max_instances", _) => {
                warnings.push(wrong(&full, "an integer (-1 is no limit)"));
            }
            ("defaults.linger", _) => {
                config.default_linger = string(&full, value, "a duration such as \"10m\"")
                    .map_err(|w| warnings.push(w))
                    .ok();
            }
            ("defaults.agent_linger", _) => {
                config.agent_linger = string(&full, value, "a duration such as \"2m\"")
                    .map_err(|w| warnings.push(w))
                    .ok();
            }
            _ => warnings.push(format!("unknown key {full}")),
        }
    }
}

fn string(key: &str, value: &Value, what: &str) -> Result<String, String> {
    let Value::String(s) = value else {
        return Err(wrong(key, what));
    };
    Ok(s.clone())
}

fn wrong(key: &str, what: &str) -> String {
    format!("{key} must be {what}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use timeshare_app::testing::TestResult;

    fn env(vars: &[(&str, &str)]) -> EnvSnapshot {
        vars.iter().copied().collect()
    }

    /// A directory whose `config.toml` holds `text`.
    #[track_caller]
    fn config_dir(text: &str) -> TestResult<tempfile::TempDir> {
        let dir = tempfile::TempDir::new()?;
        std::fs::write(dir.path().join("config.toml"), text)?;
        Ok(dir)
    }

    /// The settings from a config file that holds `text` and from `vars`.
    #[track_caller]
    fn settings(text: &str, vars: &[(&str, &str)]) -> TestResult<(Settings, bool)> {
        let dir = config_dir(text)?;
        let loaded = load_settings(&dir.path().join("config.toml"), &env(vars));
        Ok((loaded.settings, loaded.telemetry_on))
    }

    /// The settings from `vars` when no config file exists.
    fn settings_without_config(vars: &[(&str, &str)]) -> LoadedSettings {
        load_settings(Path::new("/nonexistent/timeshare/config.toml"), &env(vars))
    }

    #[test]
    fn settings_from_config_then_env() -> TestResult {
        let text = "port_range = \"30000-30010\"\n";
        let (from_file, _) = settings(text, &[])?;
        assert_eq!(from_file.port_range, 30000..=30010);

        let (overridden, _) = settings(
            text,
            &[
                ("TIMESHARE_PORT_RANGE", "40000-40001"),
                ("TIMESHARE_HOLDER_CHECK_MS", "50"),
                ("TIMESHARE_STOP_GRACE_MS", "60"),
                ("TIMESHARE_IDLE_PARK_MS", "70"),
            ],
        )?;
        assert_eq!(overridden.port_range, 40000..=40001);
        assert_eq!(overridden.holder_check, Duration::from_millis(50));
        assert_eq!(overridden.stop_grace, Duration::from_millis(60));
        assert_eq!(overridden.liveness.idle_park, Duration::from_millis(70));
        Ok(())
    }

    #[test]
    fn settings_from_every_config_section() -> TestResult {
        let text =
            "[limits]\nmax_instances = 3\n[defaults]\nlinger = \"90s\"\nagent_linger = \"30s\"\n";
        let dir = config_dir(text)?;
        let path = dir.path().join("config.toml");
        let s = load_settings(&path, &env(&[])).settings;
        assert_eq!(s.max_instances, Some(3));
        assert_eq!(s.default_linger, Duration::from_secs(90));
        assert_eq!(s.agent_linger, Duration::from_secs(30));
        assert_eq!(s.user_config_path, path);
        let (s, _) = settings(text, &[("TIMESHARE_MAX_INSTANCES", "7")])?;
        assert_eq!(s.max_instances, Some(7));
        Ok(())
    }

    #[test]
    fn defaults_without_config() {
        let loaded = settings_without_config(&[]);
        let s = loaded.settings;
        assert_eq!(s.max_instances, None);
        assert_eq!(s.default_linger, Duration::from_secs(600));
        assert_eq!(s.agent_linger, Duration::from_secs(120));
        assert_eq!(
            s.user_config_path,
            PathBuf::from("/nonexistent/timeshare/config.toml")
        );
        assert!(loaded.telemetry_on);
        assert_eq!(loaded.warnings, Vec::<String>::new());
    }

    #[test]
    fn max_instances_minus_one_is_none() -> TestResult {
        let (s, _) = settings(
            "[limits]\nmax_instances = 4\n",
            &[("TIMESHARE_MAX_INSTANCES", "-1")],
        )?;
        assert_eq!(s.max_instances, None);
        let (s, _) = settings("[limits]\nmax_instances = -1\n", &[])?;
        assert_eq!(s.max_instances, None);
        Ok(())
    }

    #[test]
    fn max_instances_zero_is_ignored() -> TestResult {
        for bad in ["0", "-2", "lots"] {
            let s = settings_without_config(&[("TIMESHARE_MAX_INSTANCES", bad)]).settings;
            assert_eq!(s.max_instances, None, "{bad}");
        }
        let (s, _) = settings("[limits]\nmax_instances = 0\n", &[])?;
        assert_eq!(s.max_instances, None);
        assert_eq!(max_instances(0), Err(()));
        assert_eq!(max_instances(-2), Err(()));
        assert_eq!(max_instances(5), Ok(Some(5)));
        Ok(())
    }

    #[test]
    fn bad_config_file_keeps_defaults() -> TestResult {
        let (s, on) = settings("port_range = ", &[])?;
        assert_eq!(s.port_range, Settings::default().port_range);
        assert!(on);
        let (s, _) = settings("[defaults]\nlinger = \"soon\"\n", &[])?;
        assert_eq!(s.default_linger, Duration::from_secs(600));
        let (s, _) = settings("[defaults]\nagent_linger = \"soon\"\n", &[])?;
        assert_eq!(s.agent_linger, Duration::from_secs(120));
        Ok(())
    }

    #[test]
    fn telemetry_env_wins_over_file() {
        let on = env(&[("TIMESHARE_TELEMETRY", "1"), ("DO_NOT_TRACK", "1")]);
        assert!(telemetry_enabled(Some(false), &on));
        for (value, want) in [("on", true), ("true", true), ("0", false), ("off", false)] {
            let e = env(&[("TIMESHARE_TELEMETRY", value)]);
            assert_eq!(telemetry_enabled(Some(!want), &e), want, "{value}");
        }
        // An invalid value is ignored.
        let bad = env(&[("TIMESHARE_TELEMETRY", "maybe")]);
        assert!(!telemetry_enabled(Some(false), &bad));
        let bad = env(&[("TIMESHARE_TELEMETRY", "maybe"), ("DO_NOT_TRACK", "1")]);
        assert!(!telemetry_enabled(Some(true), &bad));
    }

    #[test]
    fn do_not_track_turns_off() {
        assert!(!telemetry_enabled(
            Some(true),
            &env(&[("DO_NOT_TRACK", "1")])
        ));
        assert!(telemetry_enabled(None, &env(&[("DO_NOT_TRACK", "0")])));
    }

    #[test]
    fn telemetry_default_on() -> TestResult {
        assert!(telemetry_enabled(None, &env(&[])));
        assert!(!telemetry_enabled(Some(false), &env(&[])));
        let (_, on) = settings("[telemetry]\nenabled = false\n", &[])?;
        assert!(!on);
        Ok(())
    }

    #[test]
    fn bad_values_keep_defaults() {
        let s = settings_without_config(&[
            ("TIMESHARE_PORT_RANGE", "9-1"),
            ("TIMESHARE_STOP_GRACE_MS", "soon"),
        ])
        .settings;
        assert_eq!(s.port_range, Settings::default().port_range);
        assert_eq!(s.stop_grace, Settings::default().stop_grace);
        assert_eq!(parse_port_range("0-5"), None);
        assert_eq!(parse_port_range("20000-29999"), Some(20000..=29999));
    }

    #[test]
    fn each_ignored_value_gives_one_warning_in_order() -> TestResult {
        let dir = config_dir(
            "port_range = \"9-1\"\nextra = 1\n[limits]\nmax_instances = 0\n[defaults]\nlinger = \"soon\"\nagent_linger = \"2\"\n",
        )?;
        let path = dir.path().join("config.toml");
        let loaded = load_settings(
            &path,
            &env(&[
                ("TIMESHARE_PORT_RANGE", "x"),
                ("TIMESHARE_MAX_INSTANCES", "0"),
                ("TIMESHARE_IDLE_PARK_MS", "soon"),
                ("TIMESHARE_TELEMETRY", "maybe"),
            ]),
        );
        assert_eq!(
            loaded.warnings,
            [
                format!("ignoring part of {}: unknown key extra", path.display()),
                "ignoring invalid port_range in config.toml \"9-1\"".to_owned(),
                "ignoring invalid max_instances in config.toml \"0\"".to_owned(),
                "ignoring invalid defaults.linger in config.toml \"soon\"".to_owned(),
                "ignoring invalid defaults.agent_linger in config.toml \"2\"".to_owned(),
                "ignoring invalid TIMESHARE_PORT_RANGE \"x\"".to_owned(),
                "ignoring invalid max_instances in TIMESHARE_MAX_INSTANCES \"0\"".to_owned(),
                "ignoring invalid TIMESHARE_IDLE_PARK_MS \"soon\"".to_owned(),
                "ignoring invalid TIMESHARE_TELEMETRY \"maybe\"".to_owned(),
            ]
        );
        Ok(())
    }

    #[test]
    fn a_config_that_does_not_parse_gives_one_warning() -> TestResult {
        let dir = config_dir("port_range = ")?;
        let path = dir.path().join("config.toml");
        let warnings = load_settings(&path, &env(&[])).warnings;
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        let prefix = format!("ignoring {}: ", path.display());
        assert!(warnings[0].starts_with(&prefix), "{warnings:?}");
        Ok(())
    }
}

#[cfg(test)]
mod properties {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn a_parsed_port_range_is_never_empty_and_never_has_port_0(text in ".*") {
            if let Some(range) = parse_port_range(&text) {
                prop_assert!(*range.start() > 0 && range.start() <= range.end(), "{:?}", range);
            }
        }

        #[test]
        fn a_written_port_range_parses_back(
            (lo, hi) in (1..=u16::MAX).prop_flat_map(|lo| (Just(lo), lo..=u16::MAX)),
            pad in " {0,2}",
        ) {
            let text = format!("{pad}{lo}{pad}-{pad}{hi}{pad}");
            prop_assert_eq!(parse_port_range(&text), Some(lo..=hi));
            if lo < hi {
                prop_assert_eq!(parse_port_range(&format!("{hi}-{lo}")), None);
            }
        }
    }
}
