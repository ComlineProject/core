//! Where a compiled schema came from: the package itself, a named
//! dependency, or `std` (core#315, the proposal's "provenance, not names").
//!
//! A dependency's schemas are brought in under the name the package gives the
//! dependency (`shared_types::foo`), and `std`'s under `std`, so the first
//! segment of a namespace says where a schema came from only while no schema
//! of the package is spelled like a dependency's. The shadowing guard
//! (core#256) is what has made that true. Provenance is the fact itself, so
//! nothing downstream has to read the spelling to tell the packages apart.
//!
//! This is worked out, not stored: the format-3 IR records nothing of it. It
//! is set where a package is compiled (a dependency's schemas are stamped
//! when they are brought in), and worked out once, by [`Provenance::of_namespace`],
//! for a stored version, whose `dep_<name>` entries are what it kept of the
//! dependencies (`compat::StoredProvenance`).

use std::collections::BTreeSet;

/// The name `std`'s schemas are namespaced under.
pub const STD: &str = "std";

/// Which package a compiled schema belongs to.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Provenance {
    /// The package being compiled.
    #[default]
    Own,
    /// A dependency, by the name the package gives it.
    Dependency(String),
    /// The standard library.
    Std,
}

impl Provenance {
    /// The package a schema of namespace `namespace` (`::`-joined, as the
    /// frozen IR has it) comes from, under the rule every version stored so
    /// far is read by: `std`, or one of `dependencies`, as the first of at
    /// least two segments. Exact for any version built since the shadowing
    /// guard (core#256).
    pub fn of_namespace(namespace: &str, dependencies: &BTreeSet<String>) -> Self {
        match namespace.split_once("::") {
            Some((STD, _)) => Provenance::Std,
            Some((first, _)) if dependencies.contains(first) => {
                Provenance::Dependency(first.to_string())
            }
            _ => Provenance::Own,
        }
    }

    /// The name of the package that isn't the package's own: a dependency's
    /// name, or `std`.
    pub fn package(&self) -> Option<&str> {
        match self {
            Provenance::Own => None,
            Provenance::Dependency(name) => Some(name),
            Provenance::Std => Some(STD),
        }
    }

    /// Whether the schema is another package's, a dependency's or `std`'s.
    pub fn is_other_package(&self) -> bool {
        !matches!(self, Provenance::Own)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dependencies(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|n| n.to_string()).collect()
    }

    #[test]
    fn a_namespace_is_a_dependencys_or_stds_by_its_first_of_two_segments() {
        let deps = dependencies(&["greeting"]);
        assert_eq!(
            Provenance::of_namespace("greeting::hello", &deps),
            Provenance::Dependency("greeting".into())
        );
        assert_eq!(
            Provenance::of_namespace("greeting::a::b", &deps),
            Provenance::Dependency("greeting".into())
        );
        assert_eq!(
            Provenance::of_namespace("std::http", &deps),
            Provenance::Std
        );
        assert_eq!(Provenance::of_namespace("api", &deps), Provenance::Own);
        assert_eq!(Provenance::of_namespace("api::v1", &deps), Provenance::Own);
    }

    #[test]
    fn a_namespace_of_one_segment_is_the_packages_own() {
        let deps = dependencies(&["greeting"]);
        assert_eq!(Provenance::of_namespace("greeting", &deps), Provenance::Own);
        assert_eq!(Provenance::of_namespace("std", &deps), Provenance::Own);
    }

    #[test]
    fn the_package_is_the_name_of_what_is_not_the_packages_own() {
        assert_eq!(Provenance::Own.package(), None);
        assert_eq!(
            Provenance::Dependency("greeting".into()).package(),
            Some("greeting")
        );
        assert_eq!(Provenance::Std.package(), Some("std"));
        assert!(!Provenance::Own.is_other_package());
        assert!(Provenance::Std.is_other_package());
    }
}
