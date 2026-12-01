use super::*;
use crate::view::ui::text::width;
use timeshare_app::ports::install::InstallProgress as P;

fn look(columns: usize) -> Look {
    Look {
        rich: true,
        color: false,
        width: columns,
    }
}

fn path() -> BinaryStep {
    BinaryStep::CargoPath {
        checkout: "/work/timeshare".into(),
    }
}

fn update_plugin() -> PluginStep {
    PluginStep::Update { git_ref: None }
}

fn shown(steps: &Steps, frame: usize, columns: usize, now: Instant) -> Vec<String> {
    steps
        .lines(frame, columns, now)
        .iter()
        .map(|l| l.render(&look(columns)))
        .collect()
}

fn building(done: u64, total: u64, krate: &str) -> InstallProgress {
    P::new(InstallPhase::Building)
        .amount(Amount::items(done, total))
        .detail(krate)
}

#[test]
fn the_steps_are_made_from_what_the_plan_says_will_happen() {
    let rows = |b: &BinaryStep, p: &PluginStep| -> Vec<Kind> {
        locked(&Steps::for_update(b, p).inner)
            .rows
            .iter()
            .map(|r| r.kind)
            .collect()
    };
    assert_eq!(
        rows(&path(), &update_plugin()),
        [Kind::Probe, Kind::Binary, Kind::Plugin]
    );
    assert_eq!(
        rows(&BinaryStep::CratesIo, &PluginStep::Skip),
        [Kind::Binary]
    );
    assert_eq!(
        rows(&BinaryStep::Skip, &PluginStep::Reinstall),
        [Kind::Plugin]
    );
    assert_eq!(
        rows(&BinaryStep::Release, &PluginStep::NotSetUp),
        [Kind::Binary]
    );
}

#[test]
fn what_is_still_to_come_is_shown_as_pending() {
    let steps = Steps::for_update(&path(), &update_plugin());
    let rows = shown(&steps, 0, 100, Instant::now());
    assert_eq!(
        rows,
        [
            "  ○ Building the new version",
            "  ○ Installing",
            "  ○ Updating plugin"
        ]
    );
}

#[test]
fn a_bar_with_an_amount_a_detail_and_a_time() {
    let now = Instant::now();
    let steps = Steps::for_update(&BinaryStep::CratesIo, &PluginStep::Skip);
    steps.apply(&building(214, 331, "serde_json"), now);
    let rows = shown(&steps, 2, 100, now + Duration::from_secs(38));
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert!(row.starts_with("  ⠹ Building"), "{row}");
    assert!(row.contains("━"), "{row}");
    assert!(row.contains("╸"), "{row}");
    assert!(row.contains("  214/331  serde_json  38s"), "{row}");
}

#[test]
fn a_finished_step_collapses_to_its_name_and_its_time() {
    let now = Instant::now();
    let steps = Steps::for_update(&BinaryStep::CratesIo, &update_plugin());
    steps.apply(&building(10, 20, "x"), now);
    steps.apply(
        &P::new(InstallPhase::Plugin).detail("claude plugin update timeshare"),
        now + Duration::from_secs(52),
    );
    let rows = shown(&steps, 0, 100, now + Duration::from_secs(55));
    assert_eq!(rows[0], "  ✔ Building         52s".replace("52s", "52.0s"));
    assert!(
        rows[1].starts_with("  ⠋ Updating plugin  claude plugin update timeshare"),
        "{rows:?}"
    );
    assert!(rows[1].ends_with("3s"), "{rows:?}");
}

#[test]
fn the_binary_is_one_row_whose_label_is_the_phase_and_it_may_go_back() {
    let now = Instant::now();
    let steps = Steps::for_update(&BinaryStep::CratesIo, &PluginStep::Skip);
    let label = |at: u64| -> String {
        let rows = shown(&steps, 0, 100, now + Duration::from_secs(at));
        assert_eq!(rows.len(), 1, "{rows:?}");
        rows[0].clone()
    };
    steps.apply(&P::new(InstallPhase::Checking), now);
    assert!(label(1).starts_with("  ⠋ Checking"), "{}", label(1));
    steps.apply(
        &P::new(InstallPhase::Fetching).amount(Amount::percent(40)),
        now,
    );
    assert!(label(2).contains("Fetching"), "{}", label(2));
    assert!(label(2).contains("40%"), "{}", label(2));
    steps.apply(&building(1, 9, "a"), now);
    assert!(label(3).contains("Building"), "{}", label(3));
    steps.apply(&P::new(InstallPhase::Fetching).detail("more crates"), now);
    let back = label(4);
    assert!(back.contains("Fetching"), "{back}");
    assert!(
        !back.contains("1/9"),
        "an amount of another phase is dropped: {back}"
    );
    assert!(back.ends_with("4s"), "one timer for the whole step: {back}");
}

