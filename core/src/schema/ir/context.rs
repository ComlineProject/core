// Standard Uses
use std::cell::RefCell;
use std::collections::HashSet;

// Crate Uses
use crate::diagnostics::Diagnostic;
use crate::schema::idl::grammar::Declaration;
use crate::schema::ir::frozen::unit::FrozenUnit;
use crate::schema::ir::provenance::Provenance;
use crate::utils::codemap::CodeMap;

// External Uses


#[derive(Debug, Clone, Default)]
pub struct CompileState {
    pub complete: bool,
}

#[derive(Debug, Clone)]
pub struct SchemaContext {
    pub namespace: Vec<String>,
    /// Which package the schema came from: the package's own, a
    /// dependency's, or `std`'s (core#315). Set where it is added to the
    /// project; what reads it doesn't read the namespace's first segment.
    pub provenance: Provenance,
    // stored raw declarations from rust-sitter
    pub declarations: Vec<rust_sitter::Spanned<Declaration>>,
    // mutable frozen schema storage
    pub frozen_schema: RefCell<Option<Vec<FrozenUnit>>>,
    // source map for reporting
    pub codemap: CodeMap,
    pub compile_state: RefCell<CompileState>,
    /// Non-fatal diagnostics accumulated while compiling this schema (e.g. a
    /// reference to a `@deprecated` struct/error) - kept structured, not
    /// pre-rendered, since rendering one needs `codemap` (below), only
    /// available here. Set by
    /// `package::config::ir::compiler::interpret::interpret_context`.
    pub warnings: RefCell<Vec<Diagnostic>>,
    /// Advice that never judges the build, kept apart from `warnings`: what a
    /// package could do better, such as a `@unverified` that could sit
    /// narrower (`unverified::narrower-placement`). Structured like
    /// `warnings`, and set with them.
    pub hints: RefCell<Vec<Diagnostic>>,
    /// The types it declares that hold a value without a maximum, which
    /// only its own marked protocols may reach: a schema using one is held
    /// to the same rule (`bounds::check_bounded`). `None` until it's
    /// compiled; a dependency's schemas carry their own package's.
    pub unbounded: RefCell<Option<HashSet<String>>>,
    /// Of those, the ones whose every such value a marker on the type, or
    /// under it, acknowledges (`@unverified(bounded_size = "...")`), with
    /// where, so the package's other schemas using them are covered by it
    /// (`bounds::check_bounded_in`). Another package's marker is no use to
    /// this one, and doesn't count there.
    pub acknowledged: RefCell<Option<std::collections::HashMap<String, Vec<crate::schema::ir::unverified::Acknowledgement>>>>,
    /// For each of the types it declares that hold a value without a maximum
    /// ([`Self::unbounded`]), each path from the type to a cause, as this
    /// schema's package saw it: what a chain of a schema that uses the type
    /// continues with (core#314). `None` until compiled, and a dependency's
    /// schemas carry their own package's; a type it has no entry for is a
    /// part of a chain the consumer can't see. In memory only: never frozen.
    pub decl_chains: RefCell<Option<std::collections::HashMap<String, crate::schema::ir::unverified::chain::Chains>>>,
    /// For each of its protocols that gives something up, the chain to each
    /// cause (core#314), by protocol name. In memory only: never frozen.
    pub protocol_chains: RefCell<std::collections::HashMap<String, crate::schema::ir::unverified::chain::Chains>>,
}

impl SchemaContext {
    pub fn with_declarations(declarations: Vec<rust_sitter::Spanned<Declaration>>, namespace: Vec<String>, codemap: CodeMap) -> Self {
        Self {
            namespace, provenance: Provenance::Own, declarations, frozen_schema: RefCell::new(None), codemap,
            compile_state: Default::default(), warnings: RefCell::new(Vec::new()),
            hints: RefCell::new(Vec::new()),
            unbounded: RefCell::new(None),
            acknowledged: RefCell::new(None),
            decl_chains: RefCell::new(None),
            protocol_chains: RefCell::new(Default::default()),
        }
    }

    /// Where it is in its own package: its namespace, without the name another
    /// package has here.
    pub(crate) fn path_in_package(&self) -> &[String] {
        &self.namespace[usize::from(self.provenance.is_other_package())..]
    }

    /// This schema, as its own package compiled it, in a package that uses that one:
    /// under the name `provenance` gives it there (`http` is `std::http`). Of its
    /// units only the `Namespace` changes. Its warnings are its authors' to act on.
    pub(crate) fn rehomed(&self, provenance: Provenance) -> Self {
        let mut schema = self.clone();
        schema.namespace = provenance.package().map(String::from).into_iter().collect();
        schema.namespace.extend_from_slice(self.path_in_package());
        schema.provenance = provenance;
        schema.warnings.get_mut().clear();

        let joined = schema.namespace_joined();
        for unit in schema.frozen_schema.get_mut().iter_mut().flatten() {
            if let FrozenUnit::Namespace(name) = unit {
                *name = joined.clone();
            }
        }

        schema
    }

    pub fn namespace_snake(&self) -> String { self.namespace.join("_") }
    /// The canonical form of the namespace: its segments joined by `::`, as
    /// the frozen IR and the facts have it. A path (`/`) is made from the
    /// segments where one is wanted, never compared as text.
    pub fn namespace_joined(&self) -> String { self.namespace.join("::") }

    /// Render a diagnostic against this schema's own source, falling back
    /// to a flat message when this context has no registered file to
    /// render a snippet against. Moved here (from a private helper in
    /// `package::config::ir::compiler::interpret`) so both the fatal-error
    /// path and non-fatal `warnings` share one implementation.
    pub fn render(&self, diagnostic: &Diagnostic) -> String {
        let Some(file) = self.codemap.files().first() else {
            let mut flat = match diagnostic.context.is_empty() {
                true => diagnostic.message.clone(),
                false => format!("{}\n  {}", diagnostic.message, diagnostic.context),
            };
            for line in &diagnostic.notes {
                flat.push_str("\n  ");
                flat.push_str(line);
            }
            return flat;
        };
        crate::diagnostics::render(diagnostic, file.filename(), file.contents())
    }

    /// The error of a check this schema fails: what it does wrong (`has
    /// invalid sizes`), then each of `diagnostics` rendered.
    pub fn report(&self, what: &str, diagnostics: &[Diagnostic]) -> String {
        let rendered: Vec<String> = diagnostics.iter().map(|diagnostic| self.render(diagnostic)).collect();
        format!("Schema '{}' {what}:\n{}", self.namespace_joined(), rendered.join("\n\n"))
    }
}

