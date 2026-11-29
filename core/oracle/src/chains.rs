//! Chains: the path from a protocol, through the types it reaches and the
//! packages they are in, to each position without a maximum (core#314), worked
//! out by a plain depth-first search and nothing else.
//!
//! The rules, each where the proposal states it (docs#162, *Granular
//! `@unverified`*, "Chains: once per package, never inherited"):
//!
//! - **A path is a chain.** A diamond is two chains. Two arguments that reach
//!   the same hops to the same cause are one.
//! - **A marker acknowledges what is reached through the element it is on.**
//!   On a protocol, its function, an argument, a field or a struct; plain, or
//!   keyed with `bounded_size`; a protocol's keyed marker that doesn't name
//!   `bounded_size` acknowledges nothing of it.
//! - **Each package acknowledges once, anywhere on its part of the path.** A
//!   path is acknowledged in a package when some marker of that package is on
//!   it. Another package's marker is no use to it, the origin's included, and a
//!   marker never takes a cause off the path.
//! - **A package may also acknowledge through a protocol of its own that
//!   reaches the type** ("on the type, the field, or a protocol reaching it"),
//!   which is how a package that wrote no marker where the chain passes it has
//!   still acknowledged for the packages that use the type.
//! - **Where a build is judged** (what must be acknowledged for it to
//!   succeed): every path from a protocol of a schema to a cause, in that
//!   protocol's package; and each position of a struct that no protocol of its
//!   schema reaches, which another package can use, from the struct on.
//!
//! Nothing here reads core. [`allowed`] says which markers core may credit a
//! link to, which is a bound, not a prediction: core credits the innermost
//! marker of each path, and every path that passes the same place adds one.

use std::collections::BTreeSet;

use crate::model::*;

/// What a position holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Cause {
    /// A string without a maximum.
    Str,
    /// A list of bytes without a maximum.
    Bytes,
    /// A struct that can contain itself, with no `@max_depth`.
    NoDepthLimit,
}

/// One declaration a chain passes through: the struct, and the field it leaves
/// through (none for the struct itself, where a cause is its depth).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Hop {
    pub ty: TypeId,
    pub field: Option<usize>,
}

/// A path from a protocol to a cause, with the markers on it that name
/// `bounded_size`, outermost first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Path {
    pub hops: Vec<Hop>,
    pub cause: Cause,
    pub marks: Vec<Site>,
}

impl Path {
    /// The marker of package `pkg` on it, if there is one.
    pub fn marked_in(&self, pkg: usize) -> bool {
        self.marks.iter().any(|site| site.pkg() == pkg)
    }
}

/// A chain as the check compares it: what it is, not who acknowledged it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Chain {
    pub hops: Vec<Hop>,
    pub cause: Cause,
}

fn of(ty: &Ty) -> Option<TypeId> {
    match ty {
        Ty::Struct { of, .. } => Some(*of),
        _ => None,
    }
}

fn value_cause(ty: &Ty) -> Option<Cause> {
    match ty {
        Ty::Str { bounded: false } => Some(Cause::Str),
        Ty::Bytes { bounded: false } => Some(Cause::Bytes),
        _ => None,
    }
}

/// Every struct reachable from `id` by following fields, however far.
fn reachable(m: &Model, id: TypeId) -> BTreeSet<TypeId> {
    let mut seen = BTreeSet::new();
    let mut work: Vec<TypeId> = m.strukt(id).fields.iter().filter_map(of).collect();
    while let Some(next) = work.pop() {
        if seen.insert(next) {
            work.extend(m.strukt(next).fields.iter().filter_map(of));
        }
    }
    seen
}

/// A struct that contains itself, through a list, and says no `@max_depth`.
pub fn no_depth_limit(m: &Model, id: TypeId) -> bool {
    !m.strukt(id).max_depth && reachable(m, id).contains(&id)
}

