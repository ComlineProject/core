//! The chains to each cause of `bounded_size` (core#314): the path from a
//! protocol, through the types it reaches and the packages they are in, to
//! each position without a maximum.
//!
//! The judgement in the parent module walks each position once per set of
//! markers it is reached under, which is enough to say whether a cause is
//! acknowledged and not to list every path. This finds every path (a diamond
//! is two), up to [`MAX_CHAINS`] a protocol or declaration, beside it, and
//! never changes what it judges:
//!
//! - A path ends at a position with a cause. A value or a depth with no limit
//!   ends the chain; a type another schema declares continues with what that
//!   schema recorded ([`Tails`]), which is its own package's chains from the
//!   type on.
//! - The markers on the path say which of this package's markers acknowledges
//!   it: the innermost one, as the judgement credits it, or what another
//!   schema of the package acknowledged ([`Foreign::Acknowledged`]).
//! - A declaration's chains are found twice and merged: from the declaration
//!   itself (the markers on it and under it), and as the end of each
//!   protocol's path through it, so that a protocol of this package reaching
//!   the type acknowledges it for a package that uses the type, as the
//!   proposal says ("on the type, the field, or a protocol reaching it").

use std::collections::HashMap;

use super::{acknowledgement, Cause, Foreign, Model, LEGACY};
use crate::schema::ir::frozen::unit::Guarantee;
use crate::schema::ir::unverified::chain::{
    Chain, ChainCause, Chains, Hop, PackageLink, PackageRef, Tails,
};
use crate::schema::ir::unverified::Acknowledgement;

use super::ChainsOutcome;

pub(super) fn compute(
    model: &Model,
    foreign: &dyn Fn(&str) -> Foreign,
    tails: &dyn Fn(&str) -> Tails,
) -> ChainsOutcome {
    let mut out = ChainsOutcome::default();
    // Nothing to find in the common package: no position without a maximum.
    if !model.elems.iter().any(|elem| elem.cause.is_some()) {
        return out;
    }

    let live = live_declarations(model);
    let names: HashMap<usize, &str> = model
        .index
        .iter()
        .map(|(name, &decl)| (decl, name.as_str()))
        .collect();
    let mut walk = Enumerate {
        model,
        foreign,
        tails,
        live: &live,
        hops: vec![],
        cover: vec![],
        on_path: vec![],
        starts: vec![],
        entry: None,
        found: Chains::default(),
        declarations: HashMap::new(),
    };

    for protocol in &model.protocols {
        walk.found = Chains::default();
        let mut cover: Vec<usize> = vec![];
        if protocol.legacy {
            cover.push(LEGACY);
        }
        cover.extend(protocol.mark);
        for function in &protocol.functions {
            walk.cover = cover.clone();
            walk.cover.extend(function.mark);
            for &elem in &function.elems {
                walk.elem(elem, true);
            }
        }
        if !walk.found.chains.is_empty() || walk.found.truncated {
            out.protocols
                .insert(protocol.name.clone(), std::mem::take(&mut walk.found));
        }
    }

    // A declaration from itself: what is under it and the markers there.
    for (decl, &is_live) in live.iter().enumerate() {
        if !is_live {
            continue;
        }
        walk.found = Chains::default();
        walk.cover = vec![];
        walk.hops = vec![];
        walk.entry = None;
        walk.decl(decl, false);
        let found = std::mem::take(&mut walk.found);
        let held = walk.declarations.entry(decl).or_default();
        held.truncated |= found.truncated;
        for chain in found.chains {
            held.add(chain);
        }
    }

    for (decl, chains) in walk.declarations {
        if let Some(name) = names.get(&decl) {
            out.declarations.insert((*name).to_string(), chains);
        }
    }
    out
}

/// The declarations from which some position without a maximum is reached.
fn live_declarations(model: &Model) -> Vec<bool> {
    let mut live = vec![false; model.decls.len()];
    loop {
        let mut changed = false;
        for (decl, held) in model.decls.iter().enumerate() {
            if !live[decl] && held.elems.iter().any(|&elem| elem_live(model, &live, elem)) {
                live[decl] = true;
                changed = true;
            }
        }
        if !changed {
            return live;
        }
    }
}

fn elem_live(model: &Model, live: &[bool], elem: usize) -> bool {
    let elem = &model.elems[elem];
    elem.cause.is_some()
        || elem
            .names
            .iter()
            .any(|name| model.index.get(name).is_some_and(|&decl| live[decl]))
}

struct Enumerate<'a> {
    model: &'a Model,
    foreign: &'a dyn Fn(&str) -> Foreign,
    tails: &'a dyn Fn(&str) -> Tails,
    live: &'a [bool],
    /// The path so far, and the markers on it.
    hops: Vec<Hop>,
    cover: Vec<usize>,
    /// The declarations on it, so a cycle isn't followed, and where each one's
    /// hops start.
    on_path: Vec<usize>,
    starts: Vec<(usize, usize)>,
    /// Where a protocol reached the path from.
    entry: Option<String>,
    /// What this root (a protocol, a declaration) has found.
    found: Chains,
    /// Each declaration's chains, from the paths through it.
    declarations: HashMap<usize, Chains>,
}

