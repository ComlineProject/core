//! Histories: a package graph and the edits made to it over time, for the
//! differential test of the IR migrations (core#268, `proof.md`, "Differential
//! property tests"), which builds a history with an old core and with the
//! current one and compares the stores.
//!
//! A [`History`] is a [`Spec`] and a sequence of [`Action`]s: an edit to the
//! description (add a field, swap a type, add or remove a dependency, change a
//! handshake or a bound, ...), a build, or a release. Edits apply to the
//! description and not to the resolved graph, so every pick stays a number
//! reduced modulo what there is to pick from (as in [`Spec`]), any edit applies
//! to any graph, and what an author who got it right writes (a marker with
//! exactly the keys that are needed, an acceptance of exactly what is given
//! up) is worked out again after each edit.
//!
//! The number of packages is fixed by the history's first description, so
//! that the package built (the last one, `p<n-1>`) and the store it writes
//! stay where they are. [`History::steps`] is what a runner does: each command
//! with the files the working tree holds when it runs.

use crate::model::Handshake;
use crate::spec::*;

/// An edit to a graph's description. A pick that names nothing (a field of a
/// struct with none to remove, a dependency of the first package) changes
/// nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Edit {
    AddField {
        pkg: u8,
        schema: u8,
        strukt: u8,
        ty: TySpec,
    },
    /// Never the last field of a struct: a struct keeps one.
    RemoveField {
        pkg: u8,
        schema: u8,
        strukt: u8,
        field: u8,
    },
    SwapField {
        pkg: u8,
        schema: u8,
        strukt: u8,
        field: u8,
        ty: TySpec,
    },
    /// A field's maximum given or taken away: a string or a byte list. A
    /// field of another type has none.
    SetBound {
        pkg: u8,
        schema: u8,
        strukt: u8,
        field: u8,
        bounded: bool,
    },
    SetMaxDepth {
        pkg: u8,
        schema: u8,
        strukt: u8,
        on: bool,
    },
    AddStruct {
        pkg: u8,
        schema: u8,
        fields: Vec<TySpec>,
    },
    AddProtocol {
        pkg: u8,
        schema: u8,
        protocol: ProtocolSpec,
    },
    /// Never the last protocol of a schema.
    RemoveProtocol {
        pkg: u8,
        schema: u8,
        protocol: u8,
    },
    /// A new schema file at the end of the package.
    AddSchema {
        pkg: u8,
        schema: SchemaSpec,
    },
    SetHandshake {
        pkg: u8,
        handshake: Handshake,
    },
    SetProtocolHandshake {
        pkg: u8,
        schema: u8,
        protocol: u8,
        handshake: Handshake,
    },
    AddDependency {
        pkg: u8,
        dep: DepSpec,
    },
    RemoveDependency {
        pkg: u8,
        dep: u8,
    },
}

/// How far a release goes beyond what the changes call for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Patch,
    Minor,
    Major,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Release {
    /// What the changes since the last release call for.
    Plain,
    /// At least this much, with a reason.
    Raise(Level),
    /// `comline package release 1.0`.
    Stable,
}

impl Release {
    /// The arguments `comline package release --yes` takes for it.
    pub fn args(self) -> Vec<&'static str> {
        match self {
            Release::Plain => vec![],
            Release::Raise(level) => {
                let level = match level {
                    Level::Patch => "patch",
                    Level::Minor => "minor",
                    Level::Major => "major",
                };
                vec!["--raise", level, "--reason", "because"]
            }
            Release::Stable => vec!["1.0"],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Edit(Edit),
    /// `comline package build`.
    Build,
    Release(Release),
}

/// A command a history runs on the package built.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Build,
    Release(Release),
}

