// Standard Uses
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

// Crate Uses
use crate::package::config::ir::context::ProjectContext;
use crate::schema::idl::grammar::Declaration;
use crate::schema::ir::compiler::alias_resolution::check_aliases;
use crate::schema::ir::compiler::connection_sets;
use crate::schema::ir::compiler::import_resolver::{
    check_imports, resolve_use_to_schema, use_brings_into_scope, ImportResolver, ProjectImports,
};
use crate::schema::ir::compiler::interpreter::IncrementalInterpreter;
use crate::schema::ir::compiler::references::{check_references, Scope};
use crate::schema::ir::compiler::settings::enforcement::check_settings_enforcement;
use crate::schema::ir::compiler::settings::resolution::check_settings_conflicts;
use crate::schema::ir::compiler::settings::severity::resolve_diagnostic_overrides;
use crate::schema::ir::context::SchemaContext;
use crate::schema::ir::compiler::bounds::Foreign;
use crate::schema::ir::frozen::unit::FrozenUnit;
use crate::schema::ir::frozen::unit_items;
use crate::schema::ir::unverified::chain::{Chains, PackageRef, Tails};
use crate::schema::ir::unverified::Acknowledgement;
use crate::schema::ir::validation;
use crate::schema::ir::package_wire::PackageWire;
use crate::settings::effective::package_settings;

// External Uses
use eyre::{bail, Result};