#[test]
fn a_phase_without_news_keeps_its_amount_and_the_timer_runs() {
    let now = Instant::now();
    let steps = Steps::for_update(&BinaryStep::CratesIo, &PluginStep::Skip);
    steps.apply(&building(5, 10, "serde"), now);
    steps.apply(&P::new(InstallPhase::Building), now);
    let rows = shown(&steps, 0, 100, now + Duration::from_secs(75));
    assert!(rows[0].contains("5/10  serde"), "{rows:?}");
    assert!(rows[0].ends_with("1m 15s"), "{rows:?}");
}

#[test]
fn the_probe_and_the_install_are_two_rows() {
    let now = Instant::now();
    let steps = Steps::for_update(&path(), &PluginStep::Skip);
    assert!(steps.begin_probe());
    steps.apply(&building(3, 10, "a"), now);
    steps.end_probe(now + Duration::from_secs(52), true);
    steps.apply(
        &P::new(InstallPhase::Installing),
        now + Duration::from_secs(53),
    );
    let rows = shown(&steps, 0, 100, now + Duration::from_secs(55));
    assert!(
        rows[0].starts_with("  ✔ Building the new version"),
        "{rows:?}"
    );
    assert!(rows[0].ends_with("52.0s"), "{rows:?}");
    assert!(rows[1].starts_with("  ⠋ Installing"), "{rows:?}");
}

#[test]
fn the_stop_step_comes_before_the_install_and_counts_instances() {
    let now = Instant::now();
    let steps = Steps::for_update(&BinaryStep::Release, &update_plugin());
    steps.add_stop();
    steps.apply(
        &P::new(InstallPhase::Stopping).amount(Amount::items(1, 3)),
        now,
    );
    let rows = shown(&steps, 0, 100, now + Duration::from_secs(1));
    assert!(rows[0].starts_with("  ⠋ Stopping instances"), "{rows:?}");
    assert!(rows[0].contains("1/3"), "{rows:?}");
    assert!(rows[1].starts_with("  ○ Downloading"), "{rows:?}");
    steps.apply(
        &P::new(InstallPhase::Downloading),
        now + Duration::from_secs(2),
    );
    let rows = shown(&steps, 0, 100, now + Duration::from_secs(3));
    assert!(rows[0].starts_with("  ✔ Stopping instances"), "{rows:?}");
}

#[test]
fn a_download_shows_bytes_and_a_bar_or_only_the_amount_when_the_total_is_unknown() {
    let now = Instant::now();
    let steps = Steps::for_update(&BinaryStep::Release, &PluginStep::Skip);
    steps.apply(
        &P::new(InstallPhase::Downloading)
            .amount(Amount::bytes(3_250_000, Some(8_800_000)))
            .detail("timeshare-x86_64.tar.xz"),
        now,
    );
    let rows = shown(&steps, 0, 100, now + Duration::from_secs(4));
    assert!(rows[0].contains("━"), "{rows:?}");
    assert!(rows[0].contains("3.1/8.4 MB"), "{rows:?}");
    steps.apply(
        &P::new(InstallPhase::Downloading).amount(Amount::bytes(3_250_000, None)),
        now,
    );
    let rows = shown(&steps, 0, 100, now + Duration::from_secs(4));
    assert!(!rows[0].contains('━') && !rows[0].contains('─'), "{rows:?}");
    assert!(rows[0].contains("3.1 MB"), "{rows:?}");
    assert!(rows[0].starts_with("  ⠋ Downloading"), "{rows:?}");
}

#[test]
fn amounts_read_as_items_percent_and_bytes() {
    assert_eq!(amount_text(&Amount::items(214, 331)), "214/331");
    assert_eq!(amount_text(&Amount::percent(45)), "45%");
    assert_eq!(amount_text(&Amount::bytes(512, None)), "512 B");
    assert_eq!(amount_text(&Amount::bytes(2048, Some(4096))), "2.0/4.0 KB");
    assert_eq!(amount_text(&Amount::bytes(1_572_864, None)), "1.5 MB");
}

