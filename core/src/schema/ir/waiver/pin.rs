//! What a consumer's `accept_waivers` pins (core#317, part of core#222):
//! each chain to a cause of each guarantee a dependency's protocol gives up,
//! so that a new cause, or a swapped type upstream, asks again.
//!
//! ```text
//! accept_waivers = {
//!     Orders = {
//!         bounded_size = [
//!             [shop::orders::Order.blob, uploads::api::Upload.data, blobs::api::Blob],
//!             ["Orders.send(note)"]
//!         ]
//!         schema_agreement = [["wire.handshake = none"]]
//!     }
//! }
//! ```
//!
//! A chain with hops is its hops, each written the way core prints it
//! (`c::api::Order.blob`, the package named as its dependant names it, with a
//! short id after it only where two packages collide). A chain with none is one
//! quoted token ([`Chain::pin_tokens`]): the setting or wire entry, or for a value
//! written in an argument the entry, which is that cause's position.
//!
//! A pin is compared as a set. A cause with no pin is refused, and a pin with no
//! cause is a warning ([`judge`]): nothing more is given up than was accepted.
//! The set form of format 3, `Orders = ["bounded_size"]`, pins nothing
//! ([`Acceptance::Set`]); it keeps working until format 4 (core#319).
//!
//! This is the IR side only: the config's grammar and its parse are in
//! `package::config::dependency`, which holds [`Acceptance`] for a dependency's
//! entry, and the check that runs it in `package::deps`.

use std::collections::{BTreeMap, BTreeSet};

use super::chain::{text, Chain, ChainCause, Chains, MAX_CHAINS};
use crate::schema::ir::frozen::unit::Guarantee;

/// One chain as an acceptance writes it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ChainPin {
    /// A chain with hops: each hop as core prints it.
    Hops(Vec<String>),
    /// A chain with none: its one token ([`Chain::pin_tokens`]).
    Cause(String),
}

impl ChainPin {
    /// As `config.idp` writes it: `[a::b::C.d, e::f::G]` or `["wire.handshake = none"]`.
    pub fn written(&self) -> String {
        match self {
            ChainPin::Hops(hops) => format!("[{}]", hops.join(", ")),
            ChainPin::Cause(token) => format!("[\"{token}\"]"),
        }
    }

    /// As a diagnostic shows it: `a::b::C.d → e::f::G` or `"wire.handshake = none"`.
    pub fn shown(&self) -> String {
        match self {
            ChainPin::Hops(hops) => hops.join(" → "),
            ChainPin::Cause(token) => format!("\"{token}\""),
        }
    }
}

/// What an acceptance pins for one protocol: each guarantee with its chains.
pub type Pins = BTreeMap<Guarantee, BTreeSet<ChainPin>>;

/// What a consumer wrote for one protocol of a dependency.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Acceptance {
    /// `Orders = ["bounded_size"]`: the guarantees it was accepted for, and
    /// nothing of what caused them. Valid while format 3 is current.
    Set(Vec<Guarantee>),
    /// `Orders = { bounded_size = [[...]] }`: each chain to each cause.
    Pinned(Pins),
}

impl Acceptance {
    /// Whether `guarantee` is accepted for the chains `live` (a protocol's own,
    /// by [`Live`]): in the set, or with each of its chains pinned.
    pub fn covers(&self, guarantee: Guarantee, live: Option<&Live>) -> bool {
        match self {
            Acceptance::Set(set) => set.contains(&guarantee),
            Acceptance::Pinned(pins) => match (pins.get(&guarantee), live) {
                (Some(pinned), Some(live)) => {
                    let mut own = live
                        .pins
                        .iter()
                        .filter(|p| p.guarantee == guarantee)
                        .peekable();
                    own.peek().is_some() && own.all(|p| pinned.contains(&p.pin))
                }
                _ => false,
            },
        }
    }
}

/// The pins of one chain: its hops, or its tokens. None for a chain that can't
/// be accepted (one the build couldn't see).
pub fn pins_of(chain: &Chain, own: &str) -> Vec<ChainPin> {
    if !chain.hops.is_empty() {
        return vec![ChainPin::Hops(text::hops(chain, own))];
    }
    chain
        .pin_tokens()
        .into_iter()
        .map(ChainPin::Cause)
        .collect()
}

