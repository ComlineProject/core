//! Chains as text (core#314): what a diagnostic's note, a warning's summary
//! and `comline inspect` say of one. Display only: nothing here decides what
//! a build passes or refuses.
//!
//! ```text
//! `Orders` gives up `bounded_size` through 1 chain, from `Orders.send(o)`:
//!     c::api::Order.blob    `c`: NOT acknowledged
//!   → b::api::Upload.data   `b`: not asked; marker on field `data` of `Upload`: "…"
//!   → a::api::Blob          `a` (origin): `u8[]` has no maximum; type `Blob`: "…"
//! ```
//!
//! A package a chain names is shown as its dependant names it, with a short id
//! suffix only where two of them collide ([`PackageRef::label`]). The package
//! being built, which a build's own chains don't name yet
//! ([`PackageRef::own`]), is `own`.

use std::collections::HashSet;

use comline_catalog::Scope;

use super::{Chain, ChainCause, Hop, PackageLink, PackageRef};
use crate::schema::ir::unverified::Acknowledgement;

/// The most chains shown in text; the rest are counted ("and N more").
/// `--json` and the documentation model keep all of them.
pub const MAX_SHOWN: usize = 8;

/// The package names a chain uses for two different packages.
fn ambiguous(chain: &Chain) -> HashSet<String> {
    let mut seen: Vec<&PackageRef> = vec![];
    let all = chain
        .links
        .iter()
        .map(|link| &link.package)
        .chain(chain.hops.iter().map(|hop| &hop.package));
    for package in all {
        if !seen.contains(&package) {
            seen.push(package);
        }
    }
    let mut out = HashSet::new();
    for (index, package) in seen.iter().enumerate() {
        if seen[index + 1..]
            .iter()
            .any(|other| other.name == package.name)
        {
            out.insert(package.name.clone());
        }
    }
    out
}

/// A package as the chain names it: `own` for the package being built where
/// the chain doesn't name it yet.
fn package_label(package: &PackageRef, own: &str, ambiguous: &HashSet<String>) -> String {
    if package.is_own() {
        own.to_string()
    } else {
        package.label(ambiguous.contains(&package.name))
    }
}

fn hop_text(hop: &Hop, own: &str, ambiguous: &HashSet<String>) -> String {
    let mut out = String::new();
    let package = package_label(&hop.package, own, ambiguous);
    if !package.is_empty() {
        out.push_str(&package);
        out.push_str("::");
    }
    if !hop.namespace.is_empty() {
        out.push_str(&hop.namespace);
        out.push_str("::");
    }
    out.push_str(&hop.ty);
    if let Some(member) = &hop.member {
        out.push('.');
        out.push_str(member);
    }
    out
}

/// The hops of a chain, each in the full namespace (`c::api::Order.blob`).
pub fn hops(chain: &Chain, own: &str) -> Vec<String> {
    let ambiguous = ambiguous(chain);
    chain
        .hops
        .iter()
        .map(|hop| hop_text(hop, own, &ambiguous))
        .collect()
}

/// A package on a chain, by name, as it is shown there.
pub fn package(chain: &Chain, package: &PackageRef, own: &str) -> String {
    package_label(package, own, &ambiguous(chain))
}

/// Where a chain ends, in words.
pub fn cause(cause: &ChainCause) -> String {
    match cause {
        ChainCause::Unbounded { ty } => format!("`{ty}` has no maximum"),
        ChainCause::NoDepthLimit { ty } => {
            format!("`{ty}` can contain itself, with no depth limit")
        }
        ChainCause::Encoding {
            name, declared_in, ..
        } => match declared_in {
            Some(package) if !package.is_own() => {
                format!(
                    "encoding `{name}` (declared in `{}`) ships no conformance vectors",
                    package.name
                )
            }
            _ => format!("encoding `{name}` ships no conformance vectors"),
        },
        ChainCause::PackageSetting { key, value } => {
            format!("the package setting `{key} = \"{value}\"`")
        }
        ChainCause::ProtocolSetting { annotation, value } => {
            format!("the protocol's `{annotation} = \"{value}\"`")
        }
        ChainCause::Unseen { package, why } => match package {
            Some(package) if !package.is_own() => {
                format!(
                    "a part of the chain in `{}` can't be seen: {why}",
                    package.name
                )
            }
            _ => format!("a part of the chain can't be seen: {why}"),
        },
    }
}

