// Relative Modules
pub mod interpret;
pub mod freezing;

// Standard Uses
use std::path::Path;

// Crate Uses
use crate::package::config::ir::context::ProjectContext;
use crate::package::config::ir::compiler::Compile;

// External Uses
use eyre::Result;


pub struct ProjectInterpreter;

// Trait Implementation
impl Compile for ProjectInterpreter {
    type Output = Result<ProjectContext>;

    fn from_source(source: &str) -> Self::Output {
        Self::from_config_source(source)
    }

    fn from_origin(origin: &Path) -> Self::Output {
        Self::from_origin(origin) // Call the inherent method which handles file reading + parsing
    }
}

impl ProjectInterpreter {
    pub fn from_config_source(source: &str) -> Result<ProjectContext> {
        let congregation = crate::package::config::idl::parse::parse_config(source).map_err(|diagnostics| {
            let rendered = crate::diagnostics::render_each(&diagnostics, "config.idp", source);
            eyre::eyre!("Failed to parse config.idp:\n\n{}", rendered.join("\n"))
        })?;

        // Every package names an edition this core knows (core#102).
        if let Err(diagnostic) = crate::edition::check_config(source, &congregation) {
            eyre::bail!(
                "config.idp names no edition this Comline can build:\n\n{}",
                crate::diagnostics::render(&diagnostic, "config.idp", source)
            );
        }

        Ok(ProjectContext::with_config(congregation))
    }

    pub fn from_origin(origin: &Path) -> Result<ProjectContext> {
        #[cfg(feature = "deps")]
        {
            Self::from_origin_with(origin, &mut Default::default())
        }
        #[cfg(not(feature = "deps"))]
        {
            Self::from_origin_inner(origin)
        }
    }

    /// [`from_origin`], within the dependency graph a cross-package
    /// `settings = <dep>::settings::<name>` reference is resolved in — see
    /// `crate::package::config::ir::interpreter::interpret::resolve_cross_package_settings`.
    #[cfg(feature = "deps")]
    pub(crate) fn from_origin_with(
        origin: &Path,
        graph: &mut crate::package::deps::Graph,
    ) -> Result<ProjectContext> {
        let project_root = origin.parent().unwrap_or_else(|| Path::new("."));
        let (source, mut context) = Self::read_and_parse(origin)?;

        let adopted = interpret::resolve_cross_package_settings(&context, project_root, graph)
            .map_err(|d| rendered(&d, &source))?;
        Self::freeze(&source, &mut context, adopted.as_ref())?;
        Ok(context)
    }

    #[cfg(not(feature = "deps"))]
    fn from_origin_inner(origin: &Path) -> Result<ProjectContext> {
        let (source, mut context) = Self::read_and_parse(origin)?;
        Self::freeze(&source, &mut context, None)?;
        Ok(context)
    }

    /// Set the `config_frozen` of a `context` read from `source`.
    pub(crate) fn freeze(
        source: &str,
        context: &mut ProjectContext,
        adopted: Option<&crate::settings::SettingsDict>,
    ) -> Result<()> {
        let units = interpret::interpret_context(context, adopted).map_err(|d| rendered(&d, source))?;
        context.config_frozen = Some(units);
        Ok(())
    }

    /// Read `origin` and parse it into its source and a [`ProjectContext`] with
    /// its `origin`/`config` set — not yet interpreted (`config_frozen` is
    /// still `None`).
    fn read_and_parse(origin: &Path) -> Result<(String, ProjectContext)> {
        let source = std::fs::read_to_string(origin)
            .map_err(|e| eyre::eyre!("Failed to read file {:?}: {}", origin, e))?;

        let mut context = Self::from_config_source(&source)?;
        // Update origin since from_config_source sets generic Virtual origin
        context.origin = crate::package::config::ir::context::Origin::Disk(origin.to_path_buf());
        Ok((source, context))
    }
}

/// An error in `config.idp`, shown on its `source`.
fn rendered(diagnostic: &crate::diagnostics::Diagnostic, source: &str) -> eyre::Report {
    eyre::eyre!("{}", crate::diagnostics::render(diagnostic, "config.idp", source))
}

