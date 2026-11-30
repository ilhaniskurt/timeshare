use super::histogram::Histogram;
use crate::ids::ProjectId;
use crate::time::Timestamp;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Named counters and histograms plus the span of time they cover.
///
/// Unknown names are kept as-is so files from a newer version survive a rewrite.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tally {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub counters: BTreeMap<String, u64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub histograms: BTreeMap<String, Histogram>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_seen: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen: Option<Timestamp>,
}

impl Tally {
    /// Adds `n` to the counter `name`.
    pub fn add(&mut self, name: &str, n: u64) {
        let c = self.counters.entry(name.to_owned()).or_insert(0);
        *c = c.saturating_add(n);
    }

    /// Records `v` in the histogram `name`.
    pub fn observe(&mut self, name: &str, v: u64) {
        self.histograms
            .entry(name.to_owned())
            .or_default()
            .record(v);
    }

    /// The counter `name`, 0 when absent.
    pub fn get(&self, name: &str) -> u64 {
        self.counters.get(name).copied().unwrap_or(0)
    }

    /// Widens the seen span to include `at`.
    pub fn seen(&mut self, at: Timestamp) {
        self.first_seen = Some(self.first_seen.map_or(at, |f| f.min(at)));
        self.last_seen = Some(self.last_seen.map_or(at, |l| l.max(at)));
    }

    /// Adds `o` into `self`; the seen span becomes the union.
    pub fn merge(&mut self, o: &Self) {
        for (name, n) in &o.counters {
            self.add(name, *n);
        }
        for (name, h) in &o.histograms {
            self.histograms.entry(name.clone()).or_default().merge(h);
        }
        if let Some(f) = o.first_seen {
            self.first_seen = Some(self.first_seen.map_or(f, |m| m.min(f)));
        }
        if let Some(l) = o.last_seen {
            self.last_seen = Some(self.last_seen.map_or(l, |m| m.max(l)));
        }
    }
}

/// A global tally plus one per project.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tallies {
    #[serde(default)]
    pub global: Tally,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub projects: BTreeMap<ProjectId, Tally>,
}

impl Tallies {
    /// Adds `o` into `self`, globally and per project.
    pub fn merge(&mut self, o: &Self) {
        self.global.merge(&o.global);
        for (p, t) in &o.projects {
            self.projects.entry(p.clone()).or_default().merge(t);
        }
    }