/// A cause's kind as the specification names it, and its type for a value
/// without a maximum or a depth.
pub fn cause_kind(cause: &ChainCause) -> (&'static str, Option<&str>) {
    match cause {
        ChainCause::Unbounded { ty } => ("unbounded", Some(ty.as_str())),
        ChainCause::NoDepthLimit { ty } => ("unbounded_depth", Some(ty.as_str())),
        ChainCause::Encoding { .. } => ("encoding", None),
        ChainCause::PackageSetting { .. } => ("package_setting", None),
        ChainCause::ProtocolSetting { .. } => ("protocol_setting", None),
        ChainCause::Unseen { .. } => ("unseen", None),
    }
}

/// Where a marker sits, in words: `field `data` of `Upload``.
pub fn marker_site(ack: &Acknowledgement) -> String {
    match ack.scope {
        Scope::Package => "the package's `unverified`".to_string(),
        Scope::Protocol => format!("protocol `{}`", ack.path),
        Scope::Function => format!("function `{}`", ack.path),
        Scope::Argument => match ack.path.split_once('(') {
            Some((function, rest)) => {
                format!("argument `{}` of `{function}`", rest.trim_end_matches(')'))
            }
            None => format!("argument `{}`", ack.path),
        },
        Scope::Field => match ack.path.rsplit_once('.') {
            Some((ty, field)) => format!("field `{field}` of `{ty}`"),
            None => format!("field `{}`", ack.path),
        },
        Scope::Type => format!("type `{}`", ack.path),
    }
}

fn markers(acks: &[Acknowledgement]) -> String {
    acks.iter()
        .map(|ack| format!("{}: \"{}\"", marker_site(ack), ack.reason))
        .collect::<Vec<_>>()
        .join("; ")
}

/// What one package says about a chain.
fn state(chain: &Chain, link: &PackageLink, own: &str) -> String {
    let name = format!("`{}`", package(chain, &link.package, own));
    let acks = markers(&link.acknowledged_by);
    if link.origin {
        let head = format!("{name} (origin): {}", cause(&chain.cause));
        return match (link.asked, acks.is_empty()) {
            (true, true) => format!("{head}; NOT acknowledged"),
            (true, false) => format!("{head}; acknowledged by {acks}"),
            (false, true) => head,
            (false, false) => format!("{head}; {acks}"),
        };
    }
    match (link.asked, acks.is_empty()) {
        (true, true) => format!("{name}: NOT acknowledged"),
        (true, false) => format!("{name}: acknowledged by {acks}"),
        (false, true) => format!("{name}: not asked"),
        (false, false) => format!("{name}: not asked; marker on {acks}"),
    }
}

/// The width of the widest hop of the chains shown, so that the package
/// states of every chain of a note start in the one column.
fn hop_width(chains: &[&Chain], own: &str) -> usize {
    chains
        .iter()
        .take(MAX_SHOWN)
        .flat_map(|chain| hops(chain, own))
        .map(|text| text.chars().count())
        .max()
        .unwrap_or(0)
}

/// One line for each hop of the chain, with the state of each package on the
/// last hop of its own, in the column `width` wide. The first line is padded
/// to start where the hops after its arrow do.
fn chain_lines(chain: &Chain, own: &str, width: usize) -> Vec<String> {
    let texts = hops(chain, own);
    let mut lines = vec![];
    if chain.hops.is_empty() {
        for link in &chain.links {
            lines.push(format!("  {}", state(chain, link, own)));
        }
    } else {
        for (index, hop) in chain.hops.iter().enumerate() {
            let last_of_package = chain
                .hops
                .get(index + 1)
                .is_none_or(|next| next.package != hop.package);
            let link = chain.links.iter().find(|link| link.package == hop.package);
            let prefix = if index == 0 { "  " } else { "→ " };
            let line = match link.filter(|_| last_of_package) {
                Some(link) => format!(
                    "{prefix}{:<width$}   {}",
                    texts[index],
                    state(chain, link, own)
                ),
                None => format!("{prefix}{}", texts[index]),
            };
            lines.push(line);
        }
        // A package on the chain that no hop is in.
        for link in &chain.links {
            if !chain.hops.iter().any(|hop| hop.package == link.package) {
                lines.push(format!("  {}", state(chain, link, own)));
            }
        }
    }
    if !chain.links.iter().any(|link| link.origin) {
        lines.push(format!("  ends at: {}", cause(&chain.cause)));
    }
    lines
}