/// A pin of a protocol's live chains, with the chain it is of.
#[derive(Debug, Clone)]
pub struct LivePin {
    pub guarantee: Guarantee,
    pub pin: ChainPin,
    pub chain: Chain,
}

/// What a build computed for a protocol, as pins.
#[derive(Debug, Clone, Default)]
pub struct Live {
    pub pins: Vec<LivePin>,
    /// The chains the build couldn't see the end of: they count as given up and
    /// can't be accepted.
    pub unseen: Vec<Chain>,
    /// More chains than a protocol can have accepted ([`too_many`]).
    pub too_many: bool,
}

/// The pins of `chains`, the package `own` named as `chains` do not name it
/// (a build's own, before it has a name).
pub fn live(chains: &Chains, own: &str) -> Live {
    let mut found = Live {
        too_many: too_many(chains),
        ..Live::default()
    };
    for chain in &chains.chains {
        if matches!(chain.cause, ChainCause::Unseen { .. }) {
            found.unseen.push(chain.clone());
            continue;
        }
        for pin in pins_of(chain, own) {
            found.pins.push(LivePin {
                guarantee: chain.guarantee,
                pin,
                chain: chain.clone(),
            });
        }
    }
    found
}

impl Live {
    /// The pins as an acceptance writes them.
    pub fn pins(&self) -> Pins {
        let mut out = Pins::new();
        for live in &self.pins {
            out.entry(live.guarantee)
                .or_default()
                .insert(live.pin.clone());
        }
        out
    }
}

/// How many pins `chains` need: a chain with hops one, a chain without one
/// for each entry it is reached from (or its cause's token).
pub fn count(chains: &Chains) -> usize {
    chains
        .chains
        .iter()
        .map(|chain| pins_of(chain, "").len().max(1))
        .sum()
}

/// Whether a protocol has more chains than can be accepted: more than
/// [`MAX_CHAINS`] pins, or more chains than were kept.
pub fn too_many(chains: &Chains) -> bool {
    chains.truncated || count(chains) > MAX_CHAINS
}

/// The text of the refusal for a protocol that has too many (`waiver::too-many-chains`).
/// A marker removes no chain, so it doesn't ask for a narrower one.
pub fn too_many_message(protocol: &str) -> String {
    format!(
        "protocol `{protocol}` has more than {MAX_CHAINS} chains to what it gives up, more than a \
         consumer can accept one by one (all its guarantees are counted together)"
    )
}

/// What to do about it.
pub const TOO_MANY_HELP: &str =
    "bound the shared type or the field that holds it (give it a maximum), so that fewer paths \
     reach a cause; a marker removes no chain, so a narrower one would not help";

/// What the build says of one protocol against its acceptance.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Verdict {
    /// Why the build refuses it: empty when it is accepted.
    pub refusal: Option<String>,
    /// Chains the acceptance pins that the protocol no longer gives up. A
    /// warning: nothing more is given up than was accepted.
    pub stale: Vec<String>,
}

