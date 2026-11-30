use std::collections::BTreeSet;
use std::ops::RangeInclusive;

/// What a new instance wants from port selection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PortRequest {
    pub preferred: Option<u16>,
    pub is_primary: bool,
    pub range: RangeInclusive<u16>,
}

/// Picks a port: the preferred one for a primary instance, else the lowest usable port in range.
///
/// A port is usable when it is not in `taken`, not in `bad` and `bindable` accepts it.
/// `bindable` is only called for ports that pass the first two checks.
pub fn choose_port(
    request: &PortRequest,
    taken: &BTreeSet<u16>,
    bad: &BTreeSet<u16>,
    mut bindable: impl FnMut(u16) -> bool,
) -> Option<u16> {
    let mut usable = |p: u16| !taken.contains(&p) && !bad.contains(&p) && bindable(p);
    if let (true, Some(p)) = (request.is_primary, request.preferred)
        && usable(p)
    {
        return Some(p);
    }
    request.range.clone().find(|&p| usable(p))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(preferred: Option<u16>, is_primary: bool) -> PortRequest {
        PortRequest {
            preferred,
            is_primary,
            range: 20000..=20005,
        }
    }

    fn set(ports: &[u16]) -> BTreeSet<u16> {
        ports.iter().copied().collect()
    }

    #[test]
    fn primary_gets_preferred_when_free_and_bindable() {
        let port = choose_port(&request(Some(3000), true), &set(&[]), &set(&[]), |_| true);
        assert_eq!(port, Some(3000));
    }

    #[test]
    fn primary_falls_back_to_range_when_preferred_taken() {
        let port = choose_port(&request(Some(3000), true), &set(&[3000]), &set(&[]), |_| {
            true
        });
        assert_eq!(port, Some(20000));
    }

    #[test]
    fn non_primary_never_gets_preferred() {
        let port = choose_port(&request(Some(3000), false), &set(&[]), &set(&[]), |_| true);
        assert_eq!(port, Some(20000));
    }

    #[test]
    fn skips_taken_bad_and_unbindable() {
        let mut probed = Vec::new();
        let port = choose_port(&request(None, false), &set(&[20000]), &set(&[20001]), |p| {
            probed.push(p);
            p != 20002
        });
        assert_eq!(port, Some(20003));
        assert_eq!(probed, vec![20002, 20003]);
    }

    #[test]
    fn lowest_free_in_range_first() {
        let port = choose_port(&request(None, false), &set(&[20001]), &set(&[]), |_| true);
        assert_eq!(port, Some(20000));
    }

    #[test]
    fn none_when_range_exhausted() {
        let port = choose_port(&request(None, true), &set(&[]), &set(&[]), |_| false);
        assert_eq!(port, None);
    }
}
