use super::*;
use crate::commands::doctor::{IdentityView, PortView, TelemetryView};
use crate::commands::rich::support::{WIDTHS, assert_fits, column_of, look};

fn view() -> DoctorView {
    DoctorView {
        identity: Some(IdentityView {
            session_id: "s-ab12".into(),
            source: "env TIMESHARE_SESSION",
        }),
        identity_error: None,
        state_dir: "/var/state/timeshare".into(),
        config: Some("demo (2 services)".into()),
        config_error: None,
        config_invalid: false,
        ports: vec![
            PortView {
                service: "api".into(),
                port: 5000,
                status: "free".into(),
            },
            PortView {
                service: "web".into(),
                port: 3000,
                status: "foreign listener (pid 4242 `node`)".into(),
            },
        ],
        platform: "linux".into(),
        install: Some("release 0.2.0".into()),
        install_error: None,
        binary: "/usr/bin/timeshare".into(),
        state_schema: 7,
        max_instances: None,
        telemetry: TelemetryView {
            enabled: false,
            dir: None,
        },
        warnings: vec!["2 instance(s) with a dead supervisor".into()],
    }
}

fn text(v: &DoctorView, columns: usize) -> String {
    let look = look(columns);
    block(v, columns).render(&look)
}

fn row<'a>(out: &'a str, key: &str) -> &'a str {
    out.lines().find(|r| r.contains(key)).unwrap_or_default()
}

#[test]
fn four_sections_and_every_fact_of_the_plain_text() {
    let out = text(&view(), 100);
    let heads: Vec<&str> = out
        .lines()
        .filter(|r| r.starts_with("  ") && !r.starts_with("   ") && !r.starts_with("  !"))
        .collect();
    assert_eq!(
        heads,
        ["  Session", "  Project", "  Install", "  State"],
        "{out}"
    );
    for fact in [
        "s-ab12",
        "source: env TIMESHARE_SESSION",
        "/var/state/timeshare",
        "demo (2 services)",
        "port 5000",
        "api, free",
        "port 3000",
        "linux",
        "release 0.2.0",
        "/usr/bin/timeshare",
        "telemetry",
        "off",
        "2 instance(s) with a dead supervisor",
    ] {
        assert!(out.contains(fact), "{fact}: {out}");
    }
}

#[test]
fn a_check_has_a_mark_that_says_how_it_went() {
    let out = text(&view(), 100);
    assert!(row(&out, "identity").contains("✔"), "{out}");
    assert!(row(&out, "config").contains("✔"), "{out}");
    assert!(row(&out, "port 5000").contains("✔"), "{out}");
    assert!(row(&out, "port 3000").contains('!'), "{out}");
    assert!(!row(&out, "platform").contains(['✔', '!', '✖']), "{out}");
    assert!(
        out.contains("  ! 2 instance(s) with a dead supervisor"),
        "{out}"
    );
}

#[test]
fn a_config_that_does_not_load_fails_and_a_missing_one_is_a_warning() {
    let mut v = view();
    v.config = None;
    v.config_error = Some("config error: bad".into());
    v.config_invalid = true;
    assert!(row(&text(&v, 100), "config").contains('✖'));
    v.config_invalid = false;
    v.config_error = Some("no timeshare.toml covers /x".into());
    assert!(row(&text(&v, 100), "config").contains('!'));
    v.identity = None;
    v.identity_error = Some("no session".into());
    let out = text(&v, 100);
    assert!(row(&out, "identity").contains("none (no session)"), "{out}");
}

#[test]
fn the_values_line_up_in_one_column() {
    let out = text(&view(), 100);
    let col = |key: &str, value: &str| column_of(row(&out, key), value);
    assert_eq!(col("identity", "s-ab12"), col("platform", "linux"));
    assert_eq!(col("config", "demo"), col("max instances", "none"));
}

#[test]
fn every_row_fits_at_40_80_and_120_and_no_text_is_lost() {
    let mut v = view();
    v.binary =
        "/a/very/long/path/to/the/binary/of/timeshare/that/does/not/fit/in/forty/columns".into();
    for columns in WIDTHS {
        let out = text(&v, columns);
        assert_fits(&out, columns);
    }
    assert!(text(&v, 120).contains(&v.binary));
}

#[test]
fn paths_under_home_are_shortened() {
    let home = std::env::var("HOME").unwrap_or_default();
    if home.len() < 2 {
        return;
    }
    let mut v = view();
    v.state_dir = format!("{home}/.local/state/timeshare");
    assert!(text(&v, 100).contains("~/.local/state/timeshare"));
}

#[test]
fn a_narrow_terminal_puts_the_value_under_its_label() {
    let out = text(&view(), 40);
    let rows: Vec<&str> = out.lines().collect();
    let at = rows
        .iter()
        .position(|r| r.contains("identity"))
        .unwrap_or(0);
    assert_eq!(rows[at], "    ✔ identity");
    assert_eq!(rows[at + 1], "      s-ab12 (source: env");
    assert!(out.contains("/usr/bin/timeshare"), "{out}");
    assert!(rows.contains(&"      platform  linux"), "{out}");
    for columns in WIDTHS {
        assert_fits(&text(&view(), columns), columns);
    }
}

#[test]
fn a_config_error_of_several_lines_keeps_its_caret_under_its_line() {
    let mut v = view();
    v.config = None;
    v.config_invalid = true;
    v.config_error = Some("timeshare.toml: bad value\n  |\n3 | port = x\n  |        ^".into());
    let out = text(&v, 100);
    let rows: Vec<&str> = out.lines().collect();
    let at = rows
        .iter()
        .position(|r| r.contains("✖ config"))
        .unwrap_or(0);
    let bar = |row: &str| column_of(row, "|");
    assert_eq!(bar(rows[at + 1]), bar(rows[at + 3]), "{out}");
    assert!(rows[at + 3].contains('^'), "{out}");
    assert!(rows[at + 2].contains("3 | port = x"), "{out}");
}

#[test]
fn an_install_that_is_not_known_is_a_warning_and_a_known_one_is_fine() {
    let mut v = view();
    v.install = Some("unknown (/usr/bin/timeshare)".into());
    assert!(row(&text(&v, 100), "install").contains('!'));
    v.install = Some("release 0.2.0 (receipt /r)".into());
    assert!(row(&text(&v, 100), "install").contains('✔'));
}
