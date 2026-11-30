use crate::fingerprint::Comparison;
use crate::ids::{InstanceId, ServiceName};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};

/// How a named service picks an instance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Auto,
    Shared,
    Here,
}

/// An existing instance of a service, as seen by the caller.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub instance: InstanceId,
    pub checkout: PathBuf,
    pub ordinal: u16,
    pub is_primary: bool,
    pub crashed: bool,
    pub comparison: Comparison,
    /// Groups that changed since a `NoReload` instance started. Informational.
    pub stale: Option<Vec<String>>,
    pub notes: Vec<(String, String)>,
}

/// One live candidate in a mismatch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MismatchEntry {
    pub instance: InstanceId,
    /// The fingerprint groups that differ from the caller's checkout.
    pub groups: Vec<String>,
    /// The holders' notes, each with the holder's label.
    pub notes: Vec<(String, String)>,
}

/// Why `Auto` found nothing to join.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MismatchReport {
    pub service: ServiceName,
    pub candidates: Vec<MismatchEntry>,
}

/// What to do for one service.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Resolution {
    Join {
        instance: InstanceId,
        despite: Option<Vec<String>>,
    },
    RestartCrashed {
        instance: InstanceId,
    },
    StartHere,
    Unresolved(MismatchReport),
}

/// Picks what to do for `service` given its existing instances.
pub fn resolve(
    service: &ServiceName,
    mode: Mode,
    caller_checkout: &Path,
    candidates: &[Candidate],
) -> Resolution {
    let own = candidates
        .iter()
        .find(|c| c.checkout == caller_checkout && c.ordinal == 0);
    match mode {
        Mode::Here => here(own),
        Mode::Shared => {
            let live = || candidates.iter().filter(|c| !c.crashed);
            match live().find(|c| c.is_primary).or_else(|| live().next()) {
                Some(best) => Resolution::Join {
                    instance: best.instance.clone(),
                    despite: best.comparison.differing().map(<[String]>::to_vec),
                },
                None => here(own),
            }
        }
        Mode::Auto => {
            if let Some(own) = own.filter(|c| c.crashed) {
                return Resolution::RestartCrashed {
                    instance: own.instance.clone(),
                };
            }
            // A crashed instance in another checkout is neither joinable nor "an instance exists".
            let live: Vec<&Candidate> = candidates.iter().filter(|c| !c.crashed).collect();
            let matching = || live.iter().filter(|c| c.comparison == Comparison::Match);
            let best = matching()
                .find(|c| c.is_primary)
                .or_else(|| matching().find(|c| c.checkout == caller_checkout))
                .or_else(|| matching().next());
            if let Some(best) = best {
                return Resolution::Join {
                    instance: best.instance.clone(),
                    despite: None,
                };
            }
            if live.is_empty() {
                return Resolution::StartHere;
            }
            Resolution::Unresolved(MismatchReport {
                service: service.clone(),
                candidates: live
                    .iter()
                    .filter_map(|c| {
                        let groups = c.comparison.differing()?;
                        Some(MismatchEntry {
                            instance: c.instance.clone(),
                            groups: groups.to_vec(),
                            notes: c.notes.clone(),
                        })
                    })
                    .collect(),
            })
        }
    }
}

fn here(own: Option<&Candidate>) -> Resolution {
    match own {
        None => Resolution::StartHere,
        Some(c) if c.crashed => Resolution::RestartCrashed {
            instance: c.instance.clone(),
        },
        Some(c) => Resolution::Join {
            instance: c.instance.clone(),
            despite: None,
        },
    }
}

/// The services in a dependency cycle (those that could not be ordered).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CycleError {
    pub services: Vec<ServiceName>,
}

impl fmt::Display for CycleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names: Vec<&str> = self.services.iter().map(|s| s.0.as_str()).collect();
        write!(f, "dependency cycle among services: {}", names.join(", "))
    }
}

impl std::error::Error for CycleError {}

