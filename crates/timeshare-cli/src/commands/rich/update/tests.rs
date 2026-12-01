use super::*;
use crate::commands::rich::support::{WIDTHS, assert_fits, look};
use std::collections::BTreeMap;
use timeshare_app::ports::install::UpdatedBinary;
use timeshare_domain::ids::InstanceId;
use timeshare_domain::install::{BinaryStep, InstallSource, UpdatePlan};

fn check() -> UpdateCheck {
    UpdateCheck {
        plan: UpdatePlan {
            source: InstallSource::LocalPath {
                checkout: "/src/ts".into(),
            },
            binary: BinaryStep::CargoPath {
                checkout: "/src/ts".into(),
            },
            plugin: PluginStep::Skip,
        },
        install_line: "local checkout (58a4870)".into(),
        checkout: None,
        build: crate::build_info(),
        version: "0.1.0".into(),
        harness: None,
        harness_error: None,
        schema: SchemaCheck::Same(7),
        running: vec![InstanceId("i0".into())],
        other_schema: BTreeMap::new(),
        state_schema: 7,
    }
}

fn report(version: &str, changed: bool) -> UpdateReport {
    UpdateReport {
        binary: Some(UpdatedBinary {
            version: version.into(),
            changed,
        }),
        plugin: Ok(()),
        still_running: vec![InstanceId("i0".into()), InstanceId("i1".into())],
    }
}

fn summary_of(c: &UpdateCheck, r: &UpdateReport) -> Summary {
    crate::commands::update::summarize(c, r)
}

fn text(block: &Block, columns: usize) -> String {
    block.render(&look(columns))
}

#[test]
fn the_check_has_a_row_for_each_part_and_what_update_does_under_it() {
    let out = text(&check_block(&check(), 100), 100);
    let rows: Vec<&str> = out.lines().collect();
    assert!(
        rows[0].starts_with("  ✔ binary   local checkout (58a4870)"),
        "{out}"
    );
    assert!(rows[0].ends_with("0.1.0"), "{out}");
    assert!(
        rows[1].contains("update: cargo install from the working tree"),
        "{out}"
    );
    assert!(out.contains("○ plugin   skipped"), "{out}");
    assert!(
        out.contains("✔ state    schema 7 → 7 (compatible)"),
        "{out}"
    );
    assert!(
        out.contains("! running  1 instance (they keep the old binary until restarted)"),
        "{out}"
    );
}

#[test]
fn a_state_that_differs_or_cannot_be_read_is_a_warning() {
    let mut c = check();
    c.running.clear();
    c.schema = SchemaCheck::Differs { ours: 7, new: 8 };
    let out = text(&check_block(&c, 100), 100);
    assert!(out.contains("! state"), "{out}");
    assert!(out.contains("✔ running  none"), "{out}");
    c.other_schema = BTreeMap::from([(6, 2)]);
    let out = text(&check_block(&c, 100), 100);
    assert!(
        out.contains("found schema 6 files; this timeshare uses schema 7"),
        "{out}"
    );
    assert!(out.contains("2 unreadable, schema 6"), "{out}");
}

#[test]
fn the_summary_names_the_versions_and_what_to_do_next() {
    let c = check();
    let r = report("0.2.0", true);
    let out = text(&summary(&c, &r, &summary_of(&c, &r), 100), 100);
    assert!(out.contains("✔ binary   0.1.0 → 0.2.0"), "{out}");
    assert!(out.contains("! restart Claude Code"), "{out}");
    assert!(
        out.contains("! 2 running instances keep the old binary until restarted"),
        "{out}"
    );
    assert!(out.ends_with("try  timeshare restart <service>"), "{out}");
}

#[test]
fn a_binary_that_did_not_change_is_up_to_date() {
    let c = check();
    let r = report("0.1.0", false);
    let out = text(&summary(&c, &r, &summary_of(&c, &r), 100), 100);
    assert!(
        out.contains("✔ binary   already up to date (0.1.0)"),
        "{out}"
    );
    assert!(!out.contains("restart"), "{out}");
}

#[test]
fn a_plugin_that_failed_after_the_binary_is_an_error_row_and_names_the_rerun() {
    let c = check();
    let mut r = report("0.2.0", true);
    r.plugin = Err("claude: not found".into());
    let out = text(&summary(&c, &r, &summary_of(&c, &r), 100), 100);
    assert!(
        out.contains("✖ plugin   failed: claude: not found"),
        "{out}"
    );
    assert!(
        out.contains("! the binary is updated; the plugin step failed"),
        "{out}"
    );
    assert!(
        out.ends_with("try  timeshare update --plugin-only"),
        "{out}"
    );
}

#[test]
fn the_other_endings_are_one_row() {
    assert_eq!(text(&declined(), 80), "  Nothing changed.");
    assert_eq!(
        text(&cancelled("update cancelled: stop them first"), 80),
        "  ! update cancelled: stop them first"
    );
    let out = text(&nothing_to_do(&check(), 100), 100);
    assert!(out.ends_with("✔ nothing to update"), "{out}");
}

#[test]
fn every_row_fits_at_40_80_and_120() {
    let c = check();
    let r = report("0.2.0", true);
    for columns in WIDTHS {
        assert_fits(&text(&check_block(&c, columns), columns), columns);
        assert_fits(
            &text(&summary(&c, &r, &summary_of(&c, &r), columns), columns),
            columns,
        );
    }
}

#[test]
fn a_binary_that_update_refuses_to_replace_is_a_failed_row() {
    let mut c = check();
    c.plan.binary = BinaryStep::Refuse("cannot tell how it was installed".into());
    let out = text(&check_block(&c, 100), 100);
    assert!(out.starts_with("  ✖ binary"), "{out}");
    assert!(
        out.contains("update: refused: cannot tell how it was installed"),
        "{out}"
    );
}

#[test]
fn a_state_that_is_not_known_yet_is_not_a_check_mark() {
    let mut c = check();
    c.schema = SchemaCheck::Unknown;
    let out = text(&check_block(&c, 100), 100);
    assert!(out.contains("○ state"), "{out}");
}

#[test]
fn a_plugin_that_was_left_out_on_purpose_is_not_a_warning() {
    let out = text(&check_block(&check(), 100), 100);
    assert!(out.contains("○ plugin"), "{out}");
    let mut c = check();
    c.harness_error = Some("claude: not found".into());
    assert!(text(&check_block(&c, 100), 100).contains("! plugin"));
}

#[test]
fn an_error_of_several_lines_in_the_summary_keeps_its_lines() {
    let c = check();
    let mut r = report("0.2.0", true);
    r.plugin = Err("claude failed\n  detail one\n  detail two".into());
    let out = text(&summary(&c, &r, &summary_of(&c, &r), 100), 100);
    assert!(out.contains("✖ plugin   failed: claude failed\n"), "{out}");
    assert!(out.contains("\n               detail one\n"), "{out}");
    assert!(out.contains("\n               detail two\n"), "{out}");
}

#[test]
fn a_narrow_terminal_puts_what_a_part_is_under_its_label() {
    let out = text(&check_block(&check(), 40), 40);
    let rows: Vec<&str> = out.lines().collect();
    assert_eq!(rows[0], "  ✔ binary");
    assert!(rows[1].starts_with("      local checkout"), "{out}");
    assert!(
        out.contains("    update: cargo install from the working tree")
            || out.contains("    update: cargo install"),
        "{out}"
    );
    assert_fits(&out, 40);
}