pub fn interpret_context(project_context: &ProjectContext) -> Result<()> {
    if let Some(cycle) = detect_import_cycle(project_context) {
        bail!("Import cycle detected between schemas: {}", cycle.join(" -> "));
    }

    let mut schema_errors: Vec<String> = vec![];
    let own_settings = package_settings(project_context);
    let own_config = project_context.config_frozen.as_deref().unwrap_or(&[]);
    let (own_format, _) = crate::package::config::ir::frozen::wire(own_config);
    let own_format = own_format.map(str::to_string);
    // The package's framing, and its handshake: with none stated, one for
    // all the package's protocols, as they share a connection: `comline@2`
    // where they all can run it.
    let own_protocols: Vec<Vec<FrozenUnit>> = project_context
        .schema_contexts
        .iter()
        .filter(|s| !s.borrow().compile_state.borrow().complete)
        .flat_map(|s| {
            s.borrow()
                .declarations
                .iter()
                .filter_map(|d| match &d.value {
                    Declaration::Protocol(p) => Some(
                        crate::schema::ir::compiler::interpreter::incremental::annotation_units(&p.annotations()),
                    ),
                    _ => None,
                })
                .collect::<Vec<_>>()
        })
        .collect();
    let wire = PackageWire::of(own_config, own_protocols.iter().map(Vec::as_slice));
    check_package_encodings(project_context, own_format.as_deref(), &wire.framing, &wire.handshake)?;
    // Named connection sets (core#301): what the protocols write, what
    // `connections` says and each set's encodings, every error collected. Not
    // in the frozen IR (core#302).
    let own_schemas: Vec<Rc<RefCell<SchemaContext>>> = project_context
        .schema_contexts
        .iter()
        .filter(|s| !s.borrow().compile_state.borrow().complete)
        .cloned()
        .collect();
    let connection_table = package_connections(project_context)?;
    let mut connection_protocols = vec![];
    for (index, schema) in own_schemas.iter().enumerate() {
        for declaration in schema.borrow().declarations.iter() {
            if let Declaration::Protocol(protocol) = &declaration.value {
                let annotations = protocol.annotations();
                connection_protocols.push(connection_sets::Protocol::read(
                    index,
                    &protocol.name(),
                    declaration.span,
                    &annotations,
                    crate::schema::ir::compiler::interpreter::incremental::annotation_units(&annotations),
                ));
            }
        }
    }
    check_connection_encodings_declared(project_context, &connection_table)?;
    let connection_findings = connection_sets::check(
        &connection_protocols,
        &connection_sets::Package {
            wire: &wire,
            table: &connection_table,
            schemas: &own_schemas.iter().map(|s| s.borrow().namespace.clone()).collect::<Vec<_>>(),
            encodings: &crate::schema::ir::unverified::Encodings::of(project_context),
        },
    );
    for (schema, findings) in connection_findings_by_schema(&connection_findings) {
        match schema {
            Some(index) => {
                let schema = own_schemas[index].borrow();
                let rendered: Vec<String> =
                    findings.iter().map(|diagnostic| schema.render(diagnostic)).collect();
                schema_errors.push(format!(
                    "Schema '{}' has invalid connection sets:\n{}",
                    schema.namespace_joined(),
                    rendered.join("\n\n")
                ));
            }
            None => {
                let source = match &project_context.origin {
                    crate::package::config::ir::context::Origin::Disk(path) => {
                        std::fs::read_to_string(path).unwrap_or_default()
                    }
                    _ => String::new(),
                };
                let rendered: Vec<String> = findings
                    .iter()
                    .map(|diagnostic| crate::diagnostics::render(diagnostic, "config.idp", &source))
                    .collect();
                schema_errors.push(format!("config.idp's `connections` is invalid:\n{}", rendered.join("\n\n")));
            }
        }
    }
    // What the package says of what its own settings give up, for every
    // protocol that takes them.
    let package_unverified = crate::package::config::ir::frozen::unverified(own_config);
    if let Some(package_unverified) = package_unverified {
        check_package_unverified(package_unverified, &own_settings)?;
    }
    let mut package_covered = vec![];
    // The schemas this package compiles: only a marker in one of them covers
    // a type another of them uses.
    let own_namespaces: HashSet<Vec<String>> = project_context
        .schema_contexts
        .iter()
        .filter(|s| !s.borrow().compile_state.borrow().complete)
        .map(|s| s.borrow().namespace.clone())
        .collect();
    let mut first_own: Option<Rc<RefCell<SchemaContext>>> = None;
    // Package-level (`.idp`) settings origins aren't span-tracked yet
    // (only schema-level `settings { ... }` blocks are) - a malformed
    // package-level value falls back to usage-site-only diagnostics, same
    // as before this change.
    let package_settings_spans = crate::settings::SettingsSpans::default();

    // Imported schemas first: a schema using another's types reads what
    // that one's compile found unbounded.
    for schema_context in compile_order(project_context).iter() {
        // A dependency's schemas arrive compiled by its own package (its
        // settings, its default handshake); they're only resolved against.
        if schema_context.borrow().compile_state.borrow().complete {
            continue;
        }
        let declarations = { schema_context.borrow().declarations.clone() };
        let namespace = { schema_context.borrow().namespace.clone() };

        // Every error of what the schema names is reported, not the first:
        // the imports that don't resolve, and the names written that nothing
        // brought into scope. A `use` that doesn't resolve still brings its
        // name in, so the one never causes the other.
        let mut unnamed = false;
        if let Err(errors) = check_imports(&declarations, &namespace, project_context) {
            let rendered: Vec<String> = errors
                .iter()
                .map(|error| schema_context.borrow().render(error))
                .collect();
            schema_errors.push(format!(
                "Schema '{}' has unresolved imports:\n{}",
                namespace.join("::"),
                rendered.join("\n\n")
            ));
            unnamed = true;
        }
        if let Err(errors) = check_references(&declarations, &namespace, project_context) {
            let rendered: Vec<String> = errors
                .iter()
                .map(|error| schema_context.borrow().render(error))
                .collect();
            schema_errors.push(format!(
                "Schema '{}' has names that aren't in scope:\n{}",
                namespace.join("::"),
                rendered.join("\n\n")
            ));
            unnamed = true;
        }
        if unnamed {
            continue;
        }

        if let Err(errors) = check_aliases(&declarations, Some((&namespace, project_context))) {
            let rendered: Vec<String> = errors
                .iter()
                .map(|error| schema_context.borrow().render(error))
                .collect();
            schema_errors.push(format!(
                "Schema '{}' failed alias resolution:\n{}",
                namespace.join("::"),
                rendered.join("\n\n")
            ));
            continue;
        }

        if let Err(errors) =
            crate::schema::ir::compiler::annotation_forms::check_annotation_forms(&declarations)
        {
            let rendered: Vec<String> = errors
                .iter()
                .map(|error| schema_context.borrow().render(error))
                .collect();
            schema_errors.push(format!(
                "Schema '{}' has invalid annotations:
{}",
                namespace.join("::"),
                rendered.join("

")
            ));
            continue;
        }

        if let Err(errors) = crate::schema::ir::compiler::bounds::check_bounds(
            &declarations,
            Some((&namespace, project_context)),
        ) {
            let rendered: Vec<String> = errors
                .iter()
                .map(|error| schema_context.borrow().render(error))
                .collect();
            schema_errors.push(format!(
                "Schema '{}' has invalid sizes:\n{}",
                namespace.join("::"),
                rendered.join("\n\n")
            ));
            continue;
        }

        if let Err(errors) = check_settings_conflicts(&declarations) {
            let rendered: Vec<String> = errors
                .iter()
                .map(|error| schema_context.borrow().render(error))
                .collect();
            schema_errors.push(format!(
                "Schema '{}' has invalid settings:\n{}",
                namespace.join("::"),
                rendered.join("\n\n")
            ));
            continue;
        }

        let mut frozen_units = IncrementalInterpreter::from_declarations_with_context(
            declarations.clone(),
            &namespace,
            project_context,
        );

        // Inject Namespace unit
        let namespace_joined = schema_context.borrow().namespace_joined();
        frozen_units.insert(0, FrozenUnit::Namespace(namespace_joined.clone()));
        // What each protocol takes from the package is read before the
        // package's handshake is frozen in, which makes it look its own.
        let inherits = crate::schema::ir::unverified::inherits(&frozen_units);
        wire.freeze_handshake(&mut frozen_units);
        crate::schema::ir::unverified::freeze_with(
            &mut frozen_units,
            &crate::schema::ir::unverified::Encodings::of(project_context),
            package_unverified,
            &inherits,
        );
        package_covered.extend(crate::schema::ir::unverified::package_covered_by(&frozen_units));
        // What the package's settings and encodings give each protocol up,
        // as chains (core#314), now that what acknowledges it is frozen.
        let mut protocol_chains = setting_chains(&frozen_units, &inherits, project_context);
        // Strict mode (`annotations.unverified.strict`): where it applies, what
        // a package setting gives up is acknowledged beside the setting.
        let strict = crate::schema::ir::compiler::strict::Strict::of(&frozen_units, &own_settings);
        let mut strict_errors = crate::schema::ir::compiler::strict::check_package_default(
            &frozen_units,
            &strict,
            &crate::schema::ir::unverified::Encodings::of(project_context),
            &inherits,
        );
        // Settings gate what the schema's author wrote; the package's
        // framing is the package's choice, so it's added after the snapshot
        // enforcement checks.
        let written_units = frozen_units.clone();
        wire.freeze_framing(&mut frozen_units);
        // Default bounds, from the package's settings and the schema's
        // (core#98), stored resolved at each position.
        crate::schema::ir::compiler::bounds::apply_default_bounds(&mut frozen_units, &own_settings);
        use crate::schema::ir::compiler::bounds::{self, Foreign};
        let foreign = |name: &str| {
            imports_foreign(name, &declarations, &namespace, project_context, &own_namespaces)
        };
        let imported = |name: &str| !matches!(foreign(name), Foreign::Bounded);
        let tails = |name: &str| {
            imports_tails(name, &declarations, &namespace, project_context, &own_namespaces)
        };
        let bounded = bounds::check_bounded_chained_in(
            &mut frozen_units,
            &foreign,
            &tails,
            &strict,
            &project_context.config.name.value.to_string(),
        );
        for (protocol, chains) in bounded.chains.protocols {
            let held: &mut Chains = protocol_chains.entry(protocol).or_default();
            held.truncated |= chains.truncated;
            for chain in chains.chains {
                held.add(chain);
            }
        }
        *schema_context.borrow().protocol_chains.borrow_mut() = protocol_chains;
        *schema_context.borrow().decl_chains.borrow_mut() = Some(bounded.chains.declarations);
        // A chain with a part this build can't see counts as given up, and a
        // build refuses it (fail closed). A full build sees every part.
        let own_name = project_context.config.name.value.to_string();
        let unseen = {
            let schema = schema_context.borrow();
            let held = schema.protocol_chains.borrow();
            unseen_chains(&frozen_units, &held, &own_name)
        };
        if !unseen.is_empty() {
            let rendered: Vec<String> =
                unseen.iter().map(|error| schema_context.borrow().render(error)).collect();
            schema_errors.push(format!(
                "Schema '{}' has chains this build can't see:\n{}",
                namespace_joined,
                rendered.join("\n\n")
            ));
        }
        // A protocol with more chains than a consumer can accept one by one is
        // refused here, in its own package, so that nobody publishes one that
        // can't be accepted (core#317).
        let too_many = {
            let schema = schema_context.borrow();
            let held = schema.protocol_chains.borrow();
            too_many_chains(&frozen_units, &held)
        };
        if !too_many.is_empty() {
            let rendered: Vec<String> = too_many
                .iter()
                .map(|error| schema_context.borrow().render(error))
                .collect();
            schema_errors.push(format!(
                "Schema '{}' has protocols with too many chains:\n{}",
                namespace_joined,
                rendered.join("\n\n")
            ));
        }
        let unbounded = bounded.errors;
        strict_errors.extend(bounded.strict);
        strict_errors.extend(crate::schema::ir::compiler::strict::check_keyed(&frozen_units, &strict));
        // Advice on where a marker could sit narrower: not a warning, which the
        // build's own outcome is read from, but it can be silenced or raised
        // like one (`diagnostics."unverified::narrower-placement".level`).
        let (hints, escalated) = resolve_diagnostic_overrides(
            &frozen_units, bounded.hints, &own_settings, &package_settings_spans,
        );
        schema_context.borrow().hints.borrow_mut().extend(hints);
        strict_errors.extend(escalated);
        let exported = bounds::unbounded_declarations(&frozen_units, &imported);
        *schema_context.borrow().unbounded.borrow_mut() = Some(exported);
        *schema_context.borrow().acknowledged.borrow_mut() =
            Some(bounds::acknowledged_declarations(&frozen_units, &foreign));
        let (warnings, fatal) = resolve_diagnostic_overrides(
            &frozen_units, bounded.warnings, &own_settings, &package_settings_spans,
        );
        schema_context.borrow().warnings.borrow_mut().extend(warnings);
        if !fatal.is_empty() {
            let rendered: Vec<String> =
                fatal.iter().map(|error| schema_context.borrow().render(error)).collect();
            schema_errors.push(format!(
                "Schema '{}' has a diagnostic escalated to a build failure:\n{}",
                namespace_joined,
                rendered.join("\n\n")
            ));
        }
        if !strict_errors.is_empty() {
            let rendered: Vec<String> =
                strict_errors.iter().map(|error| schema_context.borrow().render(error)).collect();
            schema_errors.push(format!(
                "Schema '{}' breaks strict mode for `@unverified` (`annotations.unverified.strict`):\n{}",
                namespace_joined,
                rendered.join("\n\n")
            ));
        }
        if !unbounded.is_empty() {
            let rendered: Vec<String> =
                unbounded.iter().map(|error| schema_context.borrow().render(error)).collect();
            schema_errors.push(format!(
                "Schema '{}' has values without a maximum:\n{}",
                namespace_joined,
                rendered.join("\n\n")
            ));
        }

        let imports = ProjectImports {
            declarations: &declarations,
            namespace: &namespace,
            project: project_context,
        };
        match validation::validate_with(&frozen_units, &imports) {
            Ok(warnings) => {
                let (warnings, fatal) = resolve_diagnostic_overrides(
                    &frozen_units, warnings, &own_settings, &package_settings_spans,
                );
                schema_context.borrow().warnings.borrow_mut().extend(warnings);
                if !fatal.is_empty() {
                    let rendered: Vec<String> = fatal
                        .iter()
                        .map(|error| schema_context.borrow().render(error))
                        .collect();
                    schema_errors.push(format!(
                        "Schema '{}' has a diagnostic escalated to a build failure:\n{}",
                        namespace_joined,
                        rendered.join("\n\n")
                    ));
                }
            }
            Err(errors) => {
                let rendered: Vec<String> = errors
                    .iter()
                    .map(|error| schema_context.borrow().render(error))
                    .collect();
                schema_errors.push(format!(
                    "Schema '{}' failed validation:\n{}",
                    namespace_joined,
                    rendered.join("\n\n")
                ));
            }
        }

        // Words the package's edition deprecates or removes (core#102). Only
        // the package's own schemas get here: a dependency's arrive compiled
        // by its own package, under its own edition.
        let source = schema_context.borrow().codemap.files().first().map(|f| f.contents().to_string());
        if let Some(source) = source {
            let (removed, deprecated): (Vec<_>, Vec<_>) = crate::edition::deprecations(
                &source,
                project_context.edition(),
                crate::schema::idl::vocabulary::DEPRECATIONS,
            )
            .into_iter()
            .partition(|d| d.code == crate::edition::REMOVED);
            let (deprecated, fatal) = resolve_diagnostic_overrides(
                &frozen_units, deprecated, &own_settings, &package_settings_spans,
            );
            schema_context.borrow().warnings.borrow_mut().extend(deprecated);
            let failing: Vec<String> = removed
                .iter()
                .chain(&fatal)
                .map(|error| schema_context.borrow().render(error))
                .collect();
            if !failing.is_empty() {
                schema_errors.push(format!(
                    "Schema '{}' uses words its edition removed:\n{}",
                    namespace_joined,
                    failing.join("\n\n")
                ));
            }
        }

        // `@connection` isn't frozen, so the gate is handed it beside the
        // frozen units: `annotations.connection.allowed` governs it like any
        // annotation.
        let gated_units = match own_schemas.iter().position(|s| Rc::ptr_eq(s, schema_context)) {
            Some(index) => connection_sets::with_gate_units(&written_units, &connection_protocols, index),
            None => written_units.clone(),
        };
        if let Err(errors) =
            check_settings_enforcement(&gated_units, &own_settings, &package_settings_spans)
        {
            let rendered: Vec<String> = errors
                .iter()
                .map(|error| schema_context.borrow().render(error))
                .collect();
            schema_errors.push(format!(
                "Schema '{}' failed settings enforcement:\n{}",
                namespace_joined,
                rendered.join("\n\n")
            ));
        }

        *schema_context.borrow().frozen_schema.borrow_mut() = Some(frozen_units);
        schema_context.borrow().compile_state.borrow_mut().complete = true;
        first_own.get_or_insert_with(|| schema_context.clone());
    }
    ask_packages(&own_schemas);

    // Under a strict package, its `unverified` is keyed too.
    if let Some(package_unverified) = package_unverified {
        if crate::schema::ir::compiler::strict::package_strict(&own_settings) {
            let mut covered = package_covered.clone();
            covered.sort();
            covered.dedup();
            if let Some(error) = crate::schema::ir::compiler::strict::check_package_keyed(package_unverified, &covered) {
                schema_errors.push(crate::diagnostics::render(&error, "config.idp", ""));
            }
        }
    }

    // The package's `unverified` lists what none of its protocols give up
    // through its settings: a warning, on the first schema it compiled, as it
    // has no schema of its own to be on.
    if let (Some(package_unverified), Some(first), true) = (package_unverified, &first_own, schema_errors.is_empty()) {
        package_covered.sort();
        package_covered.dedup();
        let unused = validation::validator::check_package_unverified_used(package_unverified, &package_covered);
        let frozen = first.borrow().frozen_schema.borrow().clone().unwrap_or_default();
        let (warnings, fatal) =
            resolve_diagnostic_overrides(&frozen, unused, &own_settings, &package_settings_spans);
        first.borrow().warnings.borrow_mut().extend(warnings);
        schema_errors.extend(fatal.iter().map(|d| crate::diagnostics::render(d, "config.idp", "")));
    }

    if !schema_errors.is_empty() {
        bail!("{}", schema_errors.join("\n\n"));
    }

    Ok(())
}

/// The package's own `wire` and `handshake` names, once its dependencies
/// are known: a namespaced one has to be declared, by this package or a
/// dependency. Official ones were checked when the config froze.
fn check_package_encodings(
    project_context: &ProjectContext,
    format: Option<&str>,
    framing: &str,
    handshake: &str,
) -> Result<()> {
    use crate::encodings::{is_declared, undeclared, EncodingKind};

    let names = [
        (EncodingKind::Format, format, "wire.format"),
        (EncodingKind::Framing, Some(framing), "wire.framing"),
        (EncodingKind::Handshake, Some(handshake), "handshake"),
    ];
    for (kind, name, key) in names {
        let Some(name) = name else { continue };
        if !is_declared(project_context, kind, name) {
            bail!("config.idp's `{key}`: {}", undeclared(kind, name));
        }
    }
    Ok(())
}

/// The package's `connections` table, as `config.idp` states it. Its entries
/// were read when the config froze, which refused a malformed one; this reads
/// them again for the sets' own encodings.
fn package_connections(
    project_context: &ProjectContext,
) -> Result<Vec<(String, crate::package::config::ir::interpreter::freezing::SetEncodings)>> {
    use crate::package::config::idl::grammar::Value;

    let Some(assignment) = project_context
        .config
        .assignments
        .iter()
        .find(|assignment| assignment.value.key.text() == "connections")
    else {
        return Ok(vec![]);
    };
    let Value::Dictionary(items) = &assignment.value.value else {
        return Ok(vec![]);
    };
    crate::package::config::ir::interpreter::freezing::connections_table(&items.assignments)
        .map_err(|e| eyre::eyre!("config.idp's `connections`: {e}"))
}

/// The encodings each set of `connections` states, held to the names a package
/// can declare, as the package's own are ([`check_package_encodings`]).
fn check_connection_encodings_declared(
    project_context: &ProjectContext,
    table: &[(String, crate::package::config::ir::interpreter::freezing::SetEncodings)],
) -> Result<()> {
    use crate::encodings::{is_declared, undeclared, EncodingKind};

    for (set, encodings) in table {
        let names = [
            (EncodingKind::Format, encodings.format.as_deref(), "wire.format"),
            (EncodingKind::Framing, encodings.framing.as_deref(), "wire.framing"),
            (EncodingKind::Handshake, encodings.handshake.as_ref().map(|(name, _)| name.as_str()), "handshake"),
        ];
        for (kind, name, key) in names {
            let Some(name) = name else { continue };
            if !is_declared(project_context, kind, name) {
                bail!("config.idp's `connections.{set}.{key}`: {}", undeclared(kind, name));
            }
        }
    }
    Ok(())
}

/// The findings grouped by the schema they are about, in the order of its
/// first, and those about `config.idp` (`None`) last.
fn connection_findings_by_schema(
    findings: &[connection_sets::Finding],
) -> Vec<(Option<usize>, Vec<crate::diagnostics::Diagnostic>)> {
    let mut grouped: Vec<(Option<usize>, Vec<crate::diagnostics::Diagnostic>)> = vec![];
    for finding in findings {
        match grouped.iter_mut().find(|(schema, _)| *schema == finding.schema) {
            Some((_, diagnostics)) => diagnostics.push(finding.diagnostic.clone()),
            None => grouped.push((finding.schema, vec![finding.diagnostic.clone()])),
        }
    }
    grouped.sort_by_key(|(schema, _)| schema.is_none());
    grouped
}

/// The package's `unverified`, judged without its protocols: allowed by the
/// package's settings as `@unverified` is, and its keys and reasons sound.
fn check_package_unverified(
    package_unverified: &crate::schema::ir::frozen::unit::ConfigValue,
    package_settings: &crate::settings::SettingsDict,
) -> Result<()> {
    let mut problems = crate::schema::ir::compiler::settings::enforcement::check_package_annotation(
        "unverified",
        package_settings,
        &crate::settings::SettingsSpans::default(),
        "config.idp's `unverified` is held to the same gate as `@unverified`",
    )
    .err()
    .unwrap_or_default();
    problems.extend(validation::validator::check_package_unverified(package_unverified));
    if problems.is_empty() {
        return Ok(());
    }
    let rendered: Vec<String> = problems.iter().map(|d| crate::diagnostics::render(d, "config.idp", "")).collect();
    bail!("config.idp's `unverified` is invalid:\n{}", rendered.join("\n\n"))
}

/// What a schema with these `declarations` knows of `name`, as it uses it,
/// that another schema declares ([`SchemaContext::unbounded`]): a type that
/// holds a value without a maximum is [`Foreign::Unbounded`], or
/// [`Foreign::Acknowledged`] where a schema of this package (one of
/// `own`) marked the type, or what's under it, to give bounded size up
/// ([`SchemaContext::acknowledged`]). Every schema a `use` could bring it in
/// from is asked, and one not yet compiled answers unbounded: it fails
/// closed. Of several answers, the strictest.
///
/// [`SchemaContext::unbounded`]: crate::schema::ir::context::SchemaContext::unbounded
/// [`SchemaContext::acknowledged`]: crate::schema::ir::context::SchemaContext::acknowledged
fn imports_foreign(
    name: &str,
    declarations: &[rust_sitter::Spanned<Declaration>],
    namespace: &[String],
    project_context: &ProjectContext,
    own: &HashSet<Vec<String>>,
) -> Foreign {
    let mut answers: Vec<Foreign> = vec![];
    for (schema, symbol) in foreign_sources(name, declarations, namespace, project_context) {
        let schema = schema.borrow();
        if schema.namespace == namespace {
            continue;
        }
        let known = schema.unbounded.borrow().as_ref().map(|unbounded| unbounded.contains(&symbol));
        if !known.unwrap_or(true) {
            continue;
        }
        // Only this package's own markers cover a use in this package.
        let acknowledged = own.contains(&schema.namespace)
            .then(|| schema.acknowledged.borrow().as_ref().and_then(|a| a.get(&symbol).cloned()))
            .flatten();
        answers.push(match acknowledged {
            Some(acks) => Foreign::Acknowledged(
                acks.into_iter()
                    .map(|mut ack| {
                        ack.path = format!("{}::{}", schema.namespace_joined(), ack.path);
                        ack
                    })
                    .collect(),
            ),
            None => Foreign::Unbounded,
        });
    }

    if answers.iter().any(|a| matches!(a, Foreign::Unbounded)) {
        return Foreign::Unbounded;
    }
    let mut acks: Vec<Acknowledgement> = vec![];
    let mut any = false;
    for answer in answers {
        if let Foreign::Acknowledged(more) = answer {
            any = true;
            for ack in more {
                if !acks.contains(&ack) {
                    acks.push(ack);
                }
            }
        }
    }
    if any { Foreign::Acknowledged(acks) } else { Foreign::Bounded }
}

/// The schemas `name`, a name a schema with these `declarations` uses, may be
/// declared in, each with the name it has there: a qualified name names its
/// schema outright (core#290), any other is asked of every schema a `use`
/// could bring it in from.
fn foreign_sources(
    name: &str,
    declarations: &[rust_sitter::Spanned<Declaration>],
    namespace: &[String],
    project_context: &ProjectContext,
) -> Vec<(Rc<RefCell<SchemaContext>>, String)> {
    let resolver = ImportResolver::new(vec![], Default::default(), None);
    let (qualifier, bare) = match name.rsplit_once("::") {
        Some((qualifier, bare)) => (Some(qualifier), bare),
        None => (None, name),
    };
    let mut sources: Vec<(Rc<RefCell<SchemaContext>>, String)> = vec![];

    // A qualified name is a path from the package's root (core#290): it names
    // its schema outright, and no `use` of the schema is asked about it.
    let mut named_outright = false;
    if let Some(qualifier) = qualifier {
        let parts: Vec<String> = qualifier.split("::").map(str::to_string).collect();
        if let Some((schema, remaining)) =
            project_context.find_schema_by_import_namespace_parts(&parts)
        {
            if remaining.is_empty() {
                sources.push((schema, bare.to_string()));
                named_outright = true;
            }
        }
    }
    for decl in declarations.iter().filter(|_| !named_outright) {
        let Declaration::Use(use_stmt) = &decl.value else {
            continue;
        };
        let Ok(target) =
            resolve_use_to_schema(project_context, &resolver, namespace, &use_stmt.path)
        else {
            continue;
        };
        let Some(schema) = &target.schema else {
            continue;
        };
        let alias = use_stmt.alias.as_ref().map(|a| a.name.text.as_str());
        if !use_brings_into_scope(&target.resolved, &target.remaining, alias, bare) {
            continue;
        }
        // `use ns::Name as X` brings `Name` in as `X`.
        let symbol = match (alias, target.remaining.last()) {
            (Some(alias), Some(symbol)) if alias == bare => symbol.as_str(),
            _ => bare,
        };
        sources.push((Rc::clone(schema), symbol.to_string()));
    }
    sources
}

/// What a chain through `name`, a name another schema declares, continues
/// with (core#314): each path from the type to a cause that the schema's own
/// package recorded ([`SchemaContext::decl_chains`]), taken into this package
/// as a dependency's (named as this package names it) or as one of its own
/// schemas'. What it can't be told is unseen, and counts as given up: a
/// schema that recorded no chains for a type that holds a value without a
/// maximum, which is a part of the chain the build didn't compile.
fn imports_tails(
    name: &str,
    declarations: &[rust_sitter::Spanned<Declaration>],
    namespace: &[String],
    project_context: &ProjectContext,
    own: &HashSet<Vec<String>>,
) -> Tails {
    let mut all = Chains::default();
    for (schema, symbol) in foreign_sources(name, declarations, namespace, project_context) {
        let schema = schema.borrow();
        if schema.namespace == namespace {
            continue;
        }
        let known = schema.unbounded.borrow().as_ref().map(|unbounded| unbounded.contains(&symbol));
        if !known.unwrap_or(true) {
            continue;
        }
        let package = match own.contains(&schema.namespace) {
            true => PackageRef::own(),
            false => dependency_ref(project_context, schema.namespace.first().map(String::as_str).unwrap_or_default()),
        };
        let recorded = schema.decl_chains.borrow().as_ref().and_then(|chains| chains.get(&symbol).cloned());
        match recorded {
            Some(recorded) if !recorded.chains.is_empty() => {
                all.truncated |= recorded.truncated;
                for chain in recorded.chains {
                    all.add(if package.is_own() { chain } else { chain.rebased(&package) });
                }
            }
            _ => {
                return Tails::Unseen {
                    package: (!package.is_own()).then_some(package),
                    why: format!(
                        "`{}::{symbol}` holds a value without a maximum, and the build recorded no chain behind it",
                        schema.namespace_joined()
                    ),
                };
            }
        }
    }
    if all.chains.is_empty() {
        return Tails::Unseen {
            package: None,
            why: format!("no schema this build compiled declares `{name}`"),
        };
    }
    Tails::Seen(all)
}

/// The dependency `name` of the package being built, as a chain names it, with
/// its `id`.
fn dependency_ref(project_context: &ProjectContext, name: &str) -> PackageRef {
    let id = project_context
        .dependency_configs
        .iter()
        .find(|(dependency, _)| dependency == name)
        .and_then(|(_, units)| crate::package::config::ir::frozen::package_id(units));
    PackageRef::named(name, id.map(str::to_string))
}

const TOO_MANY_CHAINS: crate::diagnostics::DiagnosticCode =
    crate::diagnostics::DiagnosticCode::error("unverified::too-many-chains");

/// The protocols of `units` with more chains to what they give up than a
/// consumer's acceptance can pin ([`crate::schema::ir::unverified::pin::too_many`]),
/// each as an error that says to bound the shared type or field: a marker
/// removes no chain, so asking for a narrower one would be no help.
fn too_many_chains(
    units: &[FrozenUnit],
    protocol_chains: &HashMap<String, Chains>,
) -> Vec<crate::diagnostics::Diagnostic> {
    use crate::schema::ir::unverified::pin;

    let mut errors = vec![];
    for unit in units {
        let FrozenUnit::Protocol(unit_items::Protocol { name, span, .. }) = unit else {
            continue;
        };
        let Some(chains) = protocol_chains.get(name) else {
            continue;
        };
        if pin::too_many(chains) {
            errors.push(
                crate::diagnostics::Diagnostic::new(TOO_MANY_CHAINS, pin::too_many_message(name))
                    .with_help(pin::TOO_MANY_HELP)
                    .with_span(*span),
            );
        }
    }
    errors
}

const UNSEEN: crate::diagnostics::DiagnosticCode = crate::diagnostics::DiagnosticCode::error("unverified::unseen");

/// The protocols of `units` whose chains have a part the build can't see
/// ([`ChainCause::Unseen`](crate::schema::ir::unverified::chain::ChainCause::Unseen)),
/// each as an error naming the package that can't be seen (core#314). What
/// can't be seen counts as given up, so a build never judges a protocol with
/// less than the whole chain.
fn unseen_chains(
    units: &[FrozenUnit],
    protocol_chains: &HashMap<String, Chains>,
    own: &str,
) -> Vec<crate::diagnostics::Diagnostic> {
    use crate::schema::ir::unverified::chain::{text, Chain, ChainCause};

    let mut errors = vec![];
    for unit in units {
        let FrozenUnit::Protocol(unit_items::Protocol { name, span, .. }) = unit else { continue };
        let Some(chains) = protocol_chains.get(name) else { continue };
        let unseen: Vec<&Chain> = chains
            .chains
            .iter()
            .filter(|chain| matches!(chain.cause, ChainCause::Unseen { .. }))
            .collect();
        if unseen.is_empty() {
            continue;
        }
        let mut packages: Vec<String> = vec![];
        let mut reasons: Vec<String> = vec![];
        for chain in &unseen {
            if let ChainCause::Unseen { package, why } = &chain.cause {
                if let Some(package) = package.as_ref().filter(|package| !package.is_own()) {
                    let label = package.label(false);
                    if !packages.contains(&label) {
                        packages.push(label);
                    }
                }
                if !reasons.contains(why) {
                    reasons.push(why.clone());
                }
            }
        }
        let who = match packages.len() {
            0 => "a part of its chains".to_string(),
            _ => format!(
                "a part of its chains in {}",
                packages.iter().map(|p| format!("`{p}`")).collect::<Vec<_>>().join(", ")
            ),
        };
        let guarantees: Vec<&str> = {
            let mut found: Vec<&str> = vec![];
            for chain in &unseen {
                if !found.contains(&chain.guarantee.name()) {
                    found.push(chain.guarantee.name());
                }
            }
            found
        };
        let help = match packages.len() {
            0 => "make the part of the chain visible to the build: a build never judges with less than the whole chain".to_string(),
            _ => format!(
                "make {} visible to the build: a build never judges with less than the whole chain",
                packages.iter().map(|p| format!("`{p}`")).collect::<Vec<_>>().join(", ")
            ),
        };
        errors.push(
            crate::diagnostics::Diagnostic::new(
                UNSEEN,
                format!(
                    "protocol `{name}` gives up {} through {who} that this build can't see ({}), which counts as given up",
                    guarantees.iter().map(|g| format!("`{g}`")).collect::<Vec<_>>().join(", "),
                    reasons.join("; ")
                ),
            )
            .with_help(help)
            .with_notes(text::note(name, guarantees.first().copied().unwrap_or("bounded_size"), &unseen, own))
            .with_span(*span),
        );
    }
    errors
}

/// Which chains the package is asked about, and what acknowledges them there
/// (core#314, core#322): a package is asked about what its own protocols
/// reach, and a protocol that reaches a cause acknowledges it for every chain
/// to that position, whichever type the chain went through. So once every
/// schema of the package is compiled, a chain whose cause some protocol of the
/// package reaches is marked asked, and the markers that protocol's own path
/// has are added to its link. What each chain had before is the markers on its
/// own path; a chain through a type no protocol of the package reaches
/// the cause through is not asked, and says so.
fn ask_packages(own: &[Rc<RefCell<SchemaContext>>]) {
    use crate::schema::ir::frozen::unit::Guarantee;
    use crate::schema::ir::unverified::chain::Chain;

    // The cause's position: where the last hop is, and what is there. A chain
    // with no hops holds the cause in an argument, which only its protocol
    // reaches.
    let position = |chain: &Chain| {
        let entries = if chain.hops.is_empty() { chain.entries.clone() } else { vec![] };
        (chain.hops.last().cloned(), format!("{:?}", chain.cause), entries)
    };
    let mut reached: HashMap<_, Vec<Acknowledgement>> = HashMap::new();
    for schema in own {
        for chains in schema.borrow().protocol_chains.borrow().values() {
            for chain in chains.of(Guarantee::BoundedSize) {
                let Some(link) = chain.links.first().filter(|link| link.package.is_own()) else { continue };
                let acks = reached.entry(position(chain)).or_default();
                for ack in &link.acknowledged_by {
                    if !acks.contains(ack) {
                        acks.push(ack.clone());
                    }
                }
            }
        }
    }
    if reached.is_empty() {
        return;
    }
    let apply = |chains: &mut Chains| {
        for chain in chains.chains.iter_mut().filter(|c| c.guarantee == Guarantee::BoundedSize) {
            let Some(acks) = reached.get(&position(chain)) else { continue };
            let Some(link) = chain.links.first_mut().filter(|link| link.package.is_own()) else { continue };
            link.asked = true;
            for ack in acks {
                if !link.acknowledged_by.contains(ack) {
                    link.acknowledged_by.push(ack.clone());
                }
            }
        }
    };
    for schema in own {
        let schema = schema.borrow();
        schema.protocol_chains.borrow_mut().values_mut().for_each(apply);
        let mut declarations = schema.decl_chains.borrow_mut();
        if let Some(declarations) = declarations.as_mut() {
            declarations.values_mut().for_each(apply);
        }
    }
}

/// The chains to the causes each protocol's package settings and encodings
/// give it (core#314), by protocol name: what `unverified::chains` says of
/// each, with the package that declared an encoding named.
fn setting_chains(
    units: &[FrozenUnit],
    inherits: &[crate::schema::ir::unverified::Inherits],
    project_context: &ProjectContext,
) -> HashMap<String, Chains> {
    use crate::schema::ir::unverified;

    let mut found = HashMap::new();
    if !units.iter().any(|unit| matches!(unit, FrozenUnit::Protocol(_))) {
        return found;
    }
    let encodings = unverified::Encodings::of(project_context);
    let own_config = project_context.config_frozen.as_deref().unwrap_or(&[]);
    let declares = |units: &[crate::package::config::ir::frozen::FrozenUnit],
                    kind: crate::encodings::EncodingKind,
                    name: &str| {
        units.iter().any(|unit| {
            matches!(unit, crate::package::config::ir::frozen::FrozenUnit::Encoding { name: n, kind: k, .. } if n == name && *k == kind)
        })
    };
    let declared_in = |kind: crate::encodings::EncodingKind, name: &str| -> Option<PackageRef> {
        if declares(own_config, kind, name) {
            return Some(PackageRef::own());
        }
        let (dependency, _) = project_context.dependency_configs.iter().find(|(_, units)| declares(units, kind, name))?;
        Some(dependency_ref(project_context, dependency))
    };

    let mut inherits = inherits.iter();
    for unit in units {
        let FrozenUnit::Protocol(unit_items::Protocol { name, parameters, .. }) = unit else { continue };
        let inherited = inherits.next().copied().unwrap_or_default();
        let mut chains = Chains::default();
        for chain in unverified::chains(parameters, &encodings, inherited, &declared_in) {
            chains.add(chain);
        }
        if !chains.chains.is_empty() {
            found.insert(name.clone(), chains);
        }
    }
    found
}

/// The schemas to compile, each after the ones it imports, otherwise in
/// the order they were added.
fn compile_order(project_context: &ProjectContext) -> Vec<Rc<RefCell<SchemaContext>>> {
    let edges = schema_imports(project_context);
    let by_namespace: HashMap<String, &Rc<RefCell<SchemaContext>>> = project_context
        .schema_contexts
        .iter()
        .map(|s| (s.borrow().namespace_joined(), s))
        .collect();
    fn visit<'a>(
        node: &'a str,
        edges: &'a HashMap<String, HashSet<String>>,
        placed: &mut HashSet<&'a str>,
        order: &mut Vec<&'a str>,
    ) {
        if !placed.insert(node) {
            return;
        }
        let mut imports: Vec<&String> = edges.get(node).into_iter().flatten().collect();
        imports.sort();
        for import in imports {
            visit(import, edges, placed, order);
        }
        order.push(node);
    }
    let namespaces: Vec<String> = project_context
        .schema_contexts
        .iter()
        .map(|s| s.borrow().namespace_joined())
        .collect();
    let mut placed = HashSet::new();
    let mut order = Vec::new();
    for namespace in &namespaces {
        visit(namespace, &edges, &mut placed, &mut order);
    }
    order
        .into_iter()
        .filter_map(|n| by_namespace.get(n).map(|s| Rc::clone(s)))
        .collect()
}

