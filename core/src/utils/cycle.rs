//! Cycles among named things that lead to one another: aliases, schemas.

use std::collections::{BTreeMap, BTreeSet, HashSet};

/// What each name leads to.
pub type Leads = BTreeMap<String, BTreeSet<String>>;

/// The first cycle in `leads`: its names in order, the one it comes back to
/// both first and last. The same one each time, wherever it is found from.
pub fn find_cycle(leads: &Leads) -> Option<Vec<String>> {
    let mut seen = HashSet::new();
    for start in leads.keys() {
        // The names from `start` to the one looked at, each with those it
        // leads to that are still to be looked at.
        let mut path = vec![];
        let mut next = Some(start);
        while let Some(name) = next {
            if seen.insert(name) {
                path.push((name, leads.get(name).into_iter().flatten()));
            } else if let Some(at) = path.iter().position(|(on, _)| *on == name) {
                return Some(path[at..].iter().map(|(on, _)| *on).chain([name]).cloned().collect());
            }
            next = None;
            while let Some((_, left)) = path.last_mut() {
                next = left.next();
                if next.is_some() {
                    break;
                }
                path.pop();
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cycle(leads: &[(&str, &[&str])]) -> Option<String> {
        let named = |names: &[&str]| names.iter().map(|name| name.to_string()).collect();
        find_cycle(&leads.iter().map(|(from, to)| (from.to_string(), named(to))).collect()).map(|names| names.join(" "))
    }

    #[test]
    fn the_names_on_a_cycle_are_told_and_those_that_only_lead_to_it_are_not() {
        assert_eq!(cycle(&[("a", &["a"])]).as_deref(), Some("a a"));
        assert_eq!(cycle(&[("b", &["a"]), ("a", &["b"])]).as_deref(), Some("a b a"));
        assert_eq!(cycle(&[("a", &["b"]), ("b", &["c", "d"]), ("d", &["b"])]).as_deref(), Some("b d b"));
    }

    #[test]
    fn two_ways_to_one_name_are_no_cycle() {
        assert_eq!(cycle(&[("a", &["b", "c"]), ("b", &["d"]), ("c", &["b", "d"]), ("d", &[])]), None);
    }

    /// It takes no stack for each name on the way.
    #[test]
    fn a_long_way_round_is_found() {
        let mut leads: Leads = (0..50_000).map(|n| (format!("{n:05}"), [format!("{:05}", n + 1)].into())).collect();
        assert_eq!(find_cycle(&leads), None);
        leads.insert("50000".into(), ["00000".into()].into());
        assert_eq!(find_cycle(&leads).unwrap().len(), 50_002);
    }
}
