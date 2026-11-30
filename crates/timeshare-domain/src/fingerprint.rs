use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Hash of the files a service depends on, in total and per group.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fingerprint {
    pub full: String,
    pub groups: BTreeMap<String, String>,
}

/// Whether a running instance reloads on file changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReloadMode {
    Watch,
    NoReload,
}

/// The fingerprint of a running instance: at start, and as of now when watching.
#[derive(Clone, Copy, Debug)]
pub struct RunningPrint<'a> {
    pub at_start: &'a Fingerprint,
    pub now: Option<&'a Fingerprint>,
}

/// Result of comparing a caller's fingerprint with a running instance's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Comparison {
    Match,
    Differs { groups: Vec<String> },
}

impl Comparison {
    /// The groups that differ, or `None` for a match.
    pub fn differing(&self) -> Option<&[String]> {
        match self {
            Self::Match => None,
            Self::Differs { groups } => Some(groups),
        }
    }
}

/// Watch compares against the current print (falling back to the start print);
/// `NoReload` compares against the start print.
pub fn compare(caller: &Fingerprint, running: RunningPrint<'_>, mode: ReloadMode) -> Comparison {
    let target = match mode {
        ReloadMode::Watch => running.now.unwrap_or(running.at_start),
        ReloadMode::NoReload => running.at_start,
    };
    if caller.full == target.full {
        Comparison::Match
    } else {
        Comparison::Differs {
            groups: differing_groups(caller, target),
        }
    }
}

/// Only `NoReload` instances go stale. The list is never empty: a change that no
/// group explains (a path change, say) is reported as `other`.
pub fn stale_groups(
    mode: ReloadMode,
    at_start: &Fingerprint,
    now: &Fingerprint,
) -> Option<Vec<String>> {
    if mode == ReloadMode::Watch || now.full == at_start.full {
        return None;
    }
    let groups = differing_groups(at_start, now);
    Some(if groups.is_empty() {
        vec![OTHER_GROUP.to_owned()]
    } else {
        groups
    })
}

/// The group that names a difference in the service config, not in files. Reserved: no
/// input group may use it.
pub const CONFIG_GROUP: &str = "config";

/// The group of the files that no input group matches. Reserved: no input group may use it.
pub const OTHER_GROUP: &str = "other";

/// Adds the config difference to a file comparison and to the stale groups. `running` is
/// the launch hash the instance runs with (`None` for state from before the hash, which
/// never differs). `own` says the instance is in the caller's checkout: then the caller's
/// config is the instance's config as it is now, and a difference also means stale.
pub fn with_config(
    comparison: Comparison,
    stale: Option<Vec<String>>,
    running: Option<&str>,
    caller: &str,
    own: bool,
) -> (Comparison, Option<Vec<String>>) {
    if running.is_none_or(|h| h == caller) {
        return (comparison, stale);
    }
    let add = |mut groups: Vec<String>| {
        if !groups.iter().any(|g| g == CONFIG_GROUP) {
            groups.push(CONFIG_GROUP.to_owned());
            groups.sort();
        }
        groups
    };
    let comparison = Comparison::Differs {
        groups: match comparison {
            Comparison::Match => vec![CONFIG_GROUP.to_owned()],
            Comparison::Differs { groups } => add(groups),
        },
    };
    let stale = if own {
        Some(add(stale.unwrap_or_default()))
    } else {
        stale
    };
    (comparison, stale)
}

