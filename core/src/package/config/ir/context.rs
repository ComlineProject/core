// Standard Uses
use std::rc::Rc;
use std::cell::RefCell;
use std::path::PathBuf;

// Crate Uses
use crate::package::config::idl::grammar::Congregation;
use crate::package::config::ir::frozen::FrozenUnit;
use crate::schema::ir::context::SchemaContext;

// External Uses


#[derive(Debug, Clone, PartialEq)]
pub enum Origin {
    Virtual,
    Disk(PathBuf),
    /// The embedded official wire entries package (`comline`): no directory,
    /// its files are compiled in. The one package that may declare bare
    /// wire entry names (see `crate::wire::name_policy`).
    Official,
}

#[derive(Debug, Clone)]
pub struct ProjectContext {
    pub origin: Origin,
    pub config: Congregation,
    pub config_frozen: Option<Vec<FrozenUnit>>,
    pub schema_contexts: Vec<Rc<RefCell<SchemaContext>>>,
    pub relative_projects: Vec<ProjectContext>,
    /// Every dependency's frozen config, under its declared name: the
    /// direct ones, then theirs. Its schemas arrive in `schema_contexts`,
    /// but what it declares about itself (`code_generation.languages`, say)
    /// is only here. Empty without the `deps` feature.
    pub dependency_configs: Vec<(String, Vec<FrozenUnit>)>,
    /// Every package in the dependency graph: the direct dependencies, then
    /// theirs, each with the chain of declared names that reaches it. One
    /// name stands for one package in a graph (core#296). Empty without the
    /// `deps` feature.
    pub dependency_packages: Vec<DependencyPackage>,
}

/// A package somewhere in a package's dependency graph.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DependencyPackage {
    /// The declared names from the package to it, `["shared", "base"]`; the
    /// last is the name it's declared by.
    pub chain: Vec<String>,
    /// Its directory, canonical.
    pub dir: PathBuf,
    /// Its content hash (`deps::ResolvedDependency::content_hash`, hex):
    /// what says two entries are one package, wherever each sits, as a
    /// vendored copy of a package is the package.
    pub content: String,
    /// Its source as declared, for messages: a path as written, or
    /// `<uri> at <commit>`.
    pub source: String,
}

impl DependencyPackage {
    /// The name it's declared by.
    pub fn name(&self) -> &str {
        self.chain.last().map(String::as_str).unwrap_or_default()
    }
}


#[allow(unused)]
impl ProjectContext {
    pub fn with_config_from_origin(origin: Origin, config: Congregation) -> Self {
        Self {
            origin,
            config, config_frozen: None,
            relative_projects: vec![],
            dependency_configs: vec![],
            dependency_packages: vec![],
            schema_contexts: vec![],
        }
    }

    pub fn with_config(config: Congregation) -> Self {
        Self {
            origin: Origin::Virtual,
            config, config_frozen: None,
            relative_projects: vec![],
            dependency_configs: vec![],
            dependency_packages: vec![],
            schema_contexts: vec![],
        }
    }

    pub(crate) fn add_relative_project(&mut self, sourced: Congregation) {
        self.relative_projects.push(
            Self::with_config(sourced)
        )
    }

    pub(crate) fn add_relative_project_context(&mut self, context: ProjectContext) {
        self.relative_projects.push(context)
    }

    pub(crate) fn add_schema_context(&mut self, context: Rc<RefCell<SchemaContext>>) {
        self.schema_contexts.push(context);
    }
    
    pub(crate) fn find_schema_by_import(
        &self, import: &str
    ) -> Option<&Rc<RefCell<SchemaContext>>> {
        for schema_context in &self.schema_contexts {
            let schema_ctx = schema_context.borrow();
            let target_namespace = schema_ctx.namespace_joined();

            if target_namespace == import {
                return Some(&schema_context)
            }
        }

        None
    }