impl Enumerate<'_> {
    fn stop(&self) -> bool {
        self.found.truncated
    }

    /// `through_protocol` says the path starts at a protocol, so the chains
    /// it ends in are credited to the declarations it passed through.
    fn elem(&mut self, id: usize, through_protocol: bool) {
        if self.stop() || !elem_live(self.model, self.live, id) {
            return;
        }
        let model = self.model;
        let elem = &model.elems[id];
        let (hops, cover, entry) = (self.hops.len(), self.cover.len(), self.entry.clone());
        self.cover.extend(elem.mark);
        if let Some((ty, member)) = &elem.hop {
            self.hops.push(Hop {
                package: PackageRef::own(),
                namespace: model.namespace.clone(),
                ty: ty.clone(),
                member: member.clone(),
            });
        }
        if elem.entry.is_some() {
            self.entry = elem.entry.clone();
        }
        if elem.cause.is_some() {
            self.reached(id, through_protocol);
        }
        for name in &elem.names {
            if let Some(&decl) = model.index.get(name) {
                self.decl(decl, through_protocol);
            }
        }
        self.hops.truncate(hops);
        self.cover.truncate(cover);
        self.entry = entry;
    }

    fn decl(&mut self, decl: usize, through_protocol: bool) {
        if self.stop() || !self.live[decl] || self.on_path.contains(&decl) {
            return;
        }
        let model = self.model;
        let (cover, starts) = (self.cover.len(), self.starts.len());
        self.cover.extend(model.decls[decl].mark);
        self.on_path.push(decl);
        self.starts.push((decl, self.hops.len()));
        for &elem in &model.decls[decl].elems {
            self.elem(elem, through_protocol);
        }
        self.starts.truncate(starts);
        self.on_path.pop();
        self.cover.truncate(cover);
    }

    /// The path has reached position `id`, which has a cause.
    fn reached(&mut self, id: usize, through_protocol: bool) {
        let model = self.model;
        let elem = &model.elems[id];
        let Some(cause) = &elem.cause else { return };

        let own = PackageLink {
            package: PackageRef::own(),
            acknowledged_by: self.credit(id),
            origin: false,
        };
        let origin = |mut link: PackageLink| {
            link.origin = true;
            link
        };
        // What the chain continues with: nothing, for a position that holds
        // the cause, or each path another schema recorded.
        let ends: Vec<(Vec<Hop>, ChainCause, Vec<PackageLink>)> = match cause {
            Cause::Value(ty) => vec![(
                vec![],
                ChainCause::Unbounded { ty: ty.clone() },
                vec![origin(own)],
            )],
            Cause::Depth => vec![(
                vec![],
                ChainCause::NoDepthLimit {
                    ty: elem.segment.clone(),
                },
                vec![origin(own)],
            )],
            Cause::Foreign(name) => match (self.tails)(name) {
                Tails::Seen(seen) => {
                    self.found.truncated |= seen.truncated;
                    seen.chains
                        .into_iter()
                        .map(|tail| {
                            let mut links = vec![own.clone()];
                            for link in tail.links {
                                match links.last_mut() {
                                    Some(last) if last.package == link.package => {
                                        for ack in link.acknowledged_by {
                                            if !last.acknowledged_by.contains(&ack) {
                                                last.acknowledged_by.push(ack);
                                            }
                                        }
                                        last.origin |= link.origin;
                                    }
                                    _ => links.push(link),
                                }
                            }
                            (tail.hops, tail.cause, links)
                        })
                        .collect()
                }
                Tails::Unseen { package, why } => {
                    vec![(vec![], ChainCause::Unseen { package, why }, vec![own])]
                }
            },
        };

        for (rest, cause, links) in ends {
            let mut hops = self.hops.clone();
            hops.extend(rest);
            let chain = Chain {
                guarantee: Guarantee::BoundedSize,
                entries: self.entry.iter().cloned().collect(),
                hops,
                cause,
                links,
            };
            if through_protocol {
                // Credit it to each declaration it passed through, from where
                // that declaration's hops start.
                for &(decl, start) in &self.starts {
                    let suffix = Chain {
                        guarantee: chain.guarantee,
                        entries: vec![],
                        hops: chain.hops[start..].to_vec(),
                        cause: chain.cause.clone(),
                        links: chain.links.clone(),
                    };
                    self.declarations.entry(decl).or_default().add(suffix);
                }
            }
            self.found.add(chain);
            if self.stop() {
                return;
            }
        }
    }

    /// The markers of this package that acknowledge the position `id` reached
    /// by the current path, as the judgement credits it ([`super::classify`]).
    fn credit(&self, id: usize) -> Vec<Acknowledgement> {
        if let Some(Cause::Foreign(name)) = &self.model.elems[id].cause {
            if let Foreign::Acknowledged(acks) = (self.foreign)(name) {
                return acks;
            }
        }
        match self.cover.last() {
            None => vec![],
            Some(&LEGACY) => vec![],
            Some(&mark) => vec![acknowledgement(&self.model.marks[mark])],
        }
    }
}
