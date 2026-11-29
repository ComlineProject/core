//! Guarantee chains: for each guarantee a protocol gives up, the path from the
//! protocol to each of its causes, package by package (core#314, part of
//! core#222).
//!
//! A chain is computed by each build, from what the build sees, and is
//! **never stored**: nothing here is reachable from a frozen unit, and none of
//! it implements `Serialize`. Format 3 records the set a protocol gives up,
//! not the path to its causes; freezing chains is core#319.
//!
//! ```text
//! c::api::Order.blob → b::api::Upload.data → a::api::Blob      (`u8[]` has no maximum)
//!   `c` acknowledged on field `blob` of `Order`
//!   `b` acknowledged on field `data` of `Upload`
//!   `a` (the origin) acknowledged on type `Blob`, with its reason
//! ```
//!
//! - **Hops** are the declarations the path passes through, outward from the
//!   consumer. A hop names the package, the schema's namespace within it, the
//!   type, and the member (a field) the path leaves it through. The function
//!   and argument a protocol reaches the first type from are the chain's
//!   **entries**: metadata, not part of its identity (two arguments reaching
//!   the same type by the same hops are one chain with two entries).
//! - **The cause** is where the path ends: a value without a maximum, a
//!   struct with no depth limit, an encoding that ships no vectors, a package
//!   or protocol setting, or something the build couldn't see
//!   ([`ChainCause::Unseen`]), which counts as given up.
//! - **A link** says, for one package on the chain, whether it was asked and
//!   which markers in it acknowledge the chain. A package is asked about what
//!   its own protocols reach (docs#203): each such package acknowledges it
//!   once, anywhere on the path inside it or through a protocol of its own
//!   that reaches the cause, and the origin's marker satisfies only the
//!   origin. A package whose types lie on the chain but none of whose
//!   protocols reaches the cause is *not asked*: its link says so, with the
//!   markers it has on the path, if any. A package that was asked and has
//!   none is a link the build refuses.
//!
//! A chain is **per path**: a diamond is two chains. At most [`MAX_CHAINS`]
//! are kept for a protocol or declaration, and [`Chains::truncated`] says
//! when there were more.

use std::fmt;

use crate::encodings::EncodingKind;
use crate::schema::ir::frozen::unit::Guarantee;
use crate::schema::ir::unverified::Acknowledgement;

pub mod text;

/// The most chains kept for one protocol (or one declaration's tails). A
/// pinned entry (core#317) lists every chain, and refuses beyond this.
pub const MAX_CHAINS: usize = 256;

/// A package on a chain: the name its dependant calls it (the package being
/// built is the one with an empty name until [`Chain::named_own`] names it),
/// and its `id` where the build knows it.
///
/// Two packages that a chain names alike are told apart by [`PackageRef::id`]
/// ([`PackageRef::label`]).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PackageRef {
    pub name: String,
    pub id: Option<String>,
}

impl PackageRef {
    /// The package being compiled, before it is given its name.
    pub fn own() -> Self {
        PackageRef {
            name: String::new(),
            id: None,
        }
    }

    pub fn named(name: impl Into<String>, id: Option<String>) -> Self {
        PackageRef {
            name: name.into(),
            id,
        }
    }

    /// Whether this is the package being compiled, not yet named.
    pub fn is_own(&self) -> bool {
        self.name.is_empty()
    }

    /// The name, with the first eight characters of the `id` after it where
    /// `ambiguous` (another package on the chain has the same name).
    pub fn label(&self, ambiguous: bool) -> String {
        match (&self.id, ambiguous) {
            (Some(id), true) => format!("{}#{}", self.name, &id[..id.len().min(8)]),
            _ => self.name.clone(),
        }
    }
}

/// One declaration a chain passes through.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Hop {
    pub package: PackageRef,
    /// The schema's namespace within its package (`api`, `billing::api`).
    pub namespace: String,
    /// The struct, error or type alias.
    pub ty: String,
    /// The field the path leaves it through, where it does.
    pub member: Option<String>,
}

impl fmt::Display for Hop {
    /// `c::api::Order.blob`: `::` between the package, the namespace and the
    /// type, `.` before a member, as core prints a declaration elsewhere.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if !self.package.name.is_empty() {
            write!(f, "{}::", self.package.name)?;
        }
        if !self.namespace.is_empty() {
            write!(f, "{}::", self.namespace)?;
        }
        write!(f, "{}", self.ty)?;
        if let Some(member) = &self.member {
            write!(f, ".{member}")?;
        }
        Ok(())
    }
}

