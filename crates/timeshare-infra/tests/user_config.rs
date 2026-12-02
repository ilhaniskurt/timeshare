//! The user config reader: `~/.config/timeshare/config.toml`.

use timeshare_app::testing::TestResult;
use timeshare_infra::{UserConfig, read_user_config};

#[track_caller]
fn read(text: &str) -> TestResult<Result<(UserConfig, Vec<String>), String>> {
    let dir = tempfile::TempDir::new()?;
    let path = dir.path().join("config.toml");
    std::fs::write(&path, text)?;
    Ok(read_user_config(&path))
}

#[test]
fn reads_all_sections() -> TestResult {
    let (config, warnings) = read(
        "port_range = \"30000-30010\"\n\n[telemetry]\nenabled = false\n\n[limits]\nmax_instances = 4\n\n[defaults]\nlinger = \"90s\"\nagent_linger = \"30s\"\n",
    )??;
    assert_eq!(
        config,
        UserConfig {
            port_range: Some("30000-30010".into()),
            telemetry: Some(false),
            max_instances: Some(4),
            default_linger: Some("90s".into()),
            agent_linger: Some("30s".into()),
        }
    );
    assert!(warnings.is_empty(), "{warnings:?}");
    Ok(())
}

#[test]
fn missing_file_is_default() -> TestResult {
    let dir = tempfile::TempDir::new()?;
    let (config, warnings) = read_user_config(&dir.path().join("config.toml"))?;
    assert_eq!(config, UserConfig::default());
    assert_eq!(warnings, Vec::<String>::new());
    Ok(())
}

#[test]
fn unknown_key_warns() -> TestResult {
    let (config, warnings) = read("[telemetry]\nenabeld = true\n")??;
    assert_eq!(config, UserConfig::default());
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains("telemetry.enabeld"), "{warnings:?}");
    Ok(())
}

#[test]
fn wrong_type_warns_and_keeps_the_rest() -> TestResult {
    let (config, warnings) = read(
        "port_range = 20000\n[telemetry]\nenabled = \"yes\"\n[limits]\nmax_instances = -1\n",
    )??;
    assert_eq!(
        config,
        UserConfig {
            max_instances: Some(-1),
            ..UserConfig::default()
        }
    );
    assert_eq!(warnings.len(), 2, "{warnings:?}");
    assert!(warnings[0].contains("port_range"), "{warnings:?}");
    assert!(warnings[1].contains("telemetry.enabled"), "{warnings:?}");
    Ok(())
}

#[test]
fn unreadable_or_unparsable_file_is_an_error() -> TestResult {
    assert!(read("port_range = ")?.is_err());
    let dir = tempfile::TempDir::new()?;
    // A directory where the file should be cannot be read.
    assert!(read_user_config(dir.path()).is_err());
    Ok(())
}

#[test]
fn agent_linger_of_the_wrong_type_warns() -> TestResult {
    let (config, warnings) = read("[defaults]\nagent_linger = 120\n")??;
    assert_eq!(config, UserConfig::default());
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(
        warnings[0].contains("defaults.agent_linger must be a duration"),
        "{warnings:?}"
    );
    Ok(())
}
