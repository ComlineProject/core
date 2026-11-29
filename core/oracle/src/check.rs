//! The differential check: what core did with a graph against what the oracle
//! says it must.

use std::collections::{BTreeMap, BTreeSet};

use crate::chains::{self, Cause};
use crate::model::{Model, ProtocolId, Site, G};
use crate::oracle::{effective_handshake, predict, Prediction};
use crate::spec::Spec;

/// What building the root with core gave.
#[derive(Debug, Clone)]
pub enum Observed {
    /// It failed, with this error.
    Failed(String),
    /// It built; every protocol the build holds.
    Built(Vec<ObservedProtocol>),
}

/// A protocol of a build, as core froze it and as core computed its chains.
#[derive(Debug, Clone)]
pub struct ObservedProtocol {
    pub name: String,
    /// The guarantees frozen as given up (by name: `schema_agreement`, ...),
    /// empty for none.
    pub set: BTreeSet<String>,
    /// The chains core computed for it (core#314), `None` where it has none.
    pub chains: Option<ObservedChains>,
}

#[derive(Debug, Clone, Default)]
pub struct ObservedChains {
    pub chains: Vec<ObservedChain>,
    /// There were more than core keeps: these are some of them.
    pub truncated: bool,
}

/// One chain, in plain text: what a harness reads out of core's.
#[derive(Debug, Clone)]
pub struct ObservedChain {
    /// The guarantee's id.
    pub guarantee: String,
    /// Each hop as core prints it: `p0::s0::P0S0T1.f2`.
    pub hops: Vec<String>,
    /// What it ends at: `unbounded:string`, `unbounded:bytes`,
    /// `no_depth_limit`, `package_setting`, `protocol_setting`, `encoding`,
    /// `unseen`.
    pub cause: String,
    /// One per package on it, the protocol's first.
    pub links: Vec<ObservedLink>,
}

#[derive(Debug, Clone)]
pub struct ObservedLink {
    /// The package's name, `p0`.
    pub package: String,
    /// Whether the package is asked about it: a protocol of its own reaches
    /// the cause.
    pub asked: bool,
    /// The reason of each marker that acknowledges it there.
    pub reasons: Vec<String>,
    /// Whether the cause is in this package.
    pub origin: bool,
}

/// What a run covered: how many graphs there were and which way the oracle
/// decided them, so a test can tell it isn't vacuous (every graph refused, or
/// every one built with nothing given up).
#[derive(Debug, Clone, Default)]
pub struct Stats {
    pub graphs: u32,
    /// Predicted to build, and built.
    pub built: u32,
    /// Predicted to fail, and refused; by the kinds of the reasons given
    /// (a graph can have several).
    pub refused: u32,
    pub refused_for: BTreeMap<&'static str, u32>,
    /// Graphs that built with more than one package.
    pub built_with_dependencies: u32,
    /// Protocols, among those that built, frozen as giving up each guarantee.
    pub frozen: BTreeMap<&'static str, u32>,
    /// Protocols of packages other than the root whose frozen set was
    /// compared (those the build holds).
    pub dependency_protocols_compared: u32,
    /// Graphs whose upstream change turned a build into a refusal, or back.
    pub change_flipped: u32,
    /// Chains compared, of the protocols a build held.
    pub chains_compared: u32,
    /// Of those, the ones through more than one package.
    pub chains_across_packages: u32,
    /// Of those, the ones some package acknowledged below its protocol (on a
    /// function, an argument, a field or a struct).
    pub chains_acknowledged_below: u32,
    /// Refusals for a position without a maximum, the error naming the oracle's.
    pub positions_named: u32,
    /// Acceptances pinned to chains (core#317) that the oracle judged: the
    /// protocol gives something up.
    pub pins_judged: u32,
    /// Of those, the ones that left a chain unpinned, which a build refuses.
    pub pins_refused: u32,
}

impl Stats {
    pub fn add(&mut self, other: &Stats) {
        self.graphs += other.graphs;
        self.built += other.built;
        self.refused += other.refused;
        self.built_with_dependencies += other.built_with_dependencies;
        self.change_flipped += other.change_flipped;
        self.dependency_protocols_compared += other.dependency_protocols_compared;
        self.chains_compared += other.chains_compared;
        self.chains_across_packages += other.chains_across_packages;
        self.chains_acknowledged_below += other.chains_acknowledged_below;
        self.positions_named += other.positions_named;
        self.pins_judged += other.pins_judged;
        self.pins_refused += other.pins_refused;
        for (k, v) in &other.refused_for {
            *self.refused_for.entry(k).or_default() += v;
        }
        for (k, v) in &other.frozen {
            *self.frozen.entry(k).or_default() += v;
        }
    }

