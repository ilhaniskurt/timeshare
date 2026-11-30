use crate::ids::InstanceId;
use crate::time::Timestamp;

/// Which limit refused a start: the per-service one or the global `max_instances`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CapacityScope {
    Service,
    Global,
}

/// One running instance as seen by the `max_instances` rule.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapacityView {
    pub instance: InstanceId,
    pub live_holders: usize,
    pub lingering_since: Option<Timestamp>,
}

/// Every running instance, none of which may be evicted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapacityRefusal {
    pub scope: CapacityScope,
    pub instances: Vec<InstanceId>,
}

/// Picks the instances to evict so that `starts` new ones fit under `max`.
///
/// Instances with a live holder are never chosen. Lingering instances go first,
/// oldest linger first, then the other holderless ones in input order. A refusal
/// carries `scope`, the limit that `max` is.
pub fn plan_capacity(
    max: Option<u32>,
    running: &[CapacityView],
    starts: u32,
    scope: CapacityScope,
) -> Result<Vec<InstanceId>, CapacityRefusal> {
    let Some(max) = max else {
        return Ok(vec![]);
    };
    let wanted = running.len().saturating_add(starts as usize);
    let needed = wanted.saturating_sub(max as usize);

    let mut lingering: Vec<&CapacityView> = running
        .iter()
        .filter(|v| v.live_holders == 0 && v.lingering_since.is_some())
        .collect();
    lingering.sort_by_key(|v| v.lingering_since);
    let idle = running
        .iter()
        .filter(|v| v.live_holders == 0 && v.lingering_since.is_none());

    let victims: Vec<InstanceId> = lingering
        .into_iter()
        .chain(idle)
        .take(needed)
        .map(|v| v.instance.clone())
        .collect();
    if victims.len() < needed {
        return Err(CapacityRefusal {
            scope,
            instances: running.iter().map(|v| v.instance.clone()).collect(),
        });
    }
    Ok(victims)
}

#[cfg(test)]
mod tests {
    use super::CapacityScope::{Global, Service};
    use super::*;
    use crate::testing::{TestResult, expect_err};

    fn id(s: &str) -> InstanceId {
        InstanceId(s.into())
    }

    fn view(name: &str, live_holders: usize, lingering_since: Option<u64>) -> CapacityView {
        CapacityView {
            instance: id(name),
            live_holders,
            lingering_since: lingering_since.map(Timestamp),
        }
    }

    #[test]
    fn no_limit_allows_all() {
        let running = [view("a", 1, None), view("b", 1, None)];
        assert_eq!(plan_capacity(None, &running, 5, Service), Ok(vec![]));
    }

    #[test]
    fn under_limit_ok_no_evictions() {
        let running = [view("a", 1, None)];
        assert_eq!(plan_capacity(Some(2), &running, 1, Service), Ok(vec![]));
    }

    #[test]
    fn at_limit_evicts_oldest_holderless_lingering() {
        let running = [
            view("held", 1, None),
            view("newer", 0, Some(200)),
            view("older", 0, Some(100)),
        ];
        assert_eq!(
            plan_capacity(Some(3), &running, 1, Service),
            Ok(vec![id("older")])
        );
    }

    #[test]
    fn holderless_not_lingering_also_evictable_after_lingering_ones() {
        let running = [
            view("idle", 0, None),
            view("lingering", 0, Some(100)),
            view("held", 1, None),
        ];
        assert_eq!(
            plan_capacity(Some(3), &running, 1, Service),
            Ok(vec![id("lingering")])
        );
        assert_eq!(
            plan_capacity(Some(2), &running, 1, Service),
            Ok(vec![id("lingering"), id("idle")])
        );
    }

    #[test]
    fn all_held_refuses_with_list() {
        let running = [view("a", 1, None), view("b", 2, None)];
        assert_eq!(
            plan_capacity(Some(2), &running, 1, Service),
            Err(CapacityRefusal {
                scope: Service,
                instances: vec![id("a"), id("b")]
            })
        );
    }

    #[test]
    fn never_evicts_held_even_if_lingering_since_is_set() {
        let running = [view("held", 1, Some(1)), view("free", 0, None)];
        assert_eq!(
            plan_capacity(Some(2), &running, 1, Service),
            Ok(vec![id("free")])
        );
        assert_eq!(
            plan_capacity(Some(2), &running, 2, Service),
            Err(CapacityRefusal {
                scope: Service,
                instances: vec![id("held"), id("free")]
            })
        );
    }

    #[test]
    fn two_starts_need_two_evictions() {
        let running = [
            view("a", 0, Some(300)),
            view("b", 0, Some(100)),
            view("c", 1, None),
        ];
        assert_eq!(
            plan_capacity(Some(3), &running, 2, Service),
            Ok(vec![id("b"), id("a")])
        );
    }

    #[test]
    fn refusal_carries_the_scope() -> TestResult {
        let running = [view("a", 1, None)];
        let refusal = expect_err(plan_capacity(Some(1), &running, 1, Global))?;
        assert_eq!(refusal.scope, Global);
        Ok(())
    }
}