/// Where a chain ends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChainCause {
    /// A string or list without a maximum (`ty` as written: `u8[]`, `string`).
    Unbounded { ty: String },
    /// A struct that can contain itself, with no depth limit.
    NoDepthLimit { ty: String },
    /// A format or framing that ships no conformance vectors, with the
    /// package that declared it (`None` for the package being built). An
    /// encoding declaration carries no reason of its own.
    Encoding {
        kind: EncodingKind,
        name: String,
        declared_in: Option<PackageRef>,
    },
    /// A package setting a protocol takes (`handshake = "none"` in
    /// `config.idp`): the key and the value as it is in effect.
    PackageSetting { key: String, value: String },
    /// A setting the protocol writes itself (`@handshake = "none"`).
    ProtocolSetting { annotation: String, value: String },
    /// Something the build couldn't see: the rest of the chain, or the
    /// declaration a judgement needs, isn't known, which counts as given up
    /// (fail closed).
    Unseen {
        package: Option<PackageRef>,
        why: String,
    },
}

impl ChainCause {
    /// The cause as a consumer's `accept_unverified` pins a chain that has no
    /// hops, in one quoted token (core#317):
    ///
    /// - a package setting, `handshake = none`;
    /// - a protocol's own, `@handshake = none`;
    /// - an encoding, `format com.acme.f@1` or `framing com.acme.fr@1`, with
    ///   ` in <package>` where it is declared in another package than the
    ///   protocol's (`home`, the package the chain starts in);
    /// - a value without a maximum or a depth, `None`: it is pinned by the
    ///   entry it is reached from, which a [`Chain`] knows ([`Chain::pin_tokens`]);
    /// - something the build couldn't see, `None`: it can't be accepted.
    ///
    /// A quote or a backslash in a value is replaced (`'`, `/`), so that a
    /// token is always writable as a string and reads back the same.
    pub fn key(&self, home: &PackageRef) -> Option<String> {
        let token = match self {
            ChainCause::PackageSetting { key, value } => format!("{key} = {value}"),
            ChainCause::ProtocolSetting { annotation, value } => format!("{annotation} = {value}"),
            ChainCause::Encoding {
                kind,
                name,
                declared_in,
            } => {
                let kind = (*kind).as_str();
                match declared_in {
                    Some(package) if !package.is_own() && package != home => {
                        format!("{kind} {name} in {}", package.name)
                    }
                    _ => format!("{kind} {name}"),
                }
            }
            ChainCause::Unbounded { .. }
            | ChainCause::NoDepthLimit { .. }
            | ChainCause::Unseen { .. } => return None,
        };
        Some(writable(&token))
    }
}

/// `text` as a token a quoted string can hold and read back: no quote, no
/// backslash, no line break.
pub fn writable(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '"' => '\'',
            '\\' => '/',
            '\n' | '\r' => ' ',
            c => c,
        })
        .collect()
}

/// What one package on a chain says about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageLink {
    pub package: PackageRef,
    /// Whether the package is asked about the chain: a protocol of its own
    /// reaches the cause. The package whose protocol the chain starts at is
    /// always asked, and so is every consumer of that protocol.
    pub asked: bool,
    /// The markers in this package that acknowledge the chain: on its own
    /// path, or on a protocol of the package that reaches the cause. Empty
    /// when none does; for a package that wasn't asked, the markers it has
    /// there, which show its reason.
    pub acknowledged_by: Vec<Acknowledgement>,
    /// Whether the cause itself is in this package: the last link of a chain
    /// that ends at a value, and the package whose reason travels with it.
    pub origin: bool,
}

/// One path from a protocol to a cause of one guarantee it gives up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chain {
    pub guarantee: Guarantee,
    /// Where the protocol reaches the first hop: `Orders.send(o)`,
    /// `Orders.send return`. Metadata, not identity: see [`Chain::same_path`].
    pub entries: Vec<String>,
    pub hops: Vec<Hop>,
    pub cause: ChainCause,
    /// One per package on the chain, consumer first.
    pub links: Vec<PackageLink>,
}

impl PackageLink {
    /// Whether the package was asked and has nothing to say: a link a build
    /// refuses.
    pub fn unacknowledged(&self) -> bool {
        self.asked && self.acknowledged_by.is_empty()
    }
}

impl Chain {
    /// Whether `other` is the same path to the same cause: hops and cause,
    /// whatever entries reach it.
    pub fn same_path(&self, other: &Chain) -> bool {
        self.guarantee == other.guarantee && self.hops == other.hops && self.cause == other.cause
    }

    /// Whether every package that is asked about the chain acknowledges it. A
    /// package that isn't asked (none of its protocols reaches the cause) is
    /// not held to it.
    pub fn acknowledged(&self) -> bool {
        !self.links.iter().any(PackageLink::unacknowledged)
    }

    /// The links of packages that were asked and didn't.
    pub fn unacknowledged(&self) -> impl Iterator<Item = &PackageLink> {
        self.links.iter().filter(|link| link.unacknowledged())
    }

