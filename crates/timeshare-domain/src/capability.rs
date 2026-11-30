use crate::ids::{CapabilityName, InstanceId};
use crate::session::{HolderKind, SessionKey};
use crate::time::Timestamp;
use serde::{Deserialize, Serialize};

/// A capability declared in the project config. A `limit` of 0 is rejected by the config loader.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityDecl {
    pub name: CapabilityName,
    pub limit: u32,
}

/// Whether one instance currently holds a capability.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Grant {
    pub on: bool,
    pub granted_at: Option<Timestamp>,
}

impl Grant {
    /// A capability the instance holds since `at`.
    pub const fn on(at: Timestamp) -> Self {
        Self {
            on: true,
            granted_at: Some(at),
        }
    }

    /// A capability the instance does not hold.
    pub const fn off() -> Self {
        Self {
            on: false,
            granted_at: None,
        }
    }
}

/// One session that holds an instance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HolderView {
    pub session: SessionKey,
    pub kind: HolderKind,
    pub live: bool,
}

/// An instance that holds a capability now, with its holders.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GrantView {
    pub instance: InstanceId,
    pub is_primary: bool,
    pub granted_at: Timestamp,
    pub holders: Vec<HolderView>,
}

/// Whether an instance starting now gets the capability without `--take`.
pub fn auto_grant(decl: &CapabilityDecl, is_primary: bool, current: &[GrantView]) -> bool {
    let limit = decl.limit as usize;
    if is_primary {
        return current.len() < limit;
    }
    let reserved_used = usize::from(current.iter().any(|g| g.is_primary));
    let used_nonreserved = current.len() - reserved_used;
    // Keeps one slot for the primary; this also keeps the total under `limit`.
    used_nonreserved < limit.saturating_sub(1)
}

/// A request to take a capability slot with `--take`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TakeRequest {
    pub requester: InstanceId,
    pub requester_session: SessionKey,
    pub requester_kind: HolderKind,
    pub from: Option<InstanceId>,
    pub force: bool,
}

/// How a take succeeds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TakePlan {
    AlreadyHeld,
    FreeSlot,
    Evict {
        victim: InstanceId,
        action: VictimAction,
    },
}

/// What happens to the instance that loses its slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VictimAction {
    RelaunchWithout,
    Stop,
}

/// Why a take is refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TakeRefusal {
    LimitReached {
        holders: Vec<InstanceId>,
    },
    HumanHeld {
        instance: InstanceId,
    },
    NeedsForce {
        instance: InstanceId,
        others: Vec<SessionKey>,
    },
}

/// Plans how `req` gets a slot: an existing one, a free one, or one taken from another instance.
pub fn plan_take(
    decl: &CapabilityDecl,
    req: &TakeRequest,
    current: &[GrantView],
) -> Result<TakePlan, TakeRefusal> {
    if current.iter().any(|g| g.instance == req.requester) {
        return Ok(TakePlan::AlreadyHeld);
    }
    if current.len() < decl.limit as usize {
        return Ok(TakePlan::FreeSlot);
    }
    let limit_reached = || TakeRefusal::LimitReached {
        holders: current.iter().map(|g| g.instance.clone()).collect(),
    };
    let evict = |g: &GrantView| TakePlan::Evict {
        victim: g.instance.clone(),
        action: if g.holders.iter().any(|h| h.live) {
            VictimAction::RelaunchWithout
        } else {
            VictimAction::Stop
        },
    };

    if let Some(from) = &req.from {
        let victim = current
            .iter()
            .find(|g| &g.instance == from)
            .ok_or_else(limit_reached)?;
        if req.requester_kind == HolderKind::Agent {
            if other_live(victim, req).any(|h| h.kind == HolderKind::Human) {
                return Err(TakeRefusal::HumanHeld {
                    instance: victim.instance.clone(),
                });
            }
            let others: Vec<SessionKey> =
                other_live(victim, req).map(|h| h.session.clone()).collect();
            if !others.is_empty() && !req.force {
                return Err(TakeRefusal::NeedsForce {
                    instance: victim.instance.clone(),
                    others,
                });
            }
        }
        return Ok(evict(victim));
    }

    if let Some(g) = current.iter().find(|g| !g.holders.iter().any(|h| h.live)) {
        return Ok(evict(g));
    }
    let no_other_live = |g: &&GrantView| other_live(g, req).next().is_none();
    if let Some(g) = most_recent(
        current
            .iter()
            .filter(|g| !g.is_primary)
            .filter(no_other_live),
    ) {
        return Ok(evict(g));
    }
    if req.requester_kind == HolderKind::Human {
        let no_other_human =
            |g: &&GrantView| !other_live(g, req).any(|h| h.kind == HolderKind::Human);
        let victim = most_recent(
            current
                .iter()
                .filter(|g| !g.is_primary)
                .filter(no_other_human),
        )
        .or_else(|| {
            most_recent(
                current
                    .iter()
                    .filter(|g| g.is_primary)
                    .filter(no_other_human),
            )
        });
        if let Some(g) = victim {
            return Ok(evict(g));
        }
    }
    Err(limit_reached())
}

