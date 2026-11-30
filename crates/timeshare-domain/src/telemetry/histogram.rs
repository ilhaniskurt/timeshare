use serde::{Deserialize, Serialize};

const MAX_BUCKET: usize = 31;

/// Power-of-two histogram: bucket `i >= 1` holds values in `[2^i, 2^(i+1))`,
/// bucket 0 holds 0 and 1, and the last bucket (31) holds everything above.
///
/// `buckets` never has trailing zeros.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Histogram {
    pub buckets: Vec<u64>,
    pub count: u64,
    pub sum: u64,
}

fn bucket_of(v: u64) -> usize {
    if v <= 1 {
        0
    } else {
        (63 - v.leading_zeros() as usize).min(MAX_BUCKET)
    }
}

impl Histogram {
    /// Adds one observation.
    pub fn record(&mut self, v: u64) {
        let i = bucket_of(v);
        if self.buckets.len() <= i {
            self.buckets.resize(i + 1, 0);
        }
        self.buckets[i] = self.buckets[i].saturating_add(1);
        self.count = self.count.saturating_add(1);
        self.sum = self.sum.saturating_add(v);
    }

    /// Adds all observations of `o`.
    pub fn merge(&mut self, o: &Self) {
        if self.buckets.len() < o.buckets.len() {
            self.buckets.resize(o.buckets.len(), 0);
        }
        for (mine, theirs) in self.buckets.iter_mut().zip(&o.buckets) {
            *mine = mine.saturating_add(*theirs);
        }
        self.count = self.count.saturating_add(o.count);
        self.sum = self.sum.saturating_add(o.sum);
    }

    /// Upper bound of the bucket holding the `q`-th value (`0.0..=1.0`); `None` when empty.
    pub fn quantile(&self, q: f64) -> Option<u64> {
        if self.count == 0 {
            return None;
        }
        #[expect(
            clippy::cast_precision_loss,
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "the product is in 0.0..=count, so it is not negative and fits u64; a count above 2^52 only moves the rank by a few places"
        )]
        let rank = ((q.clamp(0.0, 1.0) * self.count as f64).ceil() as u64).max(1);
        let mut seen = 0u64;
        for (i, n) in self.buckets.iter().enumerate() {
            seen = seen.saturating_add(*n);
            if seen >= rank {
                return Some(upper_bound(i));
            }
        }
        // Counts and buckets disagree (foreign file): the top bucket is the best bound.
        Some(upper_bound(self.buckets.len().saturating_sub(1)))
    }
}