    /// Adds `delta` to the global tally and, when given, to `project`'s tally.
    pub fn add(&mut self, project: Option<&ProjectId>, delta: &Tally) {
        self.global.merge(delta);
        if let Some(p) = project {
            self.projects.entry(p.clone()).or_default().merge(delta);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestResult;

    #[test]
    fn tally_merge_adds_and_widens_seen() {
        let mut a = Tally::default();
        a.add("x", 2);
        a.observe("h", 3);
        a.seen(Timestamp(100));
        a.seen(Timestamp(200));
        let mut b = Tally::default();
        b.add("x", 5);
        b.add("y", 1);
        b.observe("h", 1000);
        b.seen(Timestamp(50));
        b.seen(Timestamp(150));
        a.merge(&b);
        assert_eq!(a.get("x"), 7);
        assert_eq!(a.get("y"), 1);
        assert_eq!(a.get("missing"), 0);
        assert_eq!(a.histograms["h"].count, 2);
        assert_eq!(a.first_seen, Some(Timestamp(50)));
        assert_eq!(a.last_seen, Some(Timestamp(200)));

        let mut empty = Tally::default();
        empty.merge(&a);
        assert_eq!(empty.first_seen, Some(Timestamp(50)));
    }

    #[test]
    fn tally_unknown_names_survive_roundtrip() -> TestResult {
        let t: Tally = serde_json::from_str(r#"{"counters":{"future.metric":5}}"#)?;
        assert_eq!(t.get("future.metric"), 5);
        let back = serde_json::to_value(&t)?;
        assert_eq!(back["counters"]["future.metric"], 5);
        assert!(back.get("histograms").is_none());
        assert!(back.get("first_seen").is_none());
        Ok(())
    }

    #[test]
    fn tallies_add_goes_to_global_and_project() {
        let p = ProjectId("p-1".into());
        let mut delta = Tally::default();
        delta.add("x", 1);
        let mut t = Tallies::default();
        t.add(Some(&p), &delta);
        t.add(None, &delta);
        assert_eq!(t.global.get("x"), 2);
        assert_eq!(t.projects[&p].get("x"), 1);

        let mut other = Tallies::default();
        other.add(Some(&p), &delta);
        t.merge(&other);
        assert_eq!(t.global.get("x"), 3);
        assert_eq!(t.projects[&p].get("x"), 2);
    }
}

#[cfg(test)]
mod properties {
    use super::*;
    use proptest::prelude::*;

    const NAMES: [&str; 3] = ["a", "b", "c"];

    fn tally() -> impl Strategy<Value = Tally> {
        (
            prop::collection::vec((0usize..3, 0u64..1000), 0..6),
            prop::collection::vec((0usize..3, 0u64..100_000), 0..6),
            prop::collection::vec(0u64..10_000, 0..4),
        )
            .prop_map(|(adds, observations, seen)| {
                let mut t = Tally::default();
                for (name, n) in adds {
                    t.add(NAMES[name], n);
                }
                for (name, v) in observations {
                    t.observe(NAMES[name], v);
                }
                for at in seen {
                    t.seen(Timestamp(at));
                }
                t
            })
    }

    fn merged(a: &Tally, b: &Tally) -> Tally {
        let mut out = a.clone();
        out.merge(b);
        out
    }

    proptest! {
        #[test]
        fn merge_is_commutative(a in tally(), b in tally()) {
            prop_assert_eq!(merged(&a, &b), merged(&b, &a));
        }

        #[test]
        fn merge_is_associative(a in tally(), b in tally(), c in tally()) {
            prop_assert_eq!(merged(&merged(&a, &b), &c), merged(&a, &merged(&b, &c)));
        }

        #[test]
        fn an_empty_tally_is_neutral(a in tally()) {
            prop_assert_eq!(&merged(&a, &Tally::default()), &a);
            prop_assert_eq!(merged(&Tally::default(), &a), a);
        }

        #[test]
        fn the_seen_span_is_ordered_and_covers_both_sides(a in tally(), b in tally()) {
            let m = merged(&a, &b);
            if let (Some(first), Some(last)) = (m.first_seen, m.last_seen) {
                prop_assert!(first <= last);
            }
            for side in [&a, &b] {
                if let Some(first) = side.first_seen {
                    prop_assert!(m.first_seen <= Some(first));
                }
                if let Some(last) = side.last_seen {
                    prop_assert!(m.last_seen >= Some(last));
                }
            }
        }

        #[test]
        fn counters_add_up(a in tally(), b in tally()) {
            let m = merged(&a, &b);
            for name in NAMES {
                prop_assert_eq!(m.get(name), a.get(name) + b.get(name));
            }
        }

        #[test]
        fn json_round_trip_keeps_the_tally(a in tally()) {
            let json = serde_json::to_string(&a).map_err(|e| TestCaseError::fail(e.to_string()))?;
            let back: Tally = serde_json::from_str(&json).map_err(|e| TestCaseError::fail(e.to_string()))?;
            prop_assert_eq!(back, a);
        }

        #[test]
        fn tallies_add_keeps_global_and_project_sums(
            ops in prop::collection::vec((prop::option::of(0usize..2), tally()), 0..6),
        ) {
            let projects = [ProjectId("p0".into()), ProjectId("p1".into())];
            let mut tallies = Tallies::default();
            let mut global = Tally::default();
            let mut per_project = [Tally::default(), Tally::default()];
            for (project, delta) in &ops {
                tallies.add(project.map(|i| &projects[i]), delta);
                global.merge(delta);
                if let Some(i) = project {
                    per_project[*i].merge(delta);
                }
            }
            prop_assert_eq!(&tallies.global, &global);
            for (i, expected) in per_project.iter().enumerate() {
                if let Some(actual) = tallies.projects.get(&projects[i]) {
                    prop_assert_eq!(actual, expected);
                } else {
                    prop_assert_eq!(expected, &Tally::default());
                }
            }
        }
    }
}
