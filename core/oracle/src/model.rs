//! A package graph, concretely: what the oracle reads and the renderer writes.
//!
//! Packages are `p0`, `p1`, ... and each depends only on lower ones, so the
//! graph is a DAG by construction. A package's schemas are `src/s0.ids`,
//! `src/s1.ids`, ...; every package has an `s0`, and a `use package::s0::T` names the
//! schema of the package it is written in; a schema holds structs and
//! protocols. Type and protocol names are unique across the whole graph
//! (`P1S0T2`, `P1S0Q0`): an acceptance names a protocol and nothing else.
//!
//! Types are ordered by `(package, schema, struct)`. A plain (non-array)
//! reference only goes to a lower one, and one through an array goes anywhere
//! the schema can see, so every cycle runs through a `[max N]` array, which
//! can be empty: no struct is infinite (`validation::struct-cycle`), and
//! recursion, a cycle, is always possible.

use std::collections::{BTreeMap, BTreeSet};

/// The guarantees core implements a rule for today.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum G {
    SchemaAgreement,
    WireAgreement,
    WireConformance,
    VersionHonesty,
    BoundedSize,
}

impl G {
    pub const ALL: [G; 5] = [
        G::SchemaAgreement,
        G::WireAgreement,
        G::WireConformance,
        G::VersionHonesty,
        G::BoundedSize,
    ];

    /// The written id.
    pub fn name(self) -> &'static str {
        match self {
            G::SchemaAgreement => "schema_agreement",
            G::WireAgreement => "wire_agreement",
            G::WireConformance => "wire_conformance",
            G::VersionHonesty => "version_honesty",
            G::BoundedSize => "bounded_size",
        }
    }
}

/// A key in a keyed acknowledgement: a guarantee's id, or a misspelling of one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Key {
    Guarantee(G),
    /// `bounded_sise`: no guarantee's id.
    Unknown,
}

/// How a reason is given: one for everything (`"why"`), or one per guarantee.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ack {
    Plain,
    Keyed(BTreeSet<Key>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Handshake {
    /// Nothing written: a protocol takes its package's, a package `comline.handshake@1`.
    #[default]
    Default,
    None,
    Comline1,
}

/// A marker below the protocol, which can only be about `bounded_size`: the
/// plain form (`@unverified = "..."`) or the keyed one
/// (`@unverified(bounded_size = "...")`). Either names it, so either covers
/// what it is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Inner {
    Plain,
    Keyed,
}

/// Where a marker is, which is also what makes its reason its own: every
/// marker the graph renders says `reason()`, so a chain's acknowledgement can
/// be told from any other marker's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Site {
    /// The protocol's own `@unverified`.
    Protocol(ProtocolId),
    /// On its function (a protocol has one, `f`).
    Function(ProtocolId),
    /// On argument `a<n>`.
    Argument(ProtocolId, usize),
    /// On field `f<n>` of a struct.
    Field(TypeId, usize),
    /// On the struct.
    Type(TypeId),
}

impl Site {
    pub fn reason(&self) -> String {
        match self {
            Site::Protocol(p) => format!("m-p{}s{}q{}", p.pkg, p.schema, p.idx),
            Site::Function(p) => format!("m-p{}s{}q{}f", p.pkg, p.schema, p.idx),
            Site::Argument(p, n) => format!("m-p{}s{}q{}a{n}", p.pkg, p.schema, p.idx),
            Site::Field(t, n) => format!("m-p{}s{}t{}f{n}", t.pkg, t.schema, t.idx),
            Site::Type(t) => format!("m-p{}s{}t{}", t.pkg, t.schema, t.idx),
        }
    }

    /// The package the marker is in.
    pub fn pkg(&self) -> usize {
        match self {
            Site::Protocol(p) | Site::Function(p) | Site::Argument(p, _) => p.pkg,
            Site::Field(t, _) | Site::Type(t) => t.pkg,
        }
    }
}

/// A struct, by where it is declared; `Ord` is the order references follow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TypeId {
    pub pkg: usize,
    pub schema: usize,
    pub idx: usize,
}

/// A protocol, by where it is declared.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ProtocolId {
    pub pkg: usize,
    pub schema: usize,
    pub idx: usize,
}