    fn count(&mut self, m: &Model) {
        self.graphs += 1;
        for pkg in m.closure(m.root()) {
            for dep in &m.packages[pkg].deps {
                for p in m.protocols_of(&m.closure(dep.on)) {
                    if let Some(listed) = dep
                        .pinned
                        .get(&m.protocol_name(p))
                        .filter(|_| !crate::oracle::given_up(m, p).is_empty())
                    {
                        self.pins_judged += 1;
                        self.pins_refused +=
                            !crate::oracle::unpinned(m, p, listed).is_empty() as u32;
                    }
                }
            }
        }
        match predict(m, m.root()) {
            Prediction::Fails(reasons) => {
                self.refused += 1;
                for kind in ["gate", "package-unverified", "bounds", "marker", "acceptance"] {
                    if reasons.iter().any(|r| r.starts_with(&format!("[{kind}]"))) {
                        *self.refused_for.entry(kind).or_default() += 1;
                    }
                }
            }
            Prediction::Builds(sets) => {
                self.built += 1;
                self.built_with_dependencies += (m.packages.len() > 1) as u32;
                for set in sets.values() {
                    for g in set {
                        *self.frozen.entry(g.name()).or_default() += 1;
                    }
                }
            }
        }
    }
}

/// What core's error says for each kind of reason the oracle gives: the codes
/// of its diagnostics, as the build renders them (`[unverified::missing-marker]`),
/// and the dependency check's text, which has none.
const KINDS: &[(&str, &[&str])] = &[
    ("gate", &["settings::forbidden"]),
    ("package-unverified", &["unverified::wrong-scope", "unverified::unknown-guarantee"]),
    ("bounds", &["bounds::unbounded", "unverified::missing-guarantee"]),
    ("marker", &["unverified::missing-marker", "unverified::missing-guarantee", "unverified::unknown-guarantee"]),
    ("acceptance", &["is unverified, giving up", "now gives up"]),
];

/// What `agrees` compared, for the run's counts.
#[derive(Debug, Clone, Copy, Default)]
pub struct Seen {
    /// Protocols of packages other than the root.
    pub dependency_protocols: u32,
    pub chains: u32,
    pub across_packages: u32,
    pub acknowledged_below: u32,
    pub positions_named: u32,
}

/// The protocol the graph calls `name`.
fn protocol_named(m: &Model, name: &str) -> Option<ProtocolId> {
    let all = (0..m.packages.len()).collect();
    m.protocols_of(&all).into_iter().find(|p| m.protocol_name(*p) == name)
}

/// What a chain ends at, as an [`ObservedChain::cause`] says it.
fn cause_text(cause: Cause) -> &'static str {
    match cause {
        Cause::Str => "unbounded:string",
        Cause::Bytes => "unbounded:bytes",
        Cause::NoDepthLimit => "no_depth_limit",
    }
}

