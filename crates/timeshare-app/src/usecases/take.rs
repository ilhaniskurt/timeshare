//! The capability takes that `up` and `restart` share.

use timeshare_domain::ids::{CapabilityName, InstanceId};

/// The `--take` word for every capability the service lists.
const ALL: &str = "all";

/// Which capability slots the caller asks for, and from whom.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Take {
    /// `all` was given: every capability the service lists.
    pub all: bool,
    /// The capabilities given by name, in the given order.
    pub named: Vec<CapabilityName>,
    pub from: Option<InstanceId>,
    pub force: bool,
}

impl Take {
    /// Reads the `--take` words: capability names, or `all`.
    pub fn parse(words: &[String], from: Option<InstanceId>, force: bool) -> Self {
        Self {
            all: words.iter().any(|w| w == ALL),
            named: words
                .iter()
                .filter(|w| *w != ALL)
                .map(|w| CapabilityName(w.clone()))
                .collect(),
            from,
            force,
        }
    }

    /// Whether no capability is asked for.
    pub const fn is_empty(&self) -> bool {
        !self.all && self.named.is_empty()
    }

    /// Whether `cap` is asked for.
    pub fn wants(&self, cap: &CapabilityName) -> bool {
        self.all || self.named.contains(cap)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn words(list: &[&str]) -> Vec<String> {
        list.iter().map(|w| (*w).to_owned()).collect()
    }

    #[test]
    fn all_is_a_flag_and_the_names_keep_their_order() {
        let take = Take::parse(&words(&["ship", "all", "pay"]), None, true);

        assert!(take.all && take.force);
        let named: Vec<&str> = take.named.iter().map(|c| c.0.as_str()).collect();
        assert_eq!(named, ["ship", "pay"]);
        assert!(take.wants(&CapabilityName("other".into())));
    }

    #[test]
    fn no_word_asks_for_nothing() {
        let take = Take::parse(&[], None, false);

        assert!(take.is_empty());
        assert!(!take.wants(&CapabilityName("pay".into())));
        assert_eq!(take, Take::default());
    }

    proptest! {
        #[test]
        fn every_word_is_all_or_a_wanted_name(list in prop::collection::vec("[a-z]{0,4}|all", 0..6)) {
            let take = Take::parse(&list, None, false);

            prop_assert_eq!(take.all, list.iter().any(|w| w == "all"));
            prop_assert_eq!(take.is_empty(), list.is_empty());
            prop_assert_eq!(take.named.len(), list.iter().filter(|w| *w != "all").count());
            for word in &list {
                prop_assert!(take.wants(&CapabilityName(word.clone())));
            }
        }
    }
}