    /// Resolve a `::`-separated namespace path to the schema that declares it,
    /// trying the longest prefix first so that e.g. `["pkg", "types", "User"]`
    /// matches schema `pkg::types` with `["User"]` left over as the symbol name.
    pub(crate) fn find_schema_by_import_namespace_parts(
        &self, parts: &[String]
    ) -> Option<(Rc<RefCell<SchemaContext>>, Vec<String>)> {
        if parts.is_empty() {
            return None;
        }

        for split_at in (1..=parts.len()).rev() {
            let candidate = parts[..split_at].join("::");
            if let Some(schema) = self.find_schema_by_import(&candidate) {
                return Some((Rc::clone(schema), parts[split_at..].to_vec()));
            }
        }

        None
    }

    /*
    pub(crate) fn find_schema_by_import(&self, import: &str)
        -> Option<&Rc<RefCell<SchemaContext<'a>>>>
    {
        for schema_context in self.schema_contexts.iter() {
            let schema_ctx = schema_context.borrow();
            let state = schema_ctx.compile_state.borrow();

            if let Some(state) = &state.namespace {
                return Some(schema_context)
            }
        }

        None
    }
    */

    /*
    pub(crate) fn find_whole_unit_by_import(&self, import: &str) -> Option<&WholeUnit> {
        if self.include_stdlib {
            if let Some(stdlib_unit) = lang_lib::find_unit(import) {
                return Some(stdlib_unit)
            }
        }

        None
    }
    */

    pub(crate) fn find_relative_project_context(
        &self, import: &str
    ) -> Option<&ProjectContext> {
        let first_segment = import.split("::").next().unwrap_or(import);

        self.relative_projects.iter()
            .find(|project| project.config.name.value == first_segment)
    }

    pub(crate) fn find_schema_by_filename(&self, filename: &String) -> Option<PathBuf> {
        let Origin::Disk(origin) = &self.origin else {
            panic!("Only disk lookups are supported at the moment")
        };

        let schema_location = origin.with_file_name(filename);

        if schema_location.exists() { return Some(schema_location) }

        None
    }

    /// The edition the package's schemas are written in (core#102): its
    /// `specification_version`. A context built without one (a test's, or
    /// a config [`check_config`](crate::edition::check_config) hasn't seen)
    /// gets the newest; the CLI and the editor refuse such a config first.
    pub fn edition(&self) -> crate::edition::Edition {
        use crate::package::config::idl::grammar::{Key, Value};
        let frozen = self.config_frozen.iter().flatten().find_map(|unit| match unit {
            FrozenUnit::SpecificationVersion(n) => Some(*n),
            _ => None,
        });
        let written = || {
            self.config.assignments.iter().find_map(|a| match (&a.value.key, &a.value.value) {
                (Key::Identifier(k), Value::Number(n)) if k.value == "specification_version" => {
                    n.value.parse::<u8>().ok()
                }
                _ => None,
            })
        };
        frozen
            .or_else(written)
            .and_then(crate::edition::Edition::from_number)
            .unwrap_or(crate::edition::Edition::LATEST)
    }

    /// The chains to each cause of each guarantee the protocol `protocol` of
    /// the schema `namespace` gives up, as this build computed them
    /// (core#314), with each package on them named the way this package names
    /// it: itself by its own name, a dependency's schema by the dependency's
    /// name, and what a dependency reached by its own. `None` where the build
    /// computed none: no such protocol, a schema that wasn't compiled, or
    /// nothing it gives up. Not stored anywhere: a version read back from the
    /// store has none, and is not "given up nothing".
    pub fn protocol_chains(
        &self,
        namespace: &[String],
        protocol: &str,
    ) -> Option<crate::schema::ir::unverified::chain::Chains> {
        self.protocol_chains_as(namespace, protocol, None)
    }