fn other_live<'a>(g: &'a GrantView, req: &'a TakeRequest) -> impl Iterator<Item = &'a HolderView> {
    g.holders
        .iter()
        .filter(|h| h.live && h.session != req.requester_session)
}

fn most_recent<'a>(grants: impl Iterator<Item = &'a GrantView>) -> Option<&'a GrantView> {
    grants.max_by_key(|g| g.granted_at)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::SessionId;

    fn decl(limit: u32) -> CapabilityDecl {
        CapabilityDecl {
            name: CapabilityName("oauth".into()),
            limit,
        }
    }

    fn grant(name: &str, is_primary: bool) -> GrantView {
        GrantView {
            instance: InstanceId(name.into()),
            is_primary,
            granted_at: Timestamp(0),
            holders: vec![],
        }
    }

    #[test]
    fn limit1_primary_gets_it() {
        assert!(auto_grant(&decl(1), true, &[]));
    }

    #[test]
    fn limit1_worktree_does_not() {
        assert!(!auto_grant(&decl(1), false, &[]));
    }

    #[test]
    fn limit3_two_worktrees_get_it_third_does_not() {
        let d = decl(3);
        let mut current = vec![];
        assert!(auto_grant(&d, false, &current));
        current.push(grant("w1", false));
        assert!(auto_grant(&d, false, &current));
        current.push(grant("w2", false));
        assert!(!auto_grant(&d, false, &current));
        assert!(auto_grant(&d, true, &current));
    }

    #[test]
    fn primary_off_when_take_used_reserved_slot() {
        assert!(!auto_grant(&decl(1), true, &[grant("w1", false)]));
    }

    #[test]
    fn worktree_gets_it_while_primary_holds_reserved_slot() {
        let current = [grant("p", true)];
        assert!(auto_grant(&decl(2), false, &current));
        assert!(!auto_grant(&decl(1), false, &current));
    }

    fn s(n: u32) -> SessionKey {
        SessionKey::Id(SessionId(format!("s{n}")))
    }

    fn holder(n: u32, kind: HolderKind, live: bool) -> HolderView {
        HolderView {
            session: s(n),
            kind,
            live,
        }
    }

    fn agent(n: u32) -> HolderView {
        holder(n, HolderKind::Agent, true)
    }

    fn human(n: u32) -> HolderView {
        holder(n, HolderKind::Human, true)
    }

    fn held(name: &str, is_primary: bool, at: u64, holders: Vec<HolderView>) -> GrantView {
        GrantView {
            granted_at: Timestamp(at),
            holders,
            ..grant(name, is_primary)
        }
    }

    fn req(kind: HolderKind, from: Option<&str>, force: bool) -> TakeRequest {
        TakeRequest {
            requester: InstanceId("me".into()),
            requester_session: s(1),
            requester_kind: kind,
            from: from.map(|f| InstanceId(f.into())),
            force,
        }
    }

    fn evict(victim: &str, action: VictimAction) -> TakePlan {
        TakePlan::Evict {
            victim: InstanceId(victim.into()),
            action,
        }
    }

    #[test]
    fn already_held() {
        let current = [grant("me", false)];
        let r = req(HolderKind::Agent, None, false);
        assert_eq!(plan_take(&decl(1), &r, &current), Ok(TakePlan::AlreadyHeld));
    }

    #[test]
    fn free_slot_including_reserved() {
        let r = req(HolderKind::Agent, None, false);
        assert_eq!(plan_take(&decl(1), &r, &[]), Ok(TakePlan::FreeSlot));
        let current = [held("a", false, 1, vec![agent(2)])];
        assert_eq!(plan_take(&decl(2), &r, &current), Ok(TakePlan::FreeSlot));
    }

    #[test]
    fn evicts_holderless_first() {
        let current = [
            held("busy", false, 9, vec![agent(2)]),
            held("idle", true, 1, vec![holder(3, HolderKind::Agent, false)]),
        ];
        let r = req(HolderKind::Agent, None, false);
        assert_eq!(
            plan_take(&decl(2), &r, &current),
            Ok(evict("idle", VictimAction::Stop))
        );
    }

    #[test]
    fn evicts_most_recent_nonprimary_without_other_holders() {
        let current = [
            held("p", true, 9, vec![agent(1)]),
            held("old", false, 1, vec![agent(1)]),
            held("new", false, 5, vec![agent(1)]),
            held("busy", false, 7, vec![agent(2)]),
        ];
        let r = req(HolderKind::Agent, None, false);
        assert_eq!(
            plan_take(&decl(4), &r, &current),
            Ok(evict("new", VictimAction::RelaunchWithout))
        );
    }

    #[test]
    fn agent_refused_when_all_held() {
        let current = [
            held("p", true, 1, vec![agent(2)]),
            held("w", false, 2, vec![agent(3)]),
        ];
        let r = req(HolderKind::Agent, None, false);
        assert_eq!(
            plan_take(&decl(2), &r, &current),
            Err(TakeRefusal::LimitReached {
                holders: vec![InstanceId("p".into()), InstanceId("w".into())]
            })
        );
    }

    #[test]
    fn from_human_held_refused_for_agent() {
        let current = [held("w", false, 2, vec![human(3), agent(4)])];
        let r = req(HolderKind::Agent, Some("w"), true);
        assert_eq!(
            plan_take(&decl(1), &r, &current),
            Err(TakeRefusal::HumanHeld {
                instance: InstanceId("w".into())
            })
        );
    }

    #[test]
    fn from_with_other_holders_needs_force() {
        let current = [held("w", false, 2, vec![agent(3), agent(1)])];
        let r = req(HolderKind::Agent, Some("w"), false);
        assert_eq!(
            plan_take(&decl(1), &r, &current),
            Err(TakeRefusal::NeedsForce {
                instance: InstanceId("w".into()),
                others: vec![s(3)]
            })
        );
    }

    #[test]
    fn from_with_force_evicts_relaunch() {
        let current = [held("w", false, 2, vec![agent(3)])];
        let r = req(HolderKind::Agent, Some("w"), true);
        assert_eq!(
            plan_take(&decl(1), &r, &current),
            Ok(evict("w", VictimAction::RelaunchWithout))
        );
    }

    #[test]
    fn human_take_always_wins_over_agents() {
        let current = [
            held("p", true, 1, vec![agent(2)]),
            held("w", false, 2, vec![agent(3)]),
        ];
        let r = req(HolderKind::Human, None, false);
        assert_eq!(
            plan_take(&decl(2), &r, &current),
            Ok(evict("w", VictimAction::RelaunchWithout))
        );
        let only_primary = [held("p", true, 1, vec![agent(2)])];
        assert_eq!(
            plan_take(&decl(1), &r, &only_primary),
            Ok(evict("p", VictimAction::RelaunchWithout))
        );
    }

    #[test]
    fn human_take_never_evicts_other_human_unless_named() {
        let current = [
            held("p", true, 1, vec![human(2)]),
            held("w", false, 2, vec![human(3)]),
        ];
        let r = req(HolderKind::Human, None, false);
        assert_eq!(
            plan_take(&decl(2), &r, &current),
            Err(TakeRefusal::LimitReached {
                holders: vec![InstanceId("p".into()), InstanceId("w".into())]
            })
        );
        let named = req(HolderKind::Human, Some("w"), false);
        assert_eq!(
            plan_take(&decl(2), &named, &current),
            Ok(evict("w", VictimAction::RelaunchWithout))
        );
    }

    #[test]
    fn victim_without_holders_is_stopped() {
        let current = [held("w", false, 2, vec![])];
        let r = req(HolderKind::Agent, Some("w"), false);
        assert_eq!(
            plan_take(&decl(1), &r, &current),
            Ok(evict("w", VictimAction::Stop))
        );
    }

    #[test]
    fn from_instance_not_holding_is_limit_reached() {
        let current = [held("w", false, 2, vec![agent(3)])];
        let r = req(HolderKind::Agent, Some("zzz"), true);
        assert_eq!(
            plan_take(&decl(1), &r, &current),
            Err(TakeRefusal::LimitReached {
                holders: vec![InstanceId("w".into())]
            })
        );
    }

    #[test]
    fn human_rule3_prefers_nonprimary_even_if_primary_more_recent() {
        let current = [
            held("p", true, 9, vec![agent(2)]),
            held("w", false, 1, vec![agent(3)]),
        ];
        let r = req(HolderKind::Human, None, false);
        assert_eq!(
            plan_take(&decl(2), &r, &current),
            Ok(evict("w", VictimAction::RelaunchWithout))
        );
    }

    #[test]
    fn human_rule3_skips_other_human_held_picks_agent_held_primary() {
        let current = [
            held("p", true, 1, vec![agent(2)]),
            held("w", false, 9, vec![human(3)]),
        ];
        let r = req(HolderKind::Human, None, false);
        assert_eq!(
            plan_take(&decl(2), &r, &current),
            Ok(evict("p", VictimAction::RelaunchWithout))
        );
    }

    #[test]
    fn agent_from_ignores_nonlive_human_holder() {
        let current = [held(
            "w",
            false,
            2,
            vec![holder(3, HolderKind::Human, false)],
        )];
        let r = req(HolderKind::Agent, Some("w"), false);
        assert_eq!(
            plan_take(&decl(1), &r, &current),
            Ok(evict("w", VictimAction::Stop))
        );
    }

    #[test]
    fn agent_from_nonlive_other_holder_needs_no_force() {
        let current = [held(
            "w",
            false,
            2,
            vec![holder(3, HolderKind::Agent, false), agent(1)],
        )];
        let r = req(HolderKind::Agent, Some("w"), false);
        assert_eq!(
            plan_take(&decl(1), &r, &current),
            Ok(evict("w", VictimAction::RelaunchWithout))
        );
    }

    #[test]
    fn limit2_keeps_the_last_slot_for_the_primary() {
        let d = decl(2);
        assert!(auto_grant(&d, false, &[]));
        assert!(!auto_grant(&d, false, &[grant("w1", false)]));
        assert!(auto_grant(&d, true, &[grant("w1", false)]));
    }
}