/// Build a same-project schema dependency graph from `use` declarations and
/// look for cycles (e.g. schema A `use`s something from B, and B `use`s
/// something from A). Returns the offending cycle's namespaces, if any.
fn detect_import_cycle(project_context: &ProjectContext) -> Option<Vec<String>> {
    let edges = schema_imports(project_context);

    let mut visited = HashSet::new();
    let mut visiting = HashSet::new();
    let mut path = Vec::new();

    for node in edges.keys() {
        if !visited.contains(node) {
            if let Some(cycle) = visit_for_cycle(node, &edges, &mut visited, &mut visiting, &mut path) {
                return Some(cycle);
            }
        }
    }

    None
}

/// Each schema's namespace, and the namespaces of the project's schemas
/// its `use` declarations import.
fn schema_imports(project_context: &ProjectContext) -> HashMap<String, HashSet<String>> {
    let resolver = ImportResolver::new(vec![], Default::default(), None);
    let mut edges: HashMap<String, HashSet<String>> = HashMap::new();

    for schema_context in project_context.schema_contexts.iter() {
        let schema_context = schema_context.borrow();
        let from_namespace = schema_context.namespace_joined();
        let mut depends_on = HashSet::new();

        // What the schema writes in a type reaches a schema too, with no `use`
        // for a full path (`package::billing::api::Invoice`): it is compiled
        // after it, and the two can't import each other. A dependency's
        // schemas arrive compiled, and are written against their own package.
        if !schema_context.compile_state.borrow().complete {
            let scope = Scope::new(
                &schema_context.declarations,
                &schema_context.namespace,
                project_context,
            );
            for written in crate::schema::ir::compiler::references::named_types(&schema_context.declarations) {
                if let Some(target) = scope.reaches(&written.name) {
                    let to_namespace = target.join("::");
                    if to_namespace != from_namespace {
                        depends_on.insert(to_namespace);
                    }
                }
            }
        }

        for decl in &schema_context.declarations {
            if let Declaration::Use(use_stmt) = &decl.value {
                let Ok(target) = resolve_use_to_schema(
                    project_context,
                    &resolver,
                    &schema_context.namespace,
                    &use_stmt.path,
                ) else {
                    continue;
                };

                if let Some(target_schema) = target.schema {
                    let to_namespace = target_schema.borrow().namespace_joined();
                    if to_namespace != from_namespace {
                        depends_on.insert(to_namespace);
                    }
                }
            }
        }

        edges.insert(from_namespace, depends_on);
    }

    edges
}