/// Sorted names of groups whose hash differs; a group missing on one side differs.
fn differing_groups(a: &Fingerprint, b: &Fingerprint) -> Vec<String> {
    a.groups
        .keys()
        .chain(b.groups.keys())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .filter(|name| a.groups.get(*name) != b.groups.get(*name))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fp(full: &str, groups: &[(&str, &str)]) -> Fingerprint {
        Fingerprint {
            full: full.into(),
            groups: groups
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        }
    }

    #[test]
    fn watch_compares_with_now() {
        let start = fp("a", &[("other", "1")]);
        let now = fp("b", &[("other", "2")]);
        let caller = fp("b", &[("other", "2")]);
        let running = RunningPrint {
            at_start: &start,
            now: Some(&now),
        };
        assert_eq!(
            compare(&caller, running, ReloadMode::Watch),
            Comparison::Match
        );
        let no_now = RunningPrint {
            at_start: &start,
            now: None,
        };
        assert_eq!(
            compare(&caller, no_now, ReloadMode::Watch),
            Comparison::Differs {
                groups: vec!["other".into()]
            }
        );
    }

    #[test]
    fn config_difference_adds_the_config_group() {
        let differs = |g: &[&str]| Comparison::Differs {
            groups: g.iter().map(|s| (*s).to_owned()).collect(),
        };
        let same = with_config(Comparison::Match, None, Some("a"), "a", true);
        assert_eq!(same, (Comparison::Match, None));
        let legacy = with_config(Comparison::Match, None, None, "a", true);
        assert_eq!(legacy, (Comparison::Match, None));

        let other = with_config(Comparison::Match, None, Some("a"), "b", false);
        assert_eq!(other, (differs(&["config"]), None));
        let both = with_config(differs(&["src"]), None, Some("a"), "b", false);
        assert_eq!(both.0, differs(&["config", "src"]));

        let own = with_config(
            Comparison::Match,
            Some(vec!["src".into()]),
            Some("a"),
            "b",
            true,
        );
        assert_eq!(own.1, Some(vec!["config".into(), "src".into()]));
        let own_fresh = with_config(Comparison::Match, None, Some("a"), "b", true);
        assert_eq!(own_fresh.1, Some(vec!["config".into()]));
    }

    #[test]
    fn noreload_compares_with_start() {
        let start = fp("a", &[("other", "1")]);
        let now = fp("b", &[("other", "2")]);
        let caller = fp("a", &[("other", "1")]);
        let running = RunningPrint {
            at_start: &start,
            now: Some(&now),
        };
        assert_eq!(
            compare(&caller, running, ReloadMode::NoReload),
            Comparison::Match
        );
    }

    #[test]
    fn differs_lists_groups_sorted() {
        let start = fp("a", &[("web", "1"), ("api", "1"), ("same", "1")]);
        let caller = fp(
            "b",
            &[("web", "2"), ("api", "2"), ("same", "1"), ("new", "9")],
        );
        let running = RunningPrint {
            at_start: &start,
            now: None,
        };
        assert_eq!(
            compare(&caller, running, ReloadMode::NoReload),
            Comparison::Differs {
                groups: vec!["api".into(), "new".into(), "web".into()]
            }
        );
        let only_full = fp("c", &[("web", "1"), ("api", "1"), ("same", "1")]);
        assert_eq!(
            compare(&only_full, running, ReloadMode::NoReload),
            Comparison::Differs { groups: vec![] }
        );
    }

    #[test]
    fn watch_is_never_stale() {
        let a = fp("a", &[("other", "1")]);
        let b = fp("b", &[("other", "2")]);
        assert_eq!(stale_groups(ReloadMode::Watch, &a, &b), None);
    }

    #[test]
    fn noreload_changed_checkout_is_stale_with_groups() {
        let a = fp("a", &[("web", "1"), ("api", "1")]);
        let same = a.clone();
        assert_eq!(stale_groups(ReloadMode::NoReload, &a, &same), None);
        let b = fp("b", &[("web", "2"), ("api", "1")]);
        assert_eq!(
            stale_groups(ReloadMode::NoReload, &a, &b),
            Some(vec!["web".to_owned()])
        );
        let only_full = fp("c", &[("web", "1"), ("api", "1")]);
        assert_eq!(
            stale_groups(ReloadMode::NoReload, &a, &only_full),
            Some(vec!["other".to_owned()])
        );
    }
}