#[cfg(test)]
mod properties {
    use super::*;
    use proptest::prelude::*;

    fn grants(count: usize, primary_first: bool) -> Vec<GrantView> {
        (0..count)
            .map(|n| GrantView {
                instance: InstanceId(format!("i{n}")),
                is_primary: primary_first && n == 0,
                granted_at: Timestamp(0),
                holders: vec![],
            })
            .collect()
    }

    proptest! {
        #[test]
        fn a_secondary_never_takes_the_reserved_slot(limit in 1u32..8, held in 0usize..10) {
            let decl = CapabilityDecl { name: CapabilityName("c".into()), limit };
            let granted = auto_grant(&decl, false, &grants(held, false));
            prop_assert_eq!(granted, held + 1 < limit as usize);
        }

        #[test]
        fn a_primary_gets_a_slot_whenever_one_is_free(limit in 1u32..8, held in 0usize..10) {
            let decl = CapabilityDecl { name: CapabilityName("c".into()), limit };
            let granted = auto_grant(&decl, true, &grants(held, false));
            prop_assert_eq!(granted, held < limit as usize);
        }

        #[test]
        fn the_grant_never_exceeds_the_limit(
            limit in 1u32..8,
            held in 0usize..10,
            primary_held in any::<bool>(),
            is_primary in any::<bool>(),
        ) {
            let decl = CapabilityDecl { name: CapabilityName("c".into()), limit };
            let current = grants(held, primary_held && held > 0);
            if auto_grant(&decl, is_primary, &current) {
                prop_assert!(current.len() < limit as usize);
            }
        }
    }
}