fn visit_for_cycle(
    node: &str,
    edges: &HashMap<String, HashSet<String>>,
    visited: &mut HashSet<String>,
    visiting: &mut HashSet<String>,
    path: &mut Vec<String>,
) -> Option<Vec<String>> {
    if visiting.contains(node) {
        let start = path.iter().position(|n| n == node).unwrap_or(0);
        let mut cycle = path[start..].to_vec();
        cycle.push(node.to_string());
        return Some(cycle);
    }
    if visited.contains(node) {
        return None;
    }

    visiting.insert(node.to_string());
    path.push(node.to_string());

    if let Some(targets) = edges.get(node) {
        for target in targets {
            if let Some(cycle) = visit_for_cycle(target, edges, visited, visiting, path) {
                return Some(cycle);
            }
        }
    }

    path.pop();
    visiting.remove(node);
    visited.insert(node.to_string());

    None
}

#[cfg(test)]
mod unseen_tests {
    use super::*;
    use crate::schema::ir::frozen::unit::Guarantee;
    use crate::schema::ir::unverified::chain::{Chain, ChainCause, PackageLink};

    fn protocol(name: &str) -> FrozenUnit {
        FrozenUnit::Protocol(unit_items::Protocol {
            docstring: String::new(),
            parameters: vec![],
            name: name.to_string(),
            functions: vec![],
            span: (0, 6),
        })
    }