/// A type as a field or an argument holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ty {
    /// `char[max 64]`, or `string`.
    Str { bounded: bool },
    /// `u8[max 16]`, or `u8[]`.
    Bytes { bounded: bool },
    /// `T`, or `T[max 4]`.
    Struct { of: TypeId, array: bool },
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Struct {
    /// `@max_depth = 4`.
    pub max_depth: bool,
    pub fields: Vec<Ty>,
    /// A marker on the struct.
    pub mark: Option<Inner>,
    /// A marker on each field, by position; a field past the end has none.
    pub field_marks: Vec<Option<Inner>>,
}

impl Struct {
    pub fn field_mark(&self, field: usize) -> Option<Inner> {
        self.field_marks.get(field).copied().flatten()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Protocol {
    pub handshake: Handshake,
    /// `@unverified`.
    pub marker: Option<Ack>,
    /// The arguments of its one function.
    pub args: Vec<Ty>,
    /// A marker on its function.
    pub function_mark: Option<Inner>,
    /// A marker on each argument, by position; one past the end has none.
    pub arg_marks: Vec<Option<Inner>>,
}

impl Protocol {
    pub fn arg_mark(&self, arg: usize) -> Option<Inner> {
        self.arg_marks.get(arg).copied().flatten()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Schema {
    pub structs: Vec<Struct>,
    pub protocols: Vec<Protocol>,
}

/// One chain as a consumer's acceptance pins it (core#317): the hops, each as
/// core prints it (`p0::s0::P0S0T1.f2`), or, for a chain with none, one quoted
/// token: the setting (`wire.handshake = none`, `@handshake = none`) or, for a value
/// written in an argument, the entry (`P0S0Q0.f(a1)`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Pin {
    Hops(Vec<String>),
    Cause(String),
}

impl Pin {
    /// As `config.idp` writes it.
    pub fn written(&self) -> String {
        match self {
            Pin::Hops(hops) => format!("[{}]", hops.join(", ")),
            Pin::Cause(token) => format!("[\"{token}\"]"),
        }
    }
}

/// What a consumer pins of one protocol: each guarantee with its chains, in the
/// order written.
pub type Pins = BTreeMap<G, Vec<Pin>>;

/// A dependency, and what the package accepts of it: protocol name to the
/// guarantees, in the order written (the set form of format 3), or, where the
/// protocol is in `pinned`, to the chains (which wins).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dep {
    pub on: usize,
    pub accepts: BTreeMap<String, Vec<G>>,
    pub pinned: BTreeMap<String, Pins>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Package {
    /// `settings = { annotations = { unverified = { allowed = true } } }`.
    pub gate: bool,
    /// `wire = { handshake = ... }` in config.idp.
    pub handshake: Handshake,
    /// `unverified = ...` in config.idp.
    pub unverified: Option<Ack>,
    pub schemas: Vec<Schema>,
    pub deps: Vec<Dep>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Model {
    pub packages: Vec<Package>,
}

impl Model {
    /// The package the build starts from: the last, which nothing depends on.
    pub fn root(&self) -> usize {
        self.packages.len() - 1
    }

    pub fn strukt(&self, id: TypeId) -> &Struct {
        &self.packages[id.pkg].schemas[id.schema].structs[id.idx]
    }

    pub fn protocol(&self, id: ProtocolId) -> &Protocol {
        &self.packages[id.pkg].schemas[id.schema].protocols[id.idx]
    }

    /// Every protocol of the packages in `pkgs`, in `ProtocolId` order.
    pub fn protocols_of(&self, pkgs: &BTreeSet<usize>) -> Vec<ProtocolId> {
        let mut out = vec![];
        for &pkg in pkgs {
            for (schema, s) in self.packages[pkg].schemas.iter().enumerate() {
                out.extend((0..s.protocols.len()).map(|idx| ProtocolId { pkg, schema, idx }));
            }
        }
        out
    }

    /// The package `root` and everything it depends on, however far.
    pub fn closure(&self, root: usize) -> BTreeSet<usize> {
        let mut seen = BTreeSet::from([root]);
        let mut work = vec![root];
        while let Some(pkg) = work.pop() {
            for dep in &self.packages[pkg].deps {
                if seen.insert(dep.on) {
                    work.push(dep.on);
                }
            }
        }
        seen
    }

    pub fn type_name(&self, id: TypeId) -> String {
        format!("P{}S{}T{}", id.pkg, id.schema, id.idx)
    }

    pub fn protocol_name(&self, id: ProtocolId) -> String {
        format!("P{}S{}Q{}", id.pkg, id.schema, id.idx)
    }
}

// ---- Rendering ----

/// The reason the package's `unverified` gives; a marker's is its [`Site`]'s.
const REASON: &str = "because";

/// The `id` of package `p<pkg>`: 32 lowercase hex digits, fixed.
pub fn package_id(pkg: usize) -> String {
    format!("{:032x}", 0x00c0_ffee_0000_0000_u128 + pkg as u128)
}

fn ty_text(m: &Model, ty: &Ty) -> String {
    match ty {
        Ty::Str { bounded: true } => "char[max 64]".into(),
        Ty::Str { bounded: false } => "string".into(),
        Ty::Bytes { bounded: true } => "u8[max 16]".into(),
        Ty::Bytes { bounded: false } => "u8[]".into(),
        Ty::Struct { of, array: false } => m.type_name(*of),
        Ty::Struct { of, array: true } => format!("{}[max 4]", m.type_name(*of)),
    }
}

fn key_text(key: &Key) -> &'static str {
    match key {
        Key::Guarantee(g) => g.name(),
        Key::Unknown => "bounded_sise",
    }
}

/// A marker below the protocol, as written.
fn inner_text(mark: Inner, site: &Site) -> String {
    match mark {
        Inner::Plain => format!("@unverified = \"{}\"", site.reason()),
        Inner::Keyed => format!("@unverified(bounded_size = \"{}\")", site.reason()),
    }
}

fn handshake_text(h: Handshake) -> Option<&'static str> {
    match h {
        Handshake::Default => None,
        Handshake::None => Some("\"none\""),
        Handshake::Comline1 => Some("\"comline.handshake@1\""),
    }
}

impl Model {
    /// The package's files as `(path relative to the graph's directory, text)`:
    /// `p0/config.idp`, `p0/src/s0.ids`, ...
    pub fn files(&self) -> Vec<(String, String)> {
        self.render(false)
    }

    /// [`files`](Self::files), with each package's `id` ([`package_id`]) in
    /// its config: a build writes a random one into a package that has none,
    /// which a history built twice can't have.
    pub fn files_with_ids(&self) -> Vec<(String, String)> {
        self.render(true)
    }

    fn render(&self, ids: bool) -> Vec<(String, String)> {
        let mut files = vec![];
        for (pkg, package) in self.packages.iter().enumerate() {
            files.push((format!("p{pkg}/config.idp"), self.config_text(pkg, ids)));
            for schema in 0..package.schemas.len() {
                files.push((format!("p{pkg}/src/s{schema}.ids"), self.schema_text(pkg, schema)));
            }
        }
        files
    }

    /// All of it as one text, for a failure message.
    pub fn describe(&self) -> String {
        self.files().iter().map(|(path, text)| format!("--- {path}\n{text}")).collect::<Vec<_>>().join("\n")
    }

    fn config_text(&self, pkg: usize, ids: bool) -> String {
        let package = &self.packages[pkg];
        let mut out = format!("congregation p{pkg}\n");
        if ids {
            out += &format!("id = \"{}\"\n", package_id(pkg));
        }
        out += "specification_version = 1\n";
        if let Some(h) = handshake_text(package.handshake) {
            out += &format!("wire = {{ handshake = {h} }}\n");
        }
        match &package.unverified {
            None => {}
            Some(Ack::Plain) => out += &format!("unverified = \"{REASON}\"\n"),
            Some(Ack::Keyed(keys)) => {
                out += "unverified = {\n";
                for key in keys {
                    out += &format!("    {} = \"{REASON}\"\n", key_text(key));
                }
                out += "}\n";
            }
        }
        if package.gate {
            out += "settings = { annotations = { unverified = { allowed = true } } }\n";
        }
        if !package.deps.is_empty() {
            out += "dependencies = {\n";
            for dep in &package.deps {
                out += &format!("    p{} = {{\n        path = \"../p{}\"\n", dep.on, dep.on);
                if !dep.accepts.is_empty() || !dep.pinned.is_empty() {
                    let mut each: BTreeMap<&String, String> = BTreeMap::new();
                    for (name, set) in &dep.accepts {
                        let set: Vec<String> =
                            set.iter().map(|g| format!("\"{}\"", g.name())).collect();
                        each.insert(name, format!("{name} = [{}]", set.join(", ")));
                    }
                    for (name, pins) in &dep.pinned {
                        let chains: Vec<String> = pins
                            .iter()
                            .map(|(g, chains)| {
                                let chains: Vec<String> = chains.iter().map(Pin::written).collect();
                                format!("{} = [{}]", g.name(), chains.join(", "))
                            })
                            .collect();
                        each.insert(name, format!("{name} = {{ {} }}", chains.join(" ")));
                    }
                    let each: Vec<String> = each.into_values().collect();
                    out += &format!("        accept_unverified = {{ {} }}\n", each.join(" "));
                }
                out += "    }\n";
            }
            out += "}\n";
        }
        out
    }

    fn schema_text(&self, pkg: usize, schema: usize) -> String {
        let s = &self.packages[pkg].schemas[schema];

        // A `use` for each type another schema declares.
        let mut uses = BTreeSet::new();
        let tys = s.structs.iter().flat_map(|st| &st.fields).chain(s.protocols.iter().flat_map(|p| &p.args));
        for ty in tys {
            if let Ty::Struct { of, .. } = ty {
                if (of.pkg, of.schema) != (pkg, schema) {
                    let path = if of.pkg == pkg { format!("package::s{}", of.schema) } else { format!("p{}::s{}", of.pkg, of.schema) };
                    uses.insert(format!("use {path}::{}\n", self.type_name(*of)));
                }
            }
        }
        let mut out: String = uses.into_iter().collect();
        if !out.is_empty() {
            out.push('\n');
        }

        for (idx, st) in s.structs.iter().enumerate() {
            let id = TypeId { pkg, schema, idx };
            if st.max_depth {
                out += "@max_depth = 4\n";
            }
            if let Some(mark) = st.mark {
                out += &format!("{}\n", inner_text(mark, &Site::Type(id)));
            }
            out += &format!("struct {} {{\n", self.type_name(id));
            for (f, ty) in st.fields.iter().enumerate() {
                if let Some(mark) = st.field_mark(f) {
                    out += &format!("    {}\n", inner_text(mark, &Site::Field(id, f)));
                }
                out += &format!("    f{f}: {}\n", ty_text(self, ty));
            }
            out += "}\n\n";
        }

        for (idx, p) in s.protocols.iter().enumerate() {
            if let Some(h) = handshake_text(p.handshake) {
                out += &format!("@handshake = {h}\n");
            }
            let id = ProtocolId { pkg, schema, idx };
            let why = Site::Protocol(id).reason();
            match &p.marker {
                None => {}
                Some(Ack::Plain) => out += &format!("@unverified = \"{why}\"\n"),
                Some(Ack::Keyed(keys)) => {
                    let each: Vec<String> = keys.iter().map(|k| format!("{} = \"{why}\"", key_text(k))).collect();
                    out += &format!("@unverified = {{ {} }}\n", each.join(", "));
                }
            }
            let args: Vec<String> = p
                .args
                .iter()
                .enumerate()
                .map(|(a, ty)| match p.arg_mark(a) {
                    Some(mark) => format!("{} a{a}: {}", inner_text(mark, &Site::Argument(id, a)), ty_text(self, ty)),
                    None => format!("a{a}: {}", ty_text(self, ty)),
                })
                .collect();
            let function = match p.function_mark {
                Some(mark) => format!("    {}\n    function", inner_text(mark, &Site::Function(id))),
                None => "    function".to_string(),
            };
            out += &format!("protocol {} {{\n{function} f({});\n}}\n\n", self.protocol_name(id), args.join(", "));
        }
        out
    }
}