#[test]
fn a_narrow_terminal_cuts_the_detail_first_then_the_bar() {
    let now = Instant::now();
    let steps = Steps::for_update(&BinaryStep::CratesIo, &PluginStep::Skip);
    steps.apply(
        &building(214, 331, "serde_json_a_very_long_crate_name"),
        now,
    );
    let at = now + Duration::from_secs(38);
    let wide = shown(&steps, 0, 100, at).remove(0);
    assert!(wide.contains("serde_json_a_very_long_crate_name"), "{wide}");
    let mid = shown(&steps, 0, 70, at).remove(0);
    assert!(mid.contains('━'), "{mid}");
    assert!(mid.contains("serde"), "{mid}");
    assert!(
        mid.contains('…') || !mid.contains("serde_json_a_very_long_crate_name"),
        "{mid}"
    );
    let narrow = shown(&steps, 0, 40, at).remove(0);
    assert!(!narrow.contains("serde"), "{narrow}");
    assert!(
        narrow.contains("214/331") && narrow.ends_with("38s"),
        "{narrow}"
    );
    let tiny = shown(&steps, 0, 30, at).remove(0);
    assert!(tiny.ends_with("38s"), "{tiny}");
}

#[test]
fn no_row_is_wider_than_the_terminal_at_any_width() {
    let now = Instant::now();
    let steps = Steps::for_update(&path(), &update_plugin());
    assert!(steps.begin_probe());
    steps.apply(&building(214, 331, "serde_json"), now);
    steps.end_probe(now + Duration::from_secs(5), true);
    steps.apply(
        &P::new(InstallPhase::Plugin).detail("claude plugin marketplace update timeshare"),
        now + Duration::from_secs(6),
    );
    for columns in [40, 50, 60, 80, 120] {
        for row in shown(&steps, 1, columns, now + Duration::from_secs(9)) {
            assert!(width(&row) < columns, "{columns}: {row:?}");
        }
    }
    // Narrower than the longest label, the live area clips what is left.
    for columns in [1, 10, 30] {
        for row in shown(&steps, 1, columns, now + Duration::from_secs(9)) {
            assert!(!row.is_empty(), "{columns}");
        }
    }
}

#[test]
fn the_finished_steps_stay_as_lines_for_the_error_above_which_they_print() {
    let now = Instant::now();
    let steps = Steps::for_update(&path(), &update_plugin());
    assert!(steps.begin_probe());
    steps.apply(&building(3, 10, "a"), now);
    steps.end_probe(now + Duration::from_secs(52), true);
    steps.apply(
        &P::new(InstallPhase::Installing),
        now + Duration::from_secs(53),
    );
    let done: Vec<String> = steps
        .done_lines()
        .iter()
        .map(|l| l.render(&look(100)))
        .collect();
    assert_eq!(done, ["  ✔ Building the new version  52.0s"]);
}

#[test]
fn work_that_reports_on_any_thread_is_watched() {
    let steps = Steps::for_update(&BinaryStep::Release, &PluginStep::Skip);
    let observer: &dyn InstallObserver = &steps;
    assert!(observer.watching());
    std::thread::scope(|scope| {
        scope.spawn(|| observer.progress(P::new(InstallPhase::Downloading)));
    });
    let rows = shown(&steps, 0, 100, Instant::now());
    assert!(rows[0].contains("Downloading"), "{rows:?}");
}

#[test]
fn a_report_for_a_step_that_is_not_planned_is_ignored() {
    let steps = Steps::for_update(&BinaryStep::Release, &PluginStep::Skip);
    steps.apply(&P::new(InstallPhase::Plugin), Instant::now());
    steps.apply(&P::new(InstallPhase::Stopping), Instant::now());
    assert_eq!(shown(&steps, 0, 100, Instant::now()), ["  ○ Downloading"]);
}

#[test]
fn setup_has_one_step_for_the_plugin() {
    let steps = Steps::for_plugin("Setting up plugin");
    steps.apply(
        &P::new(InstallPhase::Plugin).detail("claude plugin marketplace add /x"),
        Instant::now(),
    );
    let rows = shown(&steps, 0, 100, Instant::now());
    assert_eq!(rows.len(), 1);
    assert!(
        rows[0].contains("Setting up plugin  claude plugin marketplace add /x"),
        "{rows:?}"
    );
}

#[test]
fn a_probe_that_failed_is_not_a_finished_step() {
    let now = Instant::now();
    let steps = Steps::for_update(&path(), &update_plugin());
    assert!(steps.begin_probe());
    steps.apply(&building(3, 10, "a"), now);
    steps.end_probe(now + Duration::from_secs(5), false);
    assert!(steps.done_lines().is_empty());
}

#[test]
fn an_install_that_failed_leaves_only_the_steps_that_finished() {
    let now = Instant::now();
    let steps = Steps::for_update(&path(), &update_plugin());
    assert!(steps.begin_probe());
    steps.apply(&building(3, 10, "a"), now);
    steps.end_probe(now + Duration::from_secs(5), true);
    steps.apply(&building(1, 10, "b"), now + Duration::from_secs(6));
    let done: Vec<String> = steps
        .done_lines()
        .iter()
        .map(|l| l.render(&look(100)))
        .collect();
    assert_eq!(done, ["  ✔ Building the new version  5.0s"]);
}