    fn chain(cause: ChainCause) -> Chain {
        Chain {
            guarantee: Guarantee::BoundedSize,
            entries: vec!["Orders.send(b)".to_string()],
            hops: vec![],
            cause,
            links: vec![PackageLink {
                package: PackageRef::own(),
                asked: true,
                acknowledged_by: vec![],
                origin: false,
            }],
        }
    }

    #[test]
    fn a_chain_the_build_cant_see_is_refused_naming_the_package() {
        let mut chains = Chains::default();
        chains.add(chain(ChainCause::Unseen {
            package: Some(PackageRef::named("models", None)),
            why: "its declaration wasn't compiled".to_string(),
        }));
        let held = HashMap::from([("Orders".to_string(), chains)]);
        let errors = unseen_chains(&[protocol("Orders")], &held, "app");
        let [error] = &errors[..] else { panic!("{errors:?}") };
        assert_eq!(error.code.id, "unverified::unseen");
        assert!(error.message.contains("protocol `Orders` gives up `bounded_size`"), "{}", error.message);
        assert!(error.message.contains("in `models`"), "{}", error.message);
        let help = error.help.as_deref().unwrap();
        assert!(help.contains("make `models` visible to the build"), "{help}");
        assert!(help.contains("never judges with less than the whole chain"), "{help}");
        assert!(!error.notes.is_empty());
    }

    #[test]
    fn a_chain_that_is_seen_is_not() {
        let mut chains = Chains::default();
        chains.add(chain(ChainCause::Unbounded { ty: "string".to_string() }));
        let held = HashMap::from([("Orders".to_string(), chains)]);
        assert!(unseen_chains(&[protocol("Orders")], &held, "app").is_empty());
    }
}