    /// [`Self::protocol_chains`], with the package being built named `alias`
    /// where `namespace` is its own: a consumer names a dependency by the name
    /// it gives it (`shop`), which is not always what the dependency calls
    /// itself, and a chain it pins has to say so. What a dependency reached is
    /// named as the dependency names it, as in [`Self::protocol_chains`].
    pub fn protocol_chains_as(
        &self,
        namespace: &[String],
        protocol: &str,
        alias: Option<&str>,
    ) -> Option<crate::schema::ir::unverified::chain::Chains> {
        use crate::schema::ir::unverified::chain::PackageRef;

        let schema = self.schema_contexts.iter().find(|s| s.borrow().namespace == namespace)?;
        let chains = schema.borrow().protocol_chains.borrow().get(protocol).cloned()?;
        let id_of = |units: &[FrozenUnit]| crate::package::config::ir::frozen::package_id(units).map(str::to_string);
        let package = match namespace.first().and_then(|first| self.dependency_configs.iter().find(|(name, _)| name == first)) {
            Some((name, units)) => PackageRef::named(name.clone(), id_of(units)),
            None => PackageRef::named(
                alias
                    .map(str::to_string)
                    .unwrap_or_else(|| self.config.name.value.to_string()),
                id_of(self.config_frozen.as_deref().unwrap_or(&[])),
            ),
        };
        Some(crate::schema::ir::unverified::chain::Chains {
            chains: chains.chains.into_iter().map(|chain| chain.rebased(&package)).collect(),
            truncated: chains.truncated,
        })
    }

    /// Every non-fatal diagnostic accumulated across this project's own
    /// schemas (e.g. a reference to a `@deprecated` struct/error), raw and
    /// structured - for a consumer that wants to inspect code/severity/span
    /// rather than just print them. In schema order.
    pub fn warnings(&self) -> Vec<crate::diagnostics::Diagnostic> {
        self.schema_contexts
            .iter()
            .flat_map(|schema| schema.borrow().warnings.borrow().clone())
            .collect()
    }

    /// [`Self::warnings`], each one rendered against its own schema's
    /// source - ready to print (e.g. via the CLI's `ui::warn`).
    pub fn rendered_warnings(&self) -> Vec<String> {
        self.schema_contexts
            .iter()
            .flat_map(|schema| {
                let schema = schema.borrow();
                let warnings = schema.warnings.borrow();
                warnings.iter().map(|w| schema.render(w)).collect::<Vec<_>>()
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::codemap::CodeMap;

    fn project_with_schemas(namespaces: &[&[&str]]) -> ProjectContext {
        let congregation = crate::package::config::idl::grammar::parse(
            "congregation test\nspecification_version = 1"
        ).expect("congregation should parse");

        let mut project = ProjectContext::with_config(congregation);

        for namespace in namespaces {
            let namespace: Vec<String> = namespace.iter().map(|s| s.to_string()).collect();
            let schema = SchemaContext::with_declarations(vec![], namespace, CodeMap::new());
            project.schema_contexts.push(Rc::new(RefCell::new(schema)));
        }

        project
    }

    #[test]
    fn find_schema_by_import_namespace_parts_exact_match() {
        let project = project_with_schemas(&[&["pkg", "types"]]);

        let parts = vec!["pkg".to_string(), "types".to_string()];
        let (schema, remaining) = project
            .find_schema_by_import_namespace_parts(&parts)
            .expect("should find schema");

        assert_eq!(schema.borrow().namespace_joined(), "pkg::types");
        assert!(remaining.is_empty());
    }

    #[test]
    fn find_schema_by_import_namespace_parts_prefix_match_with_remaining_symbol() {
        let project = project_with_schemas(&[&["pkg", "types"]]);

        let parts = vec!["pkg".to_string(), "types".to_string(), "User".to_string()];
        let (schema, remaining) = project
            .find_schema_by_import_namespace_parts(&parts)
            .expect("should find schema via prefix match");

        assert_eq!(schema.borrow().namespace_joined(), "pkg::types");
        assert_eq!(remaining, vec!["User".to_string()]);
    }

    #[test]
    fn find_schema_by_import_namespace_parts_no_match() {
        let project = project_with_schemas(&[&["pkg", "types"]]);

        let parts = vec!["other".to_string(), "thing".to_string()];
        assert!(project.find_schema_by_import_namespace_parts(&parts).is_none());
    }
}