/// Orders `named` and their transitive dependencies into layers, dependencies first.
pub fn dependency_layers(
    named: &[ServiceName],
    deps: &BTreeMap<ServiceName, Vec<ServiceName>>,
) -> Result<Vec<Vec<ServiceName>>, CycleError> {
    let deps_of = |s: &ServiceName| -> BTreeSet<ServiceName> {
        deps.get(s).map_or_default(|d| d.iter().cloned().collect())
    };
    let mut remaining: BTreeSet<ServiceName> = BTreeSet::new();
    let mut stack: Vec<ServiceName> = named.to_vec();
    while let Some(s) = stack.pop() {
        if remaining.insert(s.clone()) {
            stack.extend(deps_of(&s));
        }
    }
    let mut layers = Vec::new();
    while !remaining.is_empty() {
        let layer: Vec<ServiceName> = remaining
            .iter()
            .filter(|s| deps_of(s).is_disjoint(&remaining))
            .cloned()
            .collect();
        if layer.is_empty() {
            return Err(CycleError {
                services: remaining.into_iter().collect(),
            });
        }
        for s in &layer {
            remaining.remove(s);
        }
        layers.push(layer);
    }
    Ok(layers)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{TestResult, expect_err};

    fn svc(name: &str) -> ServiceName {
        ServiceName(name.to_owned())
    }

    fn cand(id: &str, checkout: &str, ordinal: u16) -> Candidate {
        Candidate {
            instance: InstanceId(id.to_owned()),
            checkout: PathBuf::from(checkout),
            ordinal,
            is_primary: false,
            crashed: false,
            comparison: Comparison::Match,
            stale: None,
            notes: Vec::new(),
        }
    }

    fn differs(groups: &[&str]) -> Comparison {
        Comparison::Differs {
            groups: groups.iter().map(|g| (*g).to_owned()).collect(),
        }
    }

    fn join(id: &str) -> Resolution {
        Resolution::Join {
            instance: InstanceId(id.to_owned()),
            despite: None,
        }
    }

    fn deps_map(pairs: &[(&str, &[&str])]) -> BTreeMap<ServiceName, Vec<ServiceName>> {
        pairs
            .iter()
            .map(|(k, v)| (svc(k), v.iter().map(|d| svc(d)).collect()))
            .collect()
    }

    #[test]
    fn auto_joins_full_match_prefers_primary() {
        let mut primary = cand("primary", "/main", 0);
        primary.is_primary = true;
        let own = cand("own", "/wt", 0);
        let got = resolve(&svc("api"), Mode::Auto, Path::new("/wt"), &[own, primary]);
        assert_eq!(got, join("primary"));
    }

    #[test]
    fn auto_prefers_own_checkout_when_no_primary_matches() {
        let other = cand("other", "/other", 0);
        let own = cand("own", "/wt", 1);
        let got = resolve(&svc("api"), Mode::Auto, Path::new("/wt"), &[other, own]);
        assert_eq!(got, join("own"));
    }

    #[test]
    fn auto_no_instances_starts_here() {
        let got = resolve(&svc("api"), Mode::Auto, Path::new("/wt"), &[]);
        assert_eq!(got, Resolution::StartHere);
    }

    #[test]
    fn auto_only_foreign_crashed_starts_here() {
        let mut other = cand("other", "/other", 0);
        other.crashed = true;
        let got = resolve(&svc("api"), Mode::Auto, Path::new("/wt"), &[other]);
        assert_eq!(got, Resolution::StartHere);
    }

    #[test]
    fn auto_mismatch_is_unresolved_with_groups_and_notes() {
        let mut a = cand("a", "/main", 0);
        a.is_primary = true;
        a.comparison = differs(&["src"]);
        a.notes = vec![("sess1".into(), "fixing auth".into())];
        let mut b = cand("b", "/wt2", 0);
        b.comparison = differs(&["src", "deps"]);
        let mut crashed = cand("c", "/wt3", 0);
        crashed.crashed = true;
        crashed.comparison = differs(&["other"]);
        let got = resolve(&svc("api"), Mode::Auto, Path::new("/wt"), &[a, b, crashed]);
        assert_eq!(
            got,
            Resolution::Unresolved(MismatchReport {
                service: svc("api"),
                candidates: vec![
                    MismatchEntry {
                        instance: InstanceId("a".into()),
                        groups: vec!["src".into()],
                        notes: vec![("sess1".into(), "fixing auth".into())],
                    },
                    MismatchEntry {
                        instance: InstanceId("b".into()),
                        groups: vec!["src".into(), "deps".into()],
                        notes: Vec::new(),
                    },
                ],
            })
        );
    }

    #[test]
    fn auto_own_crashed_slot_restarts() {
        let mut own = cand("own", "/wt", 0);
        own.crashed = true;
        let mut primary = cand("primary", "/main", 0);
        primary.is_primary = true;
        let got = resolve(&svc("api"), Mode::Auto, Path::new("/wt"), &[primary, own]);
        assert_eq!(
            got,
            Resolution::RestartCrashed {
                instance: InstanceId("own".into())
            }
        );
    }

    #[test]
    fn auto_joins_stale_same_checkout() {
        let mut own = cand("own", "/wt", 0);
        own.stale = Some(vec!["src".into()]);
        let got = resolve(&svc("api"), Mode::Auto, Path::new("/wt"), &[own]);
        assert_eq!(got, join("own"));
    }

    #[test]
    fn shared_joins_despite_mismatch_records_groups() {
        let mut other = cand("other", "/other", 0);
        other.comparison = differs(&["src"]);
        let got = resolve(&svc("api"), Mode::Shared, Path::new("/wt"), &[other]);
        assert_eq!(
            got,
            Resolution::Join {
                instance: InstanceId("other".into()),
                despite: Some(vec!["src".into()]),
            }
        );
    }

    #[test]
    fn shared_prefers_primary_and_skips_crashed() {
        let mut crashed = cand("crashed", "/a", 0);
        crashed.crashed = true;
        let plain = cand("plain", "/b", 0);
        let mut primary = cand("primary", "/main", 0);
        primary.is_primary = true;
        let got = resolve(
            &svc("api"),
            Mode::Shared,
            Path::new("/wt"),
            &[crashed, plain, primary],
        );
        assert_eq!(got, join("primary"));
    }

    #[test]
    fn shared_without_live_candidates_starts_here() {
        let got = resolve(&svc("api"), Mode::Shared, Path::new("/wt"), &[]);
        assert_eq!(got, Resolution::StartHere);
    }

    #[test]
    fn here_joins_own_slot() {
        let mut primary = cand("primary", "/main", 0);
        primary.is_primary = true;
        let mut own = cand("own", "/wt", 0);
        own.comparison = differs(&["src"]);
        let got = resolve(&svc("api"), Mode::Here, Path::new("/wt"), &[primary, own]);
        assert_eq!(got, join("own"));
    }

    #[test]
    fn here_starts_when_own_slot_empty() {
        let mut primary = cand("primary", "/main", 0);
        primary.is_primary = true;
        let extra = cand("extra", "/wt", 1);
        let got = resolve(&svc("api"), Mode::Here, Path::new("/wt"), &[primary, extra]);
        assert_eq!(got, Resolution::StartHere);
    }

    #[test]
    fn here_restarts_crashed_own_slot() {
        let mut own = cand("own", "/wt", 0);
        own.crashed = true;
        let got = resolve(&svc("api"), Mode::Here, Path::new("/wt"), &[own]);
        assert_eq!(
            got,
            Resolution::RestartCrashed {
                instance: InstanceId("own".into())
            }
        );
    }

    #[test]
    fn layers_put_deps_first() -> TestResult {
        let deps = deps_map(&[("web", &["api", "cache"]), ("api", &["db"])]);
        let got = dependency_layers(&[svc("web")], &deps)?;
        assert_eq!(
            got,
            vec![
                vec![svc("cache"), svc("db")],
                vec![svc("api")],
                vec![svc("web")],
            ]
        );
        Ok(())
    }

    #[test]
    fn named_dependency_is_listed_once() -> TestResult {
        let deps = deps_map(&[("web", &["api"]), ("api", &[])]);
        let got = dependency_layers(&[svc("web"), svc("api")], &deps)?;
        assert_eq!(got, vec![vec![svc("api")], vec![svc("web")]]);
        Ok(())
    }

    #[test]
    fn transitive_deps_get_their_own_layers() -> TestResult {
        let deps = deps_map(&[("web", &["api"]), ("api", &["db"])]);
        let got = dependency_layers(&[svc("web")], &deps)?;
        assert_eq!(
            got,
            vec![vec![svc("db")], vec![svc("api")], vec![svc("web")]]
        );
        Ok(())
    }

    #[test]
    fn cycle_is_error() -> TestResult {
        let deps = deps_map(&[("a", &["b"]), ("b", &["a"]), ("c", &[])]);
        let err = expect_err(dependency_layers(&[svc("a"), svc("c")], &deps))?;
        assert_eq!(
            err,
            CycleError {
                services: vec![svc("a"), svc("b")]
            }
        );
        assert_eq!(err.to_string(), "dependency cycle among services: a, b");
        Ok(())
    }

    #[test]
    fn worktree_web_here_joins_api_auto() -> TestResult {
        let deps = deps_map(&[("web", &["api"]), ("api", &[])]);
        let layers = dependency_layers(&[svc("web")], &deps)?;
        assert_eq!(layers, vec![vec![svc("api")], vec![svc("web")]]);
        let wt = Path::new("/wt");
        let mut primary_api = cand("api-primary", "/main", 0);
        primary_api.is_primary = true;
        assert_eq!(
            resolve(&layers[0][0], Mode::Auto, wt, &[primary_api]),
            join("api-primary")
        );
        assert_eq!(
            resolve(&layers[1][0], Mode::Here, wt, &[]),
            Resolution::StartHere
        );
        Ok(())
    }
}