/// Judge the live chains of `protocol` (of the dependency `alias`, which gives
/// up `set`) against the `accepted` pins: refuse a cause with no pin, a chain
/// that can't be seen or that is too many, and note a pin with no cause.
pub fn judge(
    alias: &str,
    protocol: &str,
    set: &[Guarantee],
    chains: Option<&Chains>,
    accepted: &Pins,
) -> Verdict {
    let Some(chains) = chains else {
        return Verdict {
            refusal: Some(format!(
                "protocol `{protocol}` of `{alias}` waives {}, but this build has no chains for it \
                 (it was resolved without its source?), which counts as given up and can't be accepted",
                super::describe(set)
            )),
            stale: vec![],
        };
    };
    let found = live(chains, alias);
    if found.too_many {
        return Verdict {
            refusal: Some(format!(
                "{} (a protocol of `{alias}`)\n  help: ask its author to bound the shared type or the field \
                 that holds it, so that fewer paths reach a cause; it can't be accepted as it is",
                too_many_message(protocol)
            )),
            stale: vec![],
        };
    }
    if let Some(chain) = found.unseen.first() {
        let why = match &chain.cause {
            ChainCause::Unseen { why, .. } => why.as_str(),
            _ => "",
        };
        return Verdict {
            refusal: Some(format!(
                "protocol `{protocol}` of `{alias}` gives up `{}` through a part of its chains that this \
                 build can't see ({why}), which counts as given up and can't be accepted",
                chain.guarantee.name()
            )),
            stale: vec![],
        };
    }
    let missing: Vec<&str> = set
        .iter()
        .filter(|g| !found.pins.iter().any(|p| p.guarantee == **g))
        .map(|g| g.name())
        .collect();
    if !missing.is_empty() {
        return Verdict {
            refusal: Some(format!(
                "protocol `{protocol}` of `{alias}` gives up {missing:?}, and this build has no chain for it, \
                 which counts as given up and can't be accepted"
            )),
            stale: vec![],
        };
    }

    let mut lines: Vec<String> = vec![];
    let mut new_guarantees: Vec<&str> = vec![];
    for guarantee in Guarantee::ALL {
        let pinned = accepted.get(&guarantee);
        let new: Vec<&LivePin> = found
            .pins
            .iter()
            .filter(|p| {
                p.guarantee == guarantee && !pinned.is_some_and(|pins| pins.contains(&p.pin))
            })
            .collect();
        if new.is_empty() {
            continue;
        }
        new_guarantees.push(guarantee.name());
        let held = found
            .pins
            .iter()
            .filter(|p| p.guarantee == guarantee)
            .count()
            - new.len();
        let (what, were) = match new.len() {
            1 => ("a cause", "was"),
            _ => ("causes", "were"),
        };
        lines.push(format!(
            "  `{}` through {what} that {were} not accepted{}:",
            guarantee.name(),
            match held {
                0 => String::new(),
                n => format!(" ({n} already accepted)"),
            }
        ));
        for live in new {
            lines.push(format!("    NEW  {}", live.pin.shown()));
            let mut detail = text::cause(&live.chain.cause);
            if let Some(origin) = live.chain.links.iter().find(|link| link.origin) {
                let package = text::package(&live.chain, &origin.package, alias);
                detail.push_str(&format!(", in `{package}`"));
            }
            if let Some(reason) = live.chain.origin_reason() {
                detail.push_str(&format!(": \"{reason}\""));
            }
            lines.push(format!("         {detail}"));
        }
    }
    let refusal = (!lines.is_empty()).then(|| {
        format!(
            "protocol `{protocol}` of `{alias}` now gives up {} through a cause not accepted:\n{}\n  help: read it, then record it with \
             `comline deps accept {alias}::{protocol}`, which writes the chain into `accept_waivers` in config.idp",
            new_guarantees.join(", "),
            lines.join("\n")
        )
    });

    let live_pins = found.pins();
    let mut stale = vec![];
    for (guarantee, pins) in accepted {
        for pin in pins {
            if !live_pins
                .get(guarantee)
                .is_some_and(|live| live.contains(pin))
            {
                stale.push(format!(
                    "`{protocol}` of `{alias}`: `{}` {} is accepted, but the protocol no longer gives it up \
                     (`comline deps accept {alias}::{protocol}` trims it)",
                    guarantee.name(),
                    pin.shown()
                ));
            }
        }
    }
    Verdict { refusal, stale }
}

fn guarantee_line(
    guarantee: Guarantee,
    pins: &BTreeSet<ChainPin>,
    indent: &str,
    unit: &str,
) -> String {
    let name = guarantee.name();
    match pins.len() {
        1 => format!(
            "{indent}{name} = [{}]",
            pins.iter()
                .next()
                .map(ChainPin::written)
                .unwrap_or_default()
        ),
        _ => {
            let chains: Vec<String> = pins
                .iter()
                .map(|pin| format!("{indent}{unit}{}", pin.written()))
                .collect();
            format!("{indent}{name} = [\n{}\n{indent}]", chains.join(",\n"))
        }
    }
}