fn upper_bound(bucket: usize) -> u64 {
    u32::try_from(bucket + 1)
        .ok()
        .and_then(|shift| 1u64.checked_shl(shift))
        .map_or(u64::MAX, |b| b - 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestResult;

    #[test]
    fn histogram_buckets_and_quantile() {
        let mut h = Histogram::default();
        for v in [0, 1, 3, 1000] {
            h.record(v);
        }
        assert_eq!(h.buckets[0], 2);
        assert_eq!(h.buckets[1], 1);
        assert_eq!(h.buckets[9], 1);
        assert_eq!(h.buckets.len(), 10);
        assert_eq!(h.count, 4);
        assert_eq!(h.sum, 1004);
        assert_eq!(h.quantile(0.5), Some(1));
        assert_eq!(h.quantile(1.0), Some(1023));
        assert_eq!(Histogram::default().quantile(0.5), None);

        let mut big = Histogram::default();
        big.record(u64::MAX);
        assert_eq!(big.buckets.len(), 32);
        assert_eq!(big.buckets[31], 1);
    }

    #[test]
    fn histogram_serializes_without_trailing_zeros() -> TestResult {
        let mut h = Histogram::default();
        h.record(3);
        let json = serde_json::to_value(&h)?;
        assert_eq!(json["buckets"], serde_json::json!([0, 1]));
        Ok(())
    }

    #[test]
    fn histogram_merge_adds_buckets() {
        let mut a = Histogram::default();
        a.record(1);
        let mut b = Histogram::default();
        b.record(1000);
        a.merge(&b);
        assert_eq!((a.count, a.sum, a.buckets.len()), (2, 1001, 10));
        assert_eq!(a.buckets[0], 1);
        assert_eq!(a.buckets[9], 1);
    }
}

#[cfg(test)]
mod properties {
    use super::*;
    use proptest::prelude::*;

    fn recorded(values: &[u64]) -> Histogram {
        let mut h = Histogram::default();
        for v in values {
            h.record(*v);
        }
        h
    }

    fn small_values() -> impl Strategy<Value = Vec<u64>> {
        prop::collection::vec(0u64..1_000_000, 0..50)
    }

    proptest! {
        #[test]
        fn totals_agree_with_the_observations(values in small_values()) {
            let h = recorded(&values);
            prop_assert_eq!(h.count, values.len() as u64);
            prop_assert_eq!(h.sum, values.iter().sum::<u64>());
            prop_assert_eq!(h.buckets.iter().sum::<u64>(), h.count);
            prop_assert_ne!(h.buckets.last(), Some(&0), "no trailing zeros");
        }

        #[test]
        fn any_value_fits_the_buckets_and_the_sum_saturates(
            values in prop::collection::vec(any::<u64>(), 0..20),
        ) {
            let h = recorded(&values);
            prop_assert!(h.buckets.len() <= MAX_BUCKET + 1);
            let expected = values.iter().fold(0u64, |acc, v| acc.saturating_add(*v));
            prop_assert_eq!(h.sum, expected);
        }

        #[test]
        fn a_value_lies_inside_its_bucket(v in any::<u64>()) {
            let i = bucket_of(v);
            let lower = if i == 0 { 0 } else { 1u64 << i };
            prop_assert!(v >= lower);
            if i < MAX_BUCKET {
                prop_assert!(v <= upper_bound(i));
            }
        }

        #[test]
        fn merging_equals_recording_everything(a in small_values(), b in small_values()) {
            let mut merged = recorded(&a);
            merged.merge(&recorded(&b));
            let all: Vec<u64> = a.iter().chain(&b).copied().collect();
            prop_assert_eq!(merged, recorded(&all));
        }

        #[test]
        fn merge_is_commutative_and_empty_is_neutral(a in small_values(), b in small_values()) {
            let (ha, hb) = (recorded(&a), recorded(&b));
            let mut ab = ha.clone();
            ab.merge(&hb);
            let mut ba = hb;
            ba.merge(&ha);
            prop_assert_eq!(&ab, &ba);

            let mut with_empty = ha.clone();
            with_empty.merge(&Histogram::default());
            prop_assert_eq!(with_empty, ha);
        }

        #[test]
        fn quantiles_are_bounded_and_monotonic(
            values in small_values(),
            q1 in 0.0f64..=1.0,
            q2 in 0.0f64..=1.0,
        ) {
            let h = recorded(&values);
            let (low, high) = if q1 <= q2 { (q1, q2) } else { (q2, q1) };
            if let (Some(min), Some(max)) = (values.iter().min(), values.iter().max()) {
                prop_assert!(h.quantile(low) <= h.quantile(high));
                prop_assert_eq!(h.quantile(0.0), Some(upper_bound(bucket_of(*min))));
                prop_assert_eq!(h.quantile(1.0), Some(upper_bound(bucket_of(*max))));
            } else {
                prop_assert_eq!(h.quantile(low), None);
            }
        }

        #[test]
        fn json_round_trip_keeps_the_histogram(values in small_values()) {
            let h = recorded(&values);
            let json = serde_json::to_string(&h).map_err(|e| TestCaseError::fail(e.to_string()))?;
            let back: Histogram = serde_json::from_str(&json).map_err(|e| TestCaseError::fail(e.to_string()))?;
            prop_assert_eq!(back, h);
        }
    }
}