/// Every path from the struct `id` to a cause, starting at it: its own
/// positions, then each struct a field names (the one it is on is not
/// followed again, which is how a cycle ends).
pub fn from_struct(m: &Model, id: TypeId) -> Vec<Path> {
    fn walk(m: &Model, id: TypeId, stack: &mut Vec<TypeId>, out: &mut Vec<Path>) {
        let st = m.strukt(id);
        let on_struct: Vec<Site> = st.mark.iter().map(|_| Site::Type(id)).collect();
        stack.push(id);
        if no_depth_limit(m, id) {
            out.push(Path {
                hops: vec![Hop {
                    ty: id,
                    field: None,
                }],
                cause: Cause::NoDepthLimit,
                marks: on_struct.clone(),
            });
        }
        for (k, ty) in st.fields.iter().enumerate() {
            let hop = Hop {
                ty: id,
                field: Some(k),
            };
            let mut marks = on_struct.clone();
            marks.extend(st.field_mark(k).map(|_| Site::Field(id, k)));
            if let Some(cause) = value_cause(ty) {
                out.push(Path {
                    hops: vec![hop],
                    cause,
                    marks,
                });
            } else if let Some(next) = of(ty).filter(|next| !stack.contains(next)) {
                let mut below = vec![];
                walk(m, next, stack, &mut below);
                for sub in below {
                    let mut hops = vec![hop];
                    hops.extend(sub.hops);
                    let mut all = marks.clone();
                    all.extend(sub.marks);
                    out.push(Path {
                        hops,
                        cause: sub.cause,
                        marks: all,
                    });
                }
            }
        }
        stack.pop();
    }
    let mut out = vec![];
    walk(m, id, &mut vec![], &mut out);
    out
}

/// The markers on protocol `p` that cover `bounded_size`: its own, if it is
/// plain or keyed with it.
fn protocol_marks(m: &Model, p: ProtocolId) -> Vec<Site> {
    let names = match &m.protocol(p).marker {
        None => false,
        Some(Ack::Plain) => true,
        Some(Ack::Keyed(keys)) => keys.contains(&Key::Guarantee(G::BoundedSize)),
    };
    names.then_some(Site::Protocol(p)).into_iter().collect()
}

/// Every path from argument `arg` of protocol `p` to a cause.
pub fn from_argument(m: &Model, p: ProtocolId, arg: usize) -> Vec<Path> {
    let protocol = m.protocol(p);
    let ty = &protocol.args[arg];
    let mut prefix = protocol_marks(m, p);
    prefix.extend(protocol.function_mark.map(|_| Site::Function(p)));
    prefix.extend(protocol.arg_mark(arg).map(|_| Site::Argument(p, arg)));
    if let Some(cause) = value_cause(ty) {
        return vec![Path {
            hops: vec![],
            cause,
            marks: prefix,
        }];
    }
    let Some(id) = of(ty) else { return vec![] };
    from_struct(m, id)
        .into_iter()
        .map(|sub| {
            let mut marks = prefix.clone();
            marks.extend(sub.marks);
            Path {
                hops: sub.hops,
                cause: sub.cause,
                marks,
            }
        })
        .collect()
}

/// Every path from protocol `p` to a cause.
pub fn from_protocol(m: &Model, p: ProtocolId) -> Vec<Path> {
    (0..m.protocol(p).args.len())
        .flat_map(|arg| from_argument(m, p, arg))
        .collect()
}

/// The chains of protocol `p`, each once, in the order a depth-first search
/// finds them.
pub fn chains(m: &Model, p: ProtocolId) -> Vec<Chain> {
    let mut out: Vec<Chain> = vec![];
    for path in from_protocol(m, p) {
        let chain = Chain {
            hops: path.hops,
            cause: path.cause,
        };
        if !out.contains(&chain) {
            out.push(chain);
        }
    }
    out
}

/// A hop as core prints it: `p0::s0::P0S0T1.f2`.
pub fn hop_text(m: &Model, hop: &Hop) -> String {
    let at = hop.ty;
    let member = hop.field.map(|k| format!(".f{k}")).unwrap_or_default();
    format!("p{}::s{}::{}{member}", at.pkg, at.schema, m.type_name(at))
}