/// Whether `observed` is what the oracle predicts for `m`'s root.
/// On agreement, what it compared.
pub fn agrees(m: &Model, observed: &Observed) -> Result<Seen, String> {
    let prediction = predict(m, m.root());
    let mut seen = Seen::default();
    match (&prediction, observed) {
        (Prediction::Fails(reasons), Observed::Failed(error)) => {
            // Refused, and for a reason the oracle has: an error that is
            // none of these is something else wrong with the graph.
            let says = |kind: &str| reasons.iter().any(|r| r.starts_with(&format!("[{kind}]")));
            let explained = KINDS.iter().any(|(kind, signs)| says(kind) && signs.iter().any(|sign| error.contains(sign)));
            if !explained {
                return Err(format!("core refused it, but not for what the oracle says:\n  {}\ncore said:\n{error}", reasons.join("\n  ")));
            }
            // A position without a maximum core names is one the oracle says
            // no marker of its package is on the way to.
            if error.contains("bounds::unbounded") {
                let closure = m.closure(m.root());
                let positions: Vec<String> = closure.iter().flat_map(|pkg| chains::unacknowledged(m, *pkg)).collect();
                if !positions.iter().any(|at| error.contains(at.as_str())) {
                    return Err(format!(
                        "core refused a position without a maximum, and the oracle says none of these is unacknowledged:\n  {}\ncore said:\n{error}",
                        positions.join("\n  ")
                    ));
                }
                seen.positions_named += 1;
            }
            Ok(seen)
        }
        (Prediction::Fails(reasons), Observed::Built(_)) => {
            Err(format!("core built it; the oracle says it can't, because:\n  {}", reasons.join("\n  ")))
        }
        (Prediction::Builds(_), Observed::Failed(error)) => Err(format!("core refused it; the oracle says it builds. core said:\n{error}")),
        (Prediction::Builds(expected), Observed::Built(found)) => {
            let mut problems = vec![];
            // Every protocol of the root's own package is in the build, and
            // each one the build holds that is one of the graph's gives up
            // what the oracle says, and has the chains the oracle says.
            let root = m.root();
            for (name, set) in expected {
                let in_root = name.starts_with(&format!("P{root}S"));
                let held: Vec<&ObservedProtocol> = found.iter().filter(|p| &p.name == name).collect();
                if in_root && held.is_empty() {
                    problems.push(format!("{name}: not in the build"));
                }
                let want: BTreeSet<String> = set.iter().map(|g: &G| g.name().to_string()).collect();
                for got in held {
                    seen.dependency_protocols += (!in_root) as u32;
                    if got.set != want {
                        problems.push(format!("{name}: core froze {:?}, the oracle says {want:?}", got.set));
                    }
                    if let Some(p) = protocol_named(m, name) {
                        chain_problems(m, p, got, &mut seen, &mut problems);
                    }
                }
            }
            if problems.is_empty() {
                Ok(seen)
            } else {
                Err(problems.join("\n"))
            }
        }
    }
}