/// One command, and the graph's files at the moment it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub command: Command,
    /// `(path relative to the graph's directory, text)`, ids included.
    pub files: Vec<(String, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct History {
    /// The graph the history starts from, built first.
    pub spec: Spec,
    pub actions: Vec<Action>,
}

impl History {
    /// The package built, whatever the edits: the last of the graph.
    pub fn root(&self) -> usize {
        self.spec.packages.len() - 1
    }

    /// Every command of the history, with the files it runs on: a build of the
    /// first graph, then each build and release with the edits made since the
    /// command before it applied.
    pub fn steps(&self) -> Vec<Step> {
        let mut spec = self.spec.clone();
        let mut steps = vec![Step {
            command: Command::Build,
            files: spec.model().files_with_ids(),
        }];
        for action in &self.actions {
            let command = match action {
                Action::Edit(edit) => {
                    spec = spec.edited(edit);
                    continue;
                }
                Action::Build => Command::Build,
                Action::Release(release) => Command::Release(*release),
            };
            steps.push(Step {
                command,
                files: spec.model().files_with_ids(),
            });
        }
        steps
    }
}

fn pick(n: u8, of: usize) -> Option<usize> {
    (of > 0).then(|| n as usize % of)
}

impl Spec {
    /// What an author who got it right writes: every marker and acknowledgement
    /// is worked out from the graph, and every acceptance is exactly what is
    /// given up.
    pub fn well_written(mut self) -> Spec {
        for package in &mut self.packages {
            if package.unverified != AckSpec::Nothing {
                package.unverified = AckSpec::Auto;
            }
            for dep in &mut package.deps {
                dep.accepts.clear();
                dep.reversed = false;
            }
            for protocol in package.schemas.iter_mut().flat_map(|s| &mut s.protocols) {
                protocol.marker = AckSpec::Auto;
            }
        }
        self.change = None;
        self
    }

    /// A maximum on every string and list but one in eight: a build that needs
    /// one refuses, which the oracle's tests are about and a history's are
    /// not, so the graph a history starts from mostly builds.
    pub fn mostly_bounded(mut self) -> Spec {
        let bound = |ty: &mut TySpec| match &mut ty.kind {
            TyKind::Str { bounded } | TyKind::Bytes { bounded } => *bounded |= ty.pick % 8 != 0,
            TyKind::Struct { .. } => {}
        };
        for schema in self.packages.iter_mut().flat_map(|p| &mut p.schemas) {
            schema.structs.iter_mut().flat_map(|s| &mut s.fields).for_each(bound);
            schema.protocols.iter_mut().flat_map(|p| &mut p.args).for_each(bound);
        }
        self
    }

    /// The description after `edit`.
    pub fn edited(&self, edit: &Edit) -> Spec {
        let mut spec = self.clone();
        let Some(p) = pick(edit.pkg(), spec.packages.len()) else {
            return spec;
        };
        let package = &mut spec.packages[p];
        let schema_of = |package: &mut PackageSpec, n: u8| pick(n, package.schemas.len());
        match edit {
            Edit::AddField { schema, strukt, ty, .. } => {
                if let Some(st) = struct_of(package, *schema, *strukt) {
                    st.fields.push(*ty);
                }
            }
            Edit::RemoveField {
                schema, strukt, field, ..
            } => {
                if let Some(st) = struct_of(package, *schema, *strukt) {
                    if let (true, Some(at)) = (st.fields.len() > 1, pick(*field, st.fields.len())) {
                        st.fields.remove(at);
                    }
                }
            }
            Edit::SwapField {
                schema,
                strukt,
                field,
                ty,
                ..
            } => {
                if let Some(st) = struct_of(package, *schema, *strukt) {
                    if let Some(at) = pick(*field, st.fields.len()) {
                        st.fields[at] = *ty;
                    }
                }
            }
            Edit::SetBound {
                schema,
                strukt,
                field,
                bounded,
                ..
            } => {
                if let Some(st) = struct_of(package, *schema, *strukt) {
                    if let Some(at) = pick(*field, st.fields.len()) {
                        if let TyKind::Str { bounded: b } | TyKind::Bytes { bounded: b } = &mut st.fields[at].kind {
                            *b = *bounded;
                        }
                    }
                }
            }
            Edit::SetMaxDepth { schema, strukt, on, .. } => {
                if let Some(st) = struct_of(package, *schema, *strukt) {
                    st.max_depth = *on;
                }
            }
            Edit::AddStruct { schema, fields, .. } => {
                if let Some(s) = schema_of(package, *schema) {
                    package.schemas[s].structs.push(StructSpec {
                        max_depth: false,
                        fields: fields.clone(),
                        mark: InnerSpec::Nothing,
                    });
                }
            }
            Edit::AddProtocol { schema, protocol, .. } => {
                if let Some(s) = schema_of(package, *schema) {
                    package.schemas[s].protocols.push(protocol.clone());
                }
            }
            Edit::RemoveProtocol { schema, protocol, .. } => {
                if let Some(s) = schema_of(package, *schema) {
                    let protocols = &mut package.schemas[s].protocols;
                    if let (true, Some(at)) = (protocols.len() > 1, pick(*protocol, protocols.len())) {
                        protocols.remove(at);
                    }
                }
            }
            Edit::AddSchema { schema, .. } => package.schemas.push(schema.clone()),
            Edit::SetHandshake { handshake, .. } => package.handshake = *handshake,
            Edit::SetProtocolHandshake {
                schema,
                protocol,
                handshake,
                ..
            } => {
                if let Some(s) = schema_of(package, *schema) {
                    let protocols = &mut package.schemas[s].protocols;
                    if let Some(at) = pick(*protocol, protocols.len()) {
                        protocols[at].handshake = *handshake;
                    }
                }
            }
            Edit::AddDependency { dep, .. } => package.deps.push(dep.clone()),
            Edit::RemoveDependency { dep, .. } => {
                if let Some(at) = pick(*dep, package.deps.len()) {
                    package.deps.remove(at);
                }
            }
        }
        spec.well_written()
    }
}

fn struct_of(package: &mut PackageSpec, schema: u8, strukt: u8) -> Option<&mut StructSpec> {
    let schema = pick(schema, package.schemas.len())?;
    let structs = &mut package.schemas[schema].structs;
    let at = pick(strukt, structs.len())?;
    Some(&mut structs[at])
}

impl Edit {
    fn pkg(&self) -> u8 {
        match self {
            Edit::AddField { pkg, .. }
            | Edit::RemoveField { pkg, .. }
            | Edit::SwapField { pkg, .. }
            | Edit::SetBound { pkg, .. }
            | Edit::SetMaxDepth { pkg, .. }
            | Edit::AddStruct { pkg, .. }
            | Edit::AddProtocol { pkg, .. }
            | Edit::RemoveProtocol { pkg, .. }
            | Edit::AddSchema { pkg, .. }
            | Edit::SetHandshake { pkg, .. }
            | Edit::SetProtocolHandshake { pkg, .. }
            | Edit::AddDependency { pkg, .. }
            | Edit::RemoveDependency { pkg, .. } => *pkg,
        }
    }
}