/// The package a chain's cause is in: the last hop's, or the protocol's where
/// the cause is in an argument.
pub fn origin_pkg(chain: &Chain, p: ProtocolId) -> usize {
    chain.hops.last().map_or(p.pkg, |hop| hop.ty.pkg)
}

/// The packages a chain passes through, in order, from the protocol's.
pub fn packages(chain: &Chain, p: ProtocolId) -> Vec<usize> {
    let mut out = vec![p.pkg];
    for hop in &chain.hops {
        if out.last() != Some(&hop.ty.pkg) {
            out.push(hop.ty.pkg);
        }
    }
    out
}

/// Every struct reached by a protocol of its own schema, by following fields
/// that name a struct of that schema: what no other position of the schema
/// has to answer for itself.
fn reached_in_schema(m: &Model, pkg: usize, schema: usize) -> BTreeSet<TypeId> {
    let mut seen = BTreeSet::new();
    let mut work: Vec<TypeId> = vec![];
    for q in &m.packages[pkg].schemas[schema].protocols {
        work.extend(
            q.args
                .iter()
                .filter_map(of)
                .filter(|id| (id.pkg, id.schema) == (pkg, schema)),
        );
    }
    while let Some(id) = work.pop() {
        if seen.insert(id) {
            work.extend(
                m.strukt(id)
                    .fields
                    .iter()
                    .filter_map(of)
                    .filter(|t| (t.pkg, t.schema) == (pkg, schema)),
            );
        }
    }
    seen
}

/// Where a path first leaves the schema it starts in, as core names the
/// position that holds the cause or names the type that does: the last hop of
/// the run of hops in that schema, else the protocol's argument.
fn position(m: &Model, start: (usize, usize), path: &Path, argument: String) -> String {
    let run = path
        .hops
        .iter()
        .take_while(|h| (h.ty.pkg, h.ty.schema) == start)
        .last();
    match run {
        Some(Hop { ty, field: Some(k) }) => format!("struct `{}`, field `f{k}`", m.type_name(*ty)),
        Some(Hop { ty, field: None }) => {
            format!("struct `{}` can contain itself", m.type_name(*ty))
        }
        None => argument,
    }
}

