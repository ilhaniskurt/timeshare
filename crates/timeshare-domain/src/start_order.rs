//! Launch ordering of the services of one checkout: who waits for whom.

use crate::ids::{InstanceKey, ServiceName};
use crate::instance::{Blocker, Instance};
use crate::time::Timestamp;
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

/// The port that a `--no-deps` instance gets for a missing dependency: nothing listens on it.
pub const NULL_PORT: u16 = 1;

/// `starting (waiting for api, db)`: the state word of a held instance. The word alone when
/// `waits_for` is empty.
pub fn waiting_word(word: &str, waits_for: &[impl AsRef<str>]) -> String {
    if waits_for.is_empty() {
        return word.to_owned();
    }
    format!("{word} (waiting for {})", joined(waits_for))
}

/// `web (without api)`: the name of an instance that runs without dependencies. The name
/// alone when `without` is empty.
pub fn name_without(name: &str, without: &[impl AsRef<str>]) -> String {
    if without.is_empty() {
        return name.to_owned();
    }
    format!("{name} (without {})", joined(without))
}

fn joined(names: &[impl AsRef<str>]) -> String {
    let names: Vec<&str> = names.iter().map(AsRef::as_ref).collect();
    names.join(", ")
}

/// True when `other` makes a new instance of `key` with `order` wait.
pub fn blocks(key: &InstanceKey, order: u16, other: &Instance, other_order: Option<u16>) -> bool {
    other.key.project == key.project
        && other.key.checkout == key.checkout
        && other_order.is_some_and(|o| o != order)
        && other.is_building()
}

/// `current` is the stored instance with the blocker's id, if any.
pub fn blocker_done(blocker: &Blocker, current: Option<&Instance>) -> bool {
    current.is_none_or(|c| c.generation != blocker.generation || !c.is_building())
}

/// `blockers`: for each one, its own `hold.until` if it is held, and its ready timeout.
pub fn hold_until(
    now: Timestamp,
    blockers: &[(Option<Timestamp>, Duration)],
    grace: Duration,
) -> Timestamp {
    blockers
        .iter()
        .map(|(own_until, timeout)| own_until.unwrap_or(now).plus(*timeout).plus(grace))
        .fold(now, Ord::max)
}

/// The first (dependent, dependency) pair where the dependent has the lower number.
///
/// Follows `depends_on` transitively. A service with no number is skipped, but its
/// dependencies are followed.
pub fn order_conflict(
    orders: &BTreeMap<ServiceName, u16>,
    deps: &BTreeMap<ServiceName, Vec<ServiceName>>,
) -> Option<(ServiceName, ServiceName)> {
    orders.iter().find_map(|(dependent, order)| {
        reachable(dependent, deps)
            .into_iter()
            .find(|dependency| orders.get(dependency).is_some_and(|o| o > order))
            .map(|dependency| (dependent.clone(), dependency))
    })
}

/// Every service that `from` depends on, directly or not.
fn reachable<'a>(
    from: &'a ServiceName,
    deps: &'a BTreeMap<ServiceName, Vec<ServiceName>>,
) -> BTreeSet<ServiceName> {
    let mut seen = BTreeSet::new();
    let mut todo = vec![from];
    while let Some(next) = todo.pop() {
        for dep in deps.get(next).into_iter().flatten() {
            if seen.insert(dep.clone()) {
                todo.push(dep);
            }
        }
    }
    seen
}