fn entries(chain: &Chain) -> String {
    chain
        .entries
        .iter()
        .map(|entry| format!("`{entry}`"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The chains of `protocol` to a cause of `guarantee`, as the lines of one
/// note: what a protocol gives up, through how many chains and how many aren't
/// acknowledged in the package being built, then each chain.
///
/// `own` names that package where the chains don't (a build's own, before it
/// has a name). At most [`MAX_SHOWN`] chains are shown.
pub fn note(protocol: &str, guarantee: &str, chains: &[&Chain], own: &str) -> Vec<String> {
    let total = chains.len();
    if total == 0 {
        return vec![];
    }
    let own_label = |chain: &Chain| match chain.links.first() {
        Some(link) => package(chain, &link.package, own),
        None => own.to_string(),
    };
    let unacknowledged = chains
        .iter()
        .filter(|chain| chain.links.first().is_some_and(PackageLink::unacknowledged))
        .count();
    let width = hop_width(chains, own);
    let mut lines = vec![];
    if total == 1 {
        let chain = chains[0];
        let from = entries(chain);
        lines.push(if from.is_empty() {
            format!("`{protocol}` gives up `{guarantee}` through 1 chain:")
        } else {
            format!("`{protocol}` gives up `{guarantee}` through 1 chain, from {from}:")
        });
        lines.extend(
            chain_lines(chain, own, width)
                .into_iter()
                .map(|line| format!("  {line}")),
        );
        return lines;
    }
    let built = own_label(chains[0]);
    let counted = if unacknowledged == 0 {
        format!("all acknowledged in `{built}`")
    } else {
        format!("{unacknowledged} not acknowledged in `{built}`")
    };
    lines.push(format!(
        "`{protocol}` gives up `{guarantee}` through {total} chains, {counted}:"
    ));
    for (index, chain) in chains.iter().take(MAX_SHOWN).enumerate() {
        let from = entries(chain);
        lines.push(if from.is_empty() {
            format!("  {}.", index + 1)
        } else {
            format!("  {}. from {from}", index + 1)
        });
        lines.extend(
            chain_lines(chain, own, width)
                .into_iter()
                .map(|line| format!("   {line}")),
        );
    }
    if total > MAX_SHOWN {
        lines.push(format!("  and {} more", total - MAX_SHOWN));
    }
    lines
}

/// The causes of `chains` in a few words, each with the package it is in:
/// `u8[]` has no maximum, in `a`.
pub fn summary(chains: &[&Chain], own: &str) -> String {
    let mut causes: Vec<String> = vec![];
    for chain in chains {
        let origin = chain
            .links
            .iter()
            .find(|link| link.origin)
            .map(|link| package(chain, &link.package, own));
        let one = match origin {
            Some(origin) if !origin.is_empty() => format!("{} in `{origin}`", cause(&chain.cause)),
            _ => cause(&chain.cause),
        };
        if !causes.contains(&one) {
            causes.push(one);
        }
    }
    let shown: Vec<String> = causes.iter().take(3).cloned().collect();
    let more = causes.len().saturating_sub(shown.len());
    let mut out = shown.join("; ");
    if more > 0 {
        out.push_str(&format!("; and {more} more"));
    }
    let count = chains.len();
    format!(
        "{out}, through {count} {}",
        if count == 1 { "chain" } else { "chains" }
    )
}

/// The packages other than the first on the chains, in the order they come:
/// the ones whose markers don't count for the package being built.
pub fn upstream(chains: &[&Chain], own: &str) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for chain in chains {
        for link in chain.links.iter().skip(1) {
            let name = package(chain, &link.package, own);
            if !name.is_empty() && !out.contains(&name) {
                out.push(name);
            }
        }
    }
    out
}