/// What a build of package `pkg` fails to acknowledge: the position of each
/// path that has no marker of the package on it, where a build has to.
///
/// - From each protocol of each schema: every path to a cause.
/// - From each struct no protocol of its schema reaches, each position of its
///   own (a field that holds a value without a maximum, or names a struct
///   another schema declares that does, or the struct's depth), followed into
///   the other schema's struct. Its own marker is the struct's, and the field's.
pub fn unacknowledged(m: &Model, pkg: usize) -> Vec<String> {
    let mut out = vec![];
    for (schema, s) in m.packages[pkg].schemas.iter().enumerate() {
        for (idx, q) in s.protocols.iter().enumerate() {
            let p = ProtocolId { pkg, schema, idx };
            for arg in 0..q.args.len() {
                for path in from_argument(m, p, arg) {
                    if !path.marked_in(pkg) {
                        let at = format!(
                            "protocol `{}`, function `f`, argument `a{arg}`",
                            m.protocol_name(p)
                        );
                        out.push(position(m, (pkg, schema), &path, at));
                    }
                }
            }
        }
        let reached = reached_in_schema(m, pkg, schema);
        for (idx, st) in s.structs.iter().enumerate() {
            let id = TypeId { pkg, schema, idx };
            if reached.contains(&id) {
                continue;
            }
            let on_struct: Vec<Site> = st.mark.iter().map(|_| Site::Type(id)).collect();
            if no_depth_limit(m, id) && on_struct.is_empty() {
                out.push(format!("struct `{}` can contain itself", m.type_name(id)));
            }
            for (k, ty) in st.fields.iter().enumerate() {
                let mut marks = on_struct.clone();
                marks.extend(st.field_mark(k).map(|_| Site::Field(id, k)));
                let paths: Vec<Vec<Site>> = if value_cause(ty).is_some() {
                    vec![marks.clone()]
                } else {
                    // Only a struct another schema declares is this position's
                    // to answer for; one of this schema is its own position's.
                    match of(ty).filter(|t| (t.pkg, t.schema) != (pkg, schema)) {
                        Some(foreign) => from_struct(m, foreign)
                            .into_iter()
                            .map(|sub| {
                                let mut all = marks.clone();
                                all.extend(sub.marks);
                                all
                            })
                            .collect(),
                        None => vec![],
                    }
                };
                if paths
                    .iter()
                    .any(|marks| !marks.iter().any(|site| site.pkg() == pkg))
                {
                    out.push(format!("struct `{}`, field `f{k}`", m.type_name(id)));
                }
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

/// Whether a protocol of package `q` reaches the cause `chain` ends at: some
/// path from one of its protocols ends in the same position (the last hop and
/// what is there), by whatever hops. A package is asked about a chain when one
/// does (docs#203): the package of the protocol the chain starts at always is,
/// and so is each package further on whose own protocol reaches the cause, and
/// one whose types lie on the chain and none of whose protocols reach the
/// cause is not.
pub fn asked(m: &Model, p: ProtocolId, chain: &Chain, q: usize) -> bool {
    if q == p.pkg {
        return true;
    }
    m.protocols_of(&BTreeSet::from([q]))
        .into_iter()
        .any(|protocol| {
            from_protocol(m, protocol)
                .iter()
                .any(|path| same_position(&path.hops, path.cause, chain))
        })
}

/// Whether a path ends where `chain` does: the same last hop, the same cause.
fn same_position(hops: &[Hop], cause: Cause, chain: &Chain) -> bool {
    cause == chain.cause && hops.last() == chain.hops.last() && !hops.is_empty()
}

/// The markers a chain of protocol `p` may be credited to in package `q`: a
/// bound on what core says, since it credits the innermost marker of each path.
/// The markers of `q` on this chain's own path; on a path from a protocol of
/// `q` that reaches the same cause by whatever route ("or a protocol reaching
/// it"); and on a path from a struct of `q` that ends in the hops `q` has in
/// this chain (the struct saying it for whoever uses it). Never another
/// package's, and never a marker on something else under the same type.
pub fn allowed(m: &Model, p: ProtocolId, chain: &Chain, q: usize) -> BTreeSet<Site> {
    // This chain's own path: whatever of the package's is on it, which for a
    // package the chain names no hop of is the protocol's, function's and
    // argument's.
    let mut sites: BTreeSet<Site> = from_protocol(m, p)
        .into_iter()
        .filter(|path| path.hops == chain.hops && path.cause == chain.cause)
        .flat_map(|path| path.marks)
        .filter(|site| site.pkg() == q)
        .collect();
    for protocol in m.protocols_of(&BTreeSet::from([q])) {
        for path in from_protocol(m, protocol) {
            if same_position(&path.hops, path.cause, chain) {
                sites.extend(path.marks.iter().filter(|site| site.pkg() == q).copied());
            }
        }
    }
    let suffixes: Vec<&[Hop]> = (0..chain.hops.len())
        .filter(|i| chain.hops[*i].ty.pkg == q)
        .map(|i| &chain.hops[i..])
        .collect();
    for (schema, s) in m.packages[q].schemas.iter().enumerate() {
        for idx in 0..s.structs.len() {
            for path in from_struct(
                m,
                TypeId {
                    pkg: q,
                    schema,
                    idx,
                },
            ) {
                if path.cause == chain.cause
                    && suffixes.iter().any(|suffix| path.hops.ends_with(suffix))
                {
                    sites.extend(path.marks.iter().filter(|site| site.pkg() == q).copied());
                }
            }
        }
    }
    sites
}