/// An `accept_waivers` value as `config.idp` writes it: `{ Billing =
/// ["schema_agreement"] }` on one line while every entry is a set, and a
/// block, one protocol and one guarantee to a line, where one is pinned.
/// `indent` is the indentation of the line it starts on, `unit` one level.
pub fn written_pins(accepted: &BTreeMap<String, Acceptance>, indent: &str, unit: &str) -> String {
    if !accepted
        .values()
        .any(|entry| matches!(entry, Acceptance::Pinned(_)))
    {
        let entries: Vec<String> = accepted
            .iter()
            .map(|(protocol, entry)| match entry {
                Acceptance::Set(set) => format!("{protocol} = {}", super::written(set)),
                Acceptance::Pinned(_) => unreachable!("no entry is pinned"),
            })
            .collect();
        return format!("{{ {} }}", entries.join(" "));
    }
    let one = format!("{indent}{unit}");
    let two = format!("{one}{unit}");
    let mut out = String::from("{\n");
    for (protocol, entry) in accepted {
        match entry {
            Acceptance::Set(set) => {
                out.push_str(&format!("{one}{protocol} = {}\n", super::written(set)))
            }
            Acceptance::Pinned(pins) => {
                out.push_str(&format!("{one}{protocol} = {{\n"));
                for (guarantee, chains) in pins {
                    out.push_str(&guarantee_line(*guarantee, chains, &two, unit));
                    out.push('\n');
                }
                out.push_str(&format!("{one}}}\n"));
            }
        }
    }
    out.push_str(&format!("{indent}}}"));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::ir::waiver::chain::{Hop, PackageLink, PackageRef};

    fn package(name: &str) -> PackageRef {
        PackageRef::named(name, None)
    }

    fn hop(package_name: &str, namespace: &str, ty: &str, member: Option<&str>) -> Hop {
        Hop {
            package: package(package_name),
            namespace: namespace.to_string(),
            ty: ty.to_string(),
            member: member.map(str::to_string),
        }
    }

    fn link(name: &str, origin: bool) -> PackageLink {
        PackageLink {
            package: package(name),
            asked: true,
            acknowledged_by: vec![],
            origin,
        }
    }

    fn typed(member: &str) -> Chain {
        Chain {
            guarantee: Guarantee::BoundedSize,
            entries: vec!["Orders.send(o)".to_string()],
            hops: vec![
                hop("shop", "orders", "Order", Some(member)),
                hop("uploads", "api", "Upload", Some("data")),
                hop("blobs", "api", "Blob", None),
            ],
            cause: ChainCause::Unbounded {
                ty: "u8[]".to_string(),
            },
            links: vec![
                link("shop", false),
                link("uploads", false),
                link("blobs", true),
            ],
        }
    }

    fn direct(entries: &[&str]) -> Chain {
        Chain {
            guarantee: Guarantee::BoundedSize,
            entries: entries.iter().map(|e| e.to_string()).collect(),
            hops: vec![],
            cause: ChainCause::Unbounded {
                ty: "string".to_string(),
            },
            links: vec![link("shop", true)],
        }
    }

    fn setting(guarantee: Guarantee, own: bool) -> Chain {
        Chain {
            guarantee,
            entries: vec![],
            hops: vec![],
            cause: if own {
                ChainCause::ProtocolSetting {
                    annotation: "@handshake".to_string(),
                    value: "none".to_string(),
                }
            } else {
                ChainCause::PackageSetting {
                    key: "wire.handshake".to_string(),
                    value: "none".to_string(),
                }
            },
            links: vec![link("shop", false)],
        }
    }

    fn chains(all: Vec<Chain>) -> Chains {
        let mut held = Chains::default();
        for chain in all {
            held.add(chain);
        }
        held
    }

    fn hops_pin(member: &str) -> ChainPin {
        ChainPin::Hops(vec![
            format!("shop::orders::Order.{member}"),
            "uploads::api::Upload.data".to_string(),
            "blobs::api::Blob".to_string(),
        ])
    }

    #[test]
    fn a_chain_with_hops_is_pinned_by_its_hops_and_ignores_its_entries() {
        let found = live(&chains(vec![typed("blob")]), "shop");
        assert_eq!(
            found.pins().get(&Guarantee::BoundedSize),
            Some(&BTreeSet::from([hops_pin("blob")]))
        );
        // The same path from another function is the same chain.
        let mut other = typed("blob");
        other.entries = vec!["Orders.recv return".to_string()];
        let both = chains(vec![typed("blob"), other]);
        assert_eq!(
            live(&both, "shop")
                .pins()
                .get(&Guarantee::BoundedSize)
                .map(BTreeSet::len),
            Some(1)
        );
    }

    #[test]
    fn a_chain_with_no_hops_is_pinned_by_its_cause_token() {
        let pins = live(
            &chains(vec![
                setting(Guarantee::SchemaAgreement, false),
                setting(Guarantee::WireAgreement, true),
            ]),
            "shop",
        )
        .pins();
        assert_eq!(
            pins[&Guarantee::SchemaAgreement],
            BTreeSet::from([ChainPin::Cause("wire.handshake = none".to_string())])
        );
        assert_eq!(
            pins[&Guarantee::WireAgreement],
            BTreeSet::from([ChainPin::Cause("@handshake = none".to_string())])
        );
    }

    #[test]
    fn a_value_written_in_an_argument_is_pinned_by_each_entry_so_a_new_one_asks_again() {
        let before = live(&chains(vec![direct(&["Orders.send(note)"])]), "shop").pins();
        assert_eq!(
            before[&Guarantee::BoundedSize],
            BTreeSet::from([ChainPin::Cause("Orders.send(note)".to_string())])
        );
        // A second `string` argument is the same chain (same cause) with a
        // second entry, and a second pin.
        let after = chains(vec![
            direct(&["Orders.send(note)"]),
            direct(&["Orders.send(memo)"]),
        ]);
        assert_eq!(after.chains.len(), 1, "one chain, two entries");
        let pins = live(&after, "shop").pins();
        assert_eq!(pins[&Guarantee::BoundedSize].len(), 2);
        let accepted = before;
        let verdict = judge(
            "shop",
            "Orders",
            &[Guarantee::BoundedSize],
            Some(&after),
            &accepted,
        );
        let refusal = verdict.refusal.expect("the new argument asks again");
        assert!(refusal.contains("NEW  \"Orders.send(memo)\""), "{refusal}");
        assert!(!refusal.contains("NEW  \"Orders.send(note)\""), "{refusal}");
    }

    #[test]
    fn an_wire_token_names_the_package_that_declares_it_only_when_it_is_not_the_protocols() {
        let wire_entry = |declared_in: Option<PackageRef>| Chain {
            guarantee: Guarantee::WireConformance,
            entries: vec![],
            hops: vec![],
            cause: ChainCause::Wire {
                kind: crate::wire::WireKind::Envelope,
                name: "com.acme.fr@1".to_string(),
                declared_in,
            },
            links: vec![link("shop", false)],
        };
        assert_eq!(wire_entry(None).pin_tokens(), ["envelope com.acme.fr@1"]);
        assert_eq!(
            wire_entry(Some(package("shop"))).pin_tokens(),
            ["envelope com.acme.fr@1"]
        );
        assert_eq!(
            wire_entry(Some(PackageRef::own())).pin_tokens(),
            ["envelope com.acme.fr@1"]
        );
        assert_eq!(
            wire_entry(Some(package("uploads"))).pin_tokens(),
            ["envelope com.acme.fr@1 in uploads"]
        );
    }

    #[test]
    fn a_token_is_always_writable() {
        let chain = Chain {
            cause: ChainCause::PackageSetting {
                key: "wire.handshake".into(),
                value: "a\"b\\c\nd".into(),
            },
            ..setting(Guarantee::SchemaAgreement, false)
        };
        assert_eq!(chain.pin_tokens(), ["wire.handshake = a'b/c d"]);
    }

    #[test]
    fn what_the_build_could_not_see_is_never_accepted() {
        let unseen = Chain {
            guarantee: Guarantee::BoundedSize,
            entries: vec![],
            hops: vec![],
            cause: ChainCause::Unseen {
                package: None,
                why: "a dependency's declarations".to_string(),
            },
            links: vec![link("shop", false)],
        };
        assert!(pins_of(&unseen, "shop").is_empty());
        let held = chains(vec![unseen]);
        let verdict = judge(
            "shop",
            "Orders",
            &[Guarantee::BoundedSize],
            Some(&held),
            &Pins::new(),
        );
        let refusal = verdict.refusal.unwrap();
        assert!(
            refusal.contains("can't see") && refusal.contains("can't be accepted"),
            "{refusal}"
        );
    }

    #[test]
    fn a_protocol_with_no_chains_to_judge_is_refused() {
        let verdict = judge(
            "shop",
            "Orders",
            &[Guarantee::BoundedSize],
            None,
            &Pins::new(),
        );
        assert!(verdict.refusal.unwrap().contains("no chains for it"));
    }

    #[test]
    fn a_new_cause_is_refused_naming_the_chain_and_its_origin() {
        let accepted = live(&chains(vec![typed("blob")]), "shop").pins();
        let now = chains(vec![typed("blob"), typed("thumb")]);
        let verdict = judge(
            "shop",
            "Orders",
            &[Guarantee::BoundedSize],
            Some(&now),
            &accepted,
        );
        let refusal = verdict.refusal.expect("a new cause");
        assert!(
            refusal.contains("protocol `Orders` of `shop` now gives up bounded_size"),
            "{refusal}"
        );
        assert!(refusal.contains("(1 already accepted)"), "{refusal}");
        assert!(
            refusal.contains(
                "NEW  shop::orders::Order.thumb → uploads::api::Upload.data → blobs::api::Blob"
            ),
            "{refusal}"
        );
        assert!(
            !refusal.contains("NEW  shop::orders::Order.blob"),
            "{refusal}"
        );
        assert!(
            refusal.contains("`u8[]` has no maximum, in `blobs`"),
            "{refusal}"
        );
        assert!(
            refusal.contains("comline deps accept shop::Orders"),
            "{refusal}"
        );
        assert!(verdict.stale.is_empty());
    }

    #[test]
    fn a_guarantee_the_entry_does_not_list_is_a_new_cause() {
        let accepted = live(&chains(vec![typed("blob")]), "shop").pins();
        let now = chains(vec![
            typed("blob"),
            setting(Guarantee::SchemaAgreement, false),
        ]);
        let verdict = judge(
            "shop",
            "Orders",
            &[Guarantee::SchemaAgreement, Guarantee::BoundedSize],
            Some(&now),
            &accepted,
        );
        let refusal = verdict.refusal.expect("schema_agreement isn't pinned");
        assert!(refusal.contains("NEW  \"wire.handshake = none\""), "{refusal}");
    }

    #[test]
    fn a_pin_with_no_cause_is_a_warning_not_a_refusal() {
        let accepted = live(&chains(vec![typed("blob"), typed("thumb")]), "shop").pins();
        let now = chains(vec![typed("blob")]);
        let verdict = judge(
            "shop",
            "Orders",
            &[Guarantee::BoundedSize],
            Some(&now),
            &accepted,
        );
        assert_eq!(verdict.refusal, None);
        let [stale] = &verdict.stale[..] else {
            panic!("{:?}", verdict.stale)
        };
        assert!(stale.contains("shop::orders::Order.thumb"), "{stale}");
        assert!(
            stale.contains("comline deps accept shop::Orders"),
            "{stale}"
        );
    }

    #[test]
    fn exactly_what_is_given_up_is_accepted_whatever_the_order() {
        let now = chains(vec![
            typed("blob"),
            typed("thumb"),
            setting(Guarantee::SchemaAgreement, false),
        ]);
        let accepted = live(&now, "shop").pins();
        let verdict = judge(
            "shop",
            "Orders",
            &[Guarantee::SchemaAgreement, Guarantee::BoundedSize],
            Some(&now),
            &accepted,
        );
        assert_eq!(verdict, Verdict::default());
    }

    #[test]
    fn more_than_the_most_chains_is_refused_however_many_were_kept() {
        let mut many = Chains::default();
        for n in 0..MAX_CHAINS {
            many.add(typed(&format!("f{n}")));
        }
        assert!(!too_many(&many), "exactly {MAX_CHAINS} is allowed");
        // One more path is one more chain than is kept.
        many.add(direct(&["Orders.send(note)"]));
        assert!(many.truncated && too_many(&many));
        let verdict = judge(
            "shop",
            "Orders",
            &[Guarantee::BoundedSize],
            Some(&many),
            &Pins::new(),
        );
        let refusal = verdict.refusal.unwrap();
        assert!(
            refusal.contains("more than 256 chains") && refusal.contains("bound the shared type"),
            "{refusal}"
        );
        assert!(!refusal.contains("narrower marker"), "{refusal}");
        let mut truncated = Chains::default();
        truncated.truncated = true;
        assert!(too_many(&truncated));

        // Within the chains kept, a value written in an argument is a pin for
        // each entry it is reached from, and they count.
        let mut pins = Chains::default();
        for n in 0..MAX_CHAINS - 1 {
            pins.add(typed(&format!("f{n}")));
        }
        pins.add(direct(&["Orders.send(a)", "Orders.send(b)"]));
        assert!(!pins.truncated, "{} chains", pins.chains.len());
        assert_eq!(count(&pins), MAX_CHAINS + 1);
        assert!(too_many(&pins));
    }

    #[test]
    fn an_acceptance_covers_a_guarantee_when_each_of_its_chains_is_pinned() {
        let now = live(&chains(vec![typed("blob"), typed("thumb")]), "shop");
        let some = Acceptance::Pinned(live(&chains(vec![typed("blob")]), "shop").pins());
        let all = Acceptance::Pinned(now.pins());
        assert!(!some.covers(Guarantee::BoundedSize, Some(&now)));
        assert!(all.covers(Guarantee::BoundedSize, Some(&now)));
        assert!(!all.covers(Guarantee::SchemaAgreement, Some(&now)));
        assert!(
            !all.covers(Guarantee::BoundedSize, None),
            "no chains: nothing is covered"
        );
        assert!(Acceptance::Set(vec![Guarantee::BoundedSize]).covers(Guarantee::BoundedSize, None));
    }

    #[test]
    fn written_as_one_line_for_sets_and_a_block_where_pinned() {
        let mut accepted = BTreeMap::new();
        accepted.insert(
            "Billing".to_string(),
            Acceptance::Set(vec![Guarantee::SchemaAgreement]),
        );
        assert_eq!(
            written_pins(&accepted, "        ", "    "),
            "{ Billing = [\"schema_agreement\"] }"
        );

        let pins = live(
            &chains(vec![
                typed("blob"),
                typed("thumb"),
                direct(&["Orders.send(note)"]),
                setting(Guarantee::SchemaAgreement, false),
            ]),
            "shop",
        )
        .pins();
        accepted.insert("Orders".to_string(), Acceptance::Pinned(pins));
        let text = written_pins(&accepted, "        ", "    ");
        let at = |depth: usize, line: &str| format!("{}{line}\n", " ".repeat(8 + 4 * depth));
        let expected = format!(
            "{{\n{}{}{}{}{}{}{}{}{}{}{}",
            at(1, "Billing = [\"schema_agreement\"]"),
            at(1, "Orders = {"),
            at(2, "schema_agreement = [[\"wire.handshake = none\"]]"),
            at(2, "bounded_size = ["),
            at(
                3,
                "[shop::orders::Order.blob, uploads::api::Upload.data, blobs::api::Blob],"
            ),
            at(
                3,
                "[shop::orders::Order.thumb, uploads::api::Upload.data, blobs::api::Blob],"
            ),
            at(3, "[\"Orders.send(note)\"]"),
            at(2, "]"),
            at(1, "}"),
            "",
            "        }"
        );
        assert_eq!(text, expected);
    }
}
