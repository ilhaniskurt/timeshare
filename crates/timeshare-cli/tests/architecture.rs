//! Layering rules: which workspace crates may depend on which.

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;
use timeshare_app::testing::TestResult;

const WORKSPACE_PREFIX: &str = "timeshare-";
const NON_EDGE_CRATES: [&str; 5] = [
    "timeshare-domain",
    "timeshare-app",
    "timeshare-runtimes",
    "timeshare-infra",
    "timeshare-platform-linux",
];
const DEP_SECTIONS: [&str; 3] = ["dependencies", "dev-dependencies", "build-dependencies"];

#[track_caller]
fn manifest(krate: &str) -> TestResult<toml::Table> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join(krate)
        .join("Cargo.toml");
    let text = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let table: Result<toml::Table, toml::de::Error> = text.parse();
    Ok(table.map_err(|e| format!("{}: {e}", path.display()))?)
}

fn dep_names(table: &toml::Table, section: &str) -> BTreeSet<String> {
    table
        .get(section)
        .and_then(toml::Value::as_table)
        .map_or_default(|deps| deps.keys().cloned().collect())
}

/// Workspace crates named in `[dependencies]` only; dev-dependencies are exempt.
#[track_caller]
fn workspace_deps_of(krate: &str) -> TestResult<BTreeSet<String>> {
    Ok(dep_names(&manifest(krate)?, "dependencies")
        .into_iter()
        .filter(|name| name.starts_with(WORKSPACE_PREFIX))
        .collect())
}

/// Names in every dependency section, including target-specific ones.
#[track_caller]
fn all_deps_of(krate: &str) -> TestResult<BTreeSet<String>> {
    let table = manifest(krate)?;
    let mut names = BTreeSet::new();
    for section in DEP_SECTIONS {
        names.extend(dep_names(&table, section));
    }
    if let Some(targets) = table.get("target").and_then(toml::Value::as_table) {
        for target in targets.values().filter_map(toml::Value::as_table) {
            for section in DEP_SECTIONS {
                names.extend(dep_names(target, section));
            }
        }
    }
    Ok(names)
}

fn sorted(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(ToString::to_string).collect()
}

#[test]
fn crate_dependencies_follow_clean_architecture() -> TestResult {
    let allowed: &[(&str, &[&str])] = &[
        ("timeshare-domain", &[]),
        ("timeshare-app", &["timeshare-domain"]),
        ("timeshare-runtimes", &["timeshare-domain", "timeshare-app"]),
        ("timeshare-infra", &["timeshare-domain", "timeshare-app"]),
        (
            "timeshare-platform-linux",
            &["timeshare-domain", "timeshare-app"],
        ),
        (
            "timeshare-cli",
            &[
                "timeshare-domain",
                "timeshare-app",
                "timeshare-runtimes",
                "timeshare-infra",
                "timeshare-platform-linux",
            ],
        ),
    ];
    for (krate, ok) in allowed {
        let forbidden: Vec<_> = workspace_deps_of(krate)?
            .difference(&sorted(ok))
            .cloned()
            .collect();
        assert!(
            forbidden.is_empty(),
            "{krate} must not depend on {forbidden:?}"
        );
    }
    Ok(())
}

#[test]
fn domain_has_no_workspace_dependency_of_any_kind() -> TestResult {
    let found: BTreeSet<_> = all_deps_of("timeshare-domain")?
        .into_iter()
        .filter(|name| name.starts_with(WORKSPACE_PREFIX))
        .collect();
    assert!(found.is_empty(), "timeshare-domain depends on {found:?}");
    Ok(())
}

#[test]
fn tokio_only_in_cli() -> TestResult {
    for krate in NON_EDGE_CRATES {
        assert!(!all_deps_of(krate)?.contains("tokio"), "{krate}");
    }
    Ok(())
}