/// `SERVICE=N`. The error text never repeats the argument.
pub fn parse_start_order_arg(text: &str) -> Result<(ServiceName, u16), String> {
    let usage = |what: &str| format!("a --start-order value is SERVICE=N: {what}");
    let (service, number) = text
        .split_once('=')
        .ok_or_else(|| usage("there is no `=`"))?;
    let name_ok = !service.is_empty()
        && service
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if !name_ok {
        return Err(usage(
            "the service name is empty or has a character that a name cannot have",
        ));
    }
    let digits = !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit());
    let order = digits
        .then(|| number.parse::<u16>().ok())
        .flatten()
        .ok_or_else(|| usage("N is a whole number from 0 to 65535"))?;
    Ok((ServiceName(service.to_owned()), order))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::{Generation, InstanceKey, ProjectId};
    use crate::instance::{Blocker, Hold, Instance, InstanceState, ReadinessOutcome};
    use crate::testing::{TestResult, expect_err, instance};
    use proptest::prelude::*;
    use std::path::PathBuf;

    fn name(text: &str) -> ServiceName {
        ServiceName(text.into())
    }

    fn key(service: &str, checkout: &str) -> InstanceKey {
        InstanceKey {
            project: ProjectId("app-00000000".into()),
            service: name(service),
            checkout: PathBuf::from(checkout),
            ordinal: 0,
            variant: None,
        }
    }

    fn other(state: InstanceState) -> Instance {
        Instance {
            state,
            readiness: None,
            ..instance(key("api", "/work/app"), Timestamp(1))
        }
    }

    fn me() -> InstanceKey {
        key("web", "/work/app")
    }

    #[test]
    fn the_words_of_a_hold_and_of_missing_dependencies() {
        let none: [&str; 0] = [];
        assert_eq!(waiting_word("starting", &none), "starting");
        assert_eq!(
            waiting_word("restarting", &["api", "db"]),
            "restarting (waiting for api, db)"
        );
        assert_eq!(name_without("web", &none), "web");
        assert_eq!(name_without("web", &["api"]), "web (without api)");
    }

    #[test]
    fn lower_and_higher_orders_block_equal_does_not() {
        let building = other(InstanceState::Starting);
        assert!(blocks(&me(), 2, &building, Some(1)));
        assert!(blocks(&me(), 1, &building, Some(2)));
        assert!(!blocks(&me(), 2, &building, Some(2)));
        assert!(!blocks(&me(), 2, &building, None));
    }

    #[test]
    fn only_a_building_instance_of_the_same_checkout_blocks() -> TestResult {
        assert!(!blocks(&me(), 2, &other(InstanceState::Ready), Some(1)));
        let timed_out = Instance {
            readiness: Some(ReadinessOutcome::TimedOut),
            ..other(InstanceState::Starting)
        };
        assert!(!blocks(&me(), 2, &timed_out, Some(1)));
        let elsewhere = Instance {
            key: key("api", "/work/other"),
            ..other(InstanceState::Starting)
        };
        assert!(!blocks(&me(), 2, &elsewhere, Some(1)));
        let variant = Instance {
            key: key("api", "/work/app").in_variant(Some(crate::ids::VariantName::parse("v1")?)),
            ..other(InstanceState::Starting)
        };
        assert!(blocks(&me(), 2, &variant, Some(1)));
        assert!(blocks(&me(), 2, &other(InstanceState::Restarting), Some(1)));
        let held = Instance {
            hold: Some(Hold {
                waits_for: vec![],
                until: Timestamp(10),
            }),
            ..other(InstanceState::Starting)
        };
        assert!(blocks(&me(), 2, &held, Some(1)));
        let another_project = Instance {
            key: InstanceKey {
                project: ProjectId("other-00000000".into()),
                ..key("api", "/work/app")
            },
            ..other(InstanceState::Starting)
        };
        assert!(!blocks(&me(), 2, &another_project, Some(1)));
        Ok(())
    }

    fn blocker(inst: &Instance) -> Blocker {
        Blocker {
            instance: inst.id.clone(),
            generation: inst.generation.clone(),
            service: inst.key.service.clone(),
        }
    }

    #[test]
    fn a_hold_names_its_services_once_in_name_order() {
        let (api, db) = (other(InstanceState::Starting), key("db", "/work/app"));
        let second = Blocker {
            service: db.service,
            ..blocker(&api)
        };
        let hold = Hold {
            waits_for: vec![second, blocker(&api), blocker(&api)],
            until: Timestamp(5),
        };
        assert_eq!(hold.services(), vec![name("api"), name("db")]);
    }

    #[test]
    fn blocker_is_done_when_gone_replaced_or_settled() {
        let building = other(InstanceState::Starting);
        let wanted = blocker(&building);
        assert!(blocker_done(&wanted, None));
        let replaced = Instance {
            generation: Generation("gen-1".into()),
            ..building.clone()
        };
        assert!(blocker_done(&wanted, Some(&replaced)));
        assert!(!blocker_done(&wanted, Some(&building)));
        let ready = Instance {
            state: InstanceState::Ready,
            ..building.clone()
        };
        assert!(blocker_done(&wanted, Some(&ready)));
        let crashed = Instance {
            state: InstanceState::Crashed,
            ..building
        };
        assert!(blocker_done(&wanted, Some(&crashed)));
    }

    #[test]
    fn hold_until_adds_the_blockers_own_hold() {
        let secs = Duration::from_secs;
        let until = hold_until(
            Timestamp(100_000),
            &[(None, secs(30)), (Some(Timestamp(200_000)), secs(60))],
            secs(5),
        );
        assert_eq!(until, Timestamp(265_000));
    }

    fn orders(pairs: &[(&str, u16)]) -> BTreeMap<ServiceName, u16> {
        pairs.iter().map(|(n, o)| (name(n), *o)).collect()
    }

    fn deps(pairs: &[(&str, &[&str])]) -> BTreeMap<ServiceName, Vec<ServiceName>> {
        pairs
            .iter()
            .map(|(n, d)| (name(n), d.iter().map(|x| name(x)).collect()))
            .collect()
    }

    #[test]
    fn conflict_is_found_through_other_services() {
        let graph = deps(&[("web", &["gateway"]), ("gateway", &["api"])]);
        assert_eq!(
            order_conflict(&orders(&[("web", 1), ("api", 2)]), &graph),
            Some((name("web"), name("api")))
        );
        assert_eq!(
            order_conflict(&orders(&[("web", 2), ("api", 2)]), &graph),
            None
        );
        assert_eq!(
            order_conflict(&orders(&[("web", 2), ("api", 1)]), &graph),
            None
        );
    }

    #[test]
    fn a_cycle_of_dependencies_ends() {
        let graph = deps(&[("web", &["api"]), ("api", &["web"])]);
        assert_eq!(
            order_conflict(&orders(&[("web", 1), ("api", 2)]), &graph),
            Some((name("web"), name("api")))
        );
    }

    #[test]
    fn parse_accepts_name_and_number() -> TestResult {
        assert_eq!(parse_start_order_arg("web=0")?, (name("web"), 0));
        assert_eq!(parse_start_order_arg("api=65535")?, (name("api"), 65535));
        Ok(())
    }

    #[test]
    fn parse_refuses_every_other_shape_without_the_argument() -> TestResult {
        for bad in [
            "web",
            "web=",
            "web=-1",
            "web=+1",
            "web=65536",
            "=1",
            "web=1=2",
            "",
            "=",
            "we b=1",
            "web=secret1",
        ] {
            let text = expect_err(parse_start_order_arg(bad))?;
            assert!(text.contains("--start-order"), "{text}");
            assert!(bad.len() < 3 || !text.contains(bad), "{text} repeats {bad}");
        }
        Ok(())
    }

    proptest! {
        #[test]
        fn parse_never_panics_and_round_trips(
            text in "\\PC{0,24}",
            service in "[A-Za-z0-9_-]{1,12}",
            order: u16,
        ) {
            drop(parse_start_order_arg(&text));
            prop_assert_eq!(
                parse_start_order_arg(&format!("{service}={order}")),
                Ok((ServiceName(service), order))
            );
        }
    }
}