    /// The origin's reason, which travels with the chain: the reason of the
    /// marker of the origin link nearest the cause, the innermost scope (the
    /// first of them where there are two).
    pub fn origin_reason(&self) -> Option<&str> {
        use comline_catalog::Scope;
        let depth = |scope: Scope| match scope {
            Scope::Package => 0,
            Scope::Protocol => 1,
            Scope::Function => 2,
            Scope::Argument => 3,
            Scope::Field => 4,
            Scope::Type => 5,
        };
        let origin = self.links.iter().find(|link| link.origin)?;
        let mut best: Option<&Acknowledgement> = None;
        for ack in &origin.acknowledged_by {
            if best.is_none_or(|held| depth(ack.scope) > depth(held.scope)) {
                best = Some(ack);
            }
        }
        best.map(|ack| ack.reason.as_str())
    }

    /// Give the package being compiled `name` (and `id`), wherever the chain
    /// says "this package". What a build does once it knows its own name.
    pub fn named_own(&mut self, name: &str, id: Option<&str>) {
        let own = PackageRef::named(name, id.map(str::to_string));
        let name_it = |package: &mut PackageRef| {
            if package.is_own() {
                *package = own.clone();
            }
        };
        for hop in &mut self.hops {
            name_it(&mut hop.package);
        }
        for link in &mut self.links {
            name_it(&mut link.package);
        }
        match &mut self.cause {
            ChainCause::Encoding {
                declared_in: Some(package),
                ..
            } => name_it(package),
            ChainCause::Unseen {
                package: Some(package),
                ..
            } => name_it(package),
            _ => {}
        }
    }

    /// This chain as a dependency's own build saw it, taken into a package
    /// that names that dependency `package`: what was "this package" there is
    /// `package` here.
    pub fn rebased(mut self, package: &PackageRef) -> Chain {
        self.named_own(&package.name, package.id.as_deref());
        self
    }

    /// The tokens that pin this chain when it has no hops (core#317): the
    /// cause's ([`ChainCause::key`]), or for a value without a maximum or a
    /// depth that is written in an argument, a return or an error, each entry
    /// it is reached from (`Orders.send(note)`, `Orders.send return`), since
    /// the cause *is* that position. Empty for a chain with hops, which the
    /// hops pin, and for one that can't be accepted.
    pub fn pin_tokens(&self) -> Vec<String> {
        if !self.hops.is_empty() {
            return vec![];
        }
        let home = self
            .links
            .first()
            .map(|link| link.package.clone())
            .unwrap_or_else(PackageRef::own);
        if let Some(token) = self.cause.key(&home) {
            return vec![token];
        }
        match &self.cause {
            ChainCause::Unbounded { ty } | ChainCause::NoDepthLimit { ty } => {
                if self.entries.is_empty() {
                    vec![writable(ty)]
                } else {
                    self.entries.iter().map(|entry| writable(entry)).collect()
                }
            }
            _ => vec![],
        }
    }

    /// The hops as text, `a → b → c`.
    pub fn path(&self) -> String {
        self.hops
            .iter()
            .map(Hop::to_string)
            .collect::<Vec<_>>()
            .join(" → ")
    }
}

/// What a protocol's chains came to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Chains {
    pub chains: Vec<Chain>,
    /// There were more than [`MAX_CHAINS`]; these are the first ones found.
    pub truncated: bool,
}

impl Chains {
    /// The chains of one guarantee.
    pub fn of(&self, guarantee: Guarantee) -> impl Iterator<Item = &Chain> {
        self.chains
            .iter()
            .filter(move |chain| chain.guarantee == guarantee)
    }

    /// Add `chain`, merging its entries into an existing chain of the same
    /// path (and its acknowledgements, where one package acknowledges it in
    /// more than one place). `false` once [`MAX_CHAINS`] are held and `chain`
    /// is a new path.
    pub fn add(&mut self, chain: Chain) -> bool {
        if let Some(held) = self.chains.iter_mut().find(|held| held.same_path(&chain)) {
            for entry in chain.entries {
                if !held.entries.contains(&entry) {
                    held.entries.push(entry);
                }
            }
            for link in chain.links {
                match held.links.iter_mut().find(|l| l.package == link.package) {
                    Some(own) => {
                        own.asked |= link.asked;
                        for ack in link.acknowledged_by {
                            if !own.acknowledged_by.contains(&ack) {
                                own.acknowledged_by.push(ack);
                            }
                        }
                    }
                    None => held.links.push(link),
                }
            }
            return true;
        }
        if self.chains.len() >= MAX_CHAINS {
            self.truncated = true;
            return false;
        }
        self.chains.push(chain);
        true
    }
}

/// What a build knows of the chains behind a declaration another schema
/// declares, which a chain through that declaration continues with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tails {
    /// Each path from the declaration to a cause, as the schema's own
    /// package saw it ([`Chain::rebased`] onto the package that uses it).
    Seen(Chains),
    /// Not known: the declaration's package wasn't compiled by this build, or
    /// didn't say. Fail closed.
    Unseen {
        package: Option<PackageRef>,
        why: String,
    },
}