/// What the oracle says of protocol `p`'s chains against what core computed:
/// the same chains (hops and what they end at), each package on them
/// acknowledging in a marker the oracle says it may, and the origin the
/// package the cause is in.
fn chain_problems(m: &Model, p: ProtocolId, got: &ObservedProtocol, seen: &mut Seen, problems: &mut Vec<String>) {
    let name = m.protocol_name(p);
    let none = ObservedChains::default();
    let core = got.chains.as_ref().unwrap_or(&none);

    // The ones the types make: `bounded_size`.
    let bounded = chains::chains(m, p);
    let want: Vec<(String, &str)> = bounded
        .iter()
        .map(|c| (c.hops.iter().map(|h| chains::hop_text(m, h)).collect::<Vec<_>>().join(" → "), cause_text(c.cause)))
        .collect();
    let have: Vec<&ObservedChain> = core.chains.iter().filter(|c| c.guarantee == "bounded_size").collect();
    let mut have_text: Vec<(String, &str)> = have.iter().map(|c| (c.hops.join(" → "), c.cause.as_str())).collect();
    let mut want_text = want.clone();
    have_text.sort();
    want_text.sort();
    // Core keeps so many; past that it says so, and nothing is compared.
    if !core.truncated {
        if have_text != want_text {
            problems.push(format!("{name}: core's `bounded_size` chains are {have_text:#?}, the oracle's are {want_text:#?}"));
            return;
        }
        for chain in &have {
            let Some(found) = bounded.iter().find(|c| {
                c.hops.iter().map(|h| chains::hop_text(m, h)).collect::<Vec<_>>() == chain.hops && cause_text(c.cause) == chain.cause
            }) else {
                continue;
            };
            seen.chains += 1;
            // The packages on it, in order, are the oracle's.
            let order = chains::packages(found, p);
            let names: Vec<String> = chain.links.iter().map(|l| l.package.clone()).collect();
            let expect: Vec<String> = order.iter().map(|q| format!("p{q}")).collect();
            if names != expect {
                problems.push(format!("{name}: a chain through {:?} has links for {names:?}, the oracle says {expect:?}", chain.hops));
                continue;
            }
            seen.across_packages += (order.len() > 1) as u32;
            let origin = chains::origin_pkg(found, p);
            for (link, q) in chain.links.iter().zip(&order) {
                let allowed = chains::allowed(m, p, found, *q);
                let reasons: BTreeSet<String> = allowed.iter().map(Site::reason).collect();
                // Asked about what its own protocols reach, and held to it:
                // a package that isn't is held to nothing, and says so.
                let asks = chains::asked(m, p, found, *q);
                if link.asked != asks {
                    problems.push(format!(
                        "{name}: a chain through {:?} says p{q} is{} asked, the oracle says it is{}",
                        chain.hops,
                        if link.asked { "" } else { " not" },
                        if asks { "" } else { " not" }
                    ));
                }
                if asks && link.reasons.is_empty() {
                    problems.push(format!("{name}: a chain through {:?} isn't acknowledged in p{q}, which is asked, in a build that passed", chain.hops));
                }
                if asks && allowed.is_empty() {
                    problems.push(format!("{name}: the oracle finds no marker of p{q} on {:?}, in a build it says passes", chain.hops));
                }
                for reason in &link.reasons {
                    if !reasons.contains(reason) {
                        problems.push(format!(
                            "{name}: a chain through {:?} is acknowledged in p{q} by `{reason}`, which the oracle says isn't on the way to it (it allows {reasons:?})",
                            chain.hops
                        ));
                    }
                    seen.acknowledged_below += allowed.iter().any(|s| &s.reason() == reason && !matches!(s, Site::Protocol(_))) as u32;
                }
                if link.origin != (*q == origin) {
                    problems.push(format!("{name}: a chain through {:?} says p{q} is{} the origin, the oracle says p{origin} is", chain.hops, if link.origin { "" } else { " not" }));
                }
            }
        }
    }

    // The ones the settings make: a handshake of `none`, its own or the package's.
    let mut want_settings: Vec<(&str, &str)> = vec![];
    if effective_handshake(m, p) == crate::model::Handshake::None {
        let own = m.protocol(p).handshake != crate::model::Handshake::Default;
        let cause = if own { "protocol_setting" } else { "package_setting" };
        want_settings.push(("schema_agreement", cause));
        want_settings.push(("encoding_agreement", cause));
    }
    let mut have_settings: Vec<(&str, &str)> =
        core.chains.iter().filter(|c| c.guarantee != "bounded_size").map(|c| (c.guarantee.as_str(), c.cause.as_str())).collect();
    have_settings.sort();
    want_settings.sort();
    if have_settings != want_settings {
        problems.push(format!("{name}: core's chains for the settings are {have_settings:?}, the oracle's are {want_settings:?}"));
    }
    for chain in core.chains.iter().filter(|c| c.guarantee != "bounded_size") {
        if chain.links.iter().any(|l| l.asked && l.reasons.is_empty()) {
            problems.push(format!("{name}: the chain for {} isn't acknowledged, in a build that passed", chain.guarantee));
        }
    }
}

/// Build `spec`'s graph, and then the graph after its change, with `build`
/// (which writes the model's files and has core build the root), and check
/// each. The error says which, with the graph as files; the `Stats` count
/// what the oracle decided.
pub fn run(spec: &Spec, mut build: impl FnMut(&Model) -> Observed) -> Result<Stats, String> {
    let base = spec.model();
    let mut stats = run_model(&base, "the graph", &mut build)?;
    if let Some(change) = &spec.change {
        let changed = base.changed(change);
        stats.add(&run_model(&changed, "after the upstream change", &mut build)?);
        let (before, after) = (predict(&base, base.root()).is_builds(), predict(&changed, changed.root()).is_builds());
        stats.change_flipped += (before != after) as u32;
    }
    Ok(stats)
}

/// Build one graph with `build` and check it.
pub fn run_model(m: &Model, what: &str, build: &mut impl FnMut(&Model) -> Observed) -> Result<Stats, String> {
    let mut stats = Stats::default();
    stats.count(m);
    let observed = build(m);
    let compared = agrees(m, &observed)
        .map_err(|why| format!("{what}: {why}\n\nthe packages (p{} is built):\n{}", m.root(), m.describe()))?;
    stats.dependency_protocols_compared += compared.dependency_protocols;
    stats.chains_compared += compared.chains;
    stats.chains_across_packages += compared.across_packages;
    stats.chains_acknowledged_below += compared.acknowledged_below;
    stats.positions_named += compared.positions_named;
    Ok(stats)
}
