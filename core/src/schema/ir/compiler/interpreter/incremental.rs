// Standard Uses
use std::collections::HashMap;

// Crate Uses
use crate::package::config::ir::context::ProjectContext;
use crate::schema::idl::grammar::{
    self, Annotation, AnnotationValue, Declaration, Expression, UsePath,
};
use crate::schema::ir::compiler::alias_resolution::check_aliases;
use crate::schema::ir::compiler::references::{check_references, declaration_of, Scope};
use crate::schema::ir::compiler::settings::resolution::check_settings_conflicts;
use crate::schema::ir::compiler::import_resolver::{
    check_imports, declared_symbol_names, importable_names, resolve_use_to_schema, size_constant,
    ImportResolver,
};
use crate::schema::ir::resolve::{declared_name, Import};
use crate::schema::ir::frozen::types::{Condition, Literal, TypeRef};
use crate::schema::ir::frozen::unit_items;
use crate::schema::ir::compiler::Compile;
use crate::schema::ir::frozen::unit::{ConfigValue, FrozenUnit};
use crate::diagnostics::Diagnostic;

// External Uses


pub struct IncrementalInterpreter {}

impl IncrementalInterpreter {
    /// Compile declarations with awareness of the rest of the project, so that
    /// `use`/`import` declarations pointing at other schemas in the same
    /// package resolve to real, verified references instead of raw path
    /// strings.
    pub fn from_declarations_with_context(
        declarations: Vec<rust_sitter::Spanned<Declaration>>,
        current_namespace: &[String],
        project_context: &ProjectContext,
    ) -> Vec<FrozenUnit> {
        Self::compile_declarations(declarations, Some((current_namespace, project_context)))
    }

    /// Like `compile_declarations`, but checks `use` statements (with
    /// `use_context`: each must resolve, see `check_imports`) and `type`
    /// aliases (duplicate names, cycles, unresolvable targets) first, and
    /// reports those as a dedicated `Result` instead of silently falling
    /// back to a per-use-site "Unknown type" diagnostic. The real `cli
    /// check`/`cli build` path (`interpret_context`) always does these checks
    /// itself before calling `from_declarations_with_context`; this is for
    /// callers (tests, or any future caller) that want the same guarantee
    /// without building a full `ProjectContext`-driven project.
    pub fn check_and_from_declarations(
        declarations: Vec<rust_sitter::Spanned<Declaration>>,
        use_context: Option<(&[String], &ProjectContext)>,
    ) -> Result<Vec<FrozenUnit>, Vec<Diagnostic>> {
        if let Some((current_namespace, project_context)) = use_context {
            // Both are reported, as `comline build` reports them.
            let mut errors = check_imports(&declarations, current_namespace, project_context)
                .err()
                .unwrap_or_default();
            errors.extend(
                check_references(&declarations, current_namespace, project_context)
                    .err()
                    .unwrap_or_default(),
            );
            if !errors.is_empty() {
                return Err(errors);
            }
        }
        check_aliases(&declarations, use_context)?;
        crate::schema::ir::compiler::bounds::check_bounds(&declarations, use_context)?;
        check_settings_conflicts(&declarations)?;
        let mut units = Self::compile_declarations(declarations, use_context);
        let package = match use_context {
            Some((_, project)) => crate::settings::effective::package_settings(project),
            None => crate::settings::defaults::built_in(),
        };
        crate::schema::ir::compiler::bounds::apply_default_bounds(&mut units, &package);
        Ok(units)
    }
}

impl Compile for IncrementalInterpreter {
    type Output = Vec<FrozenUnit>;

    fn from_declarations(declarations: Vec<rust_sitter::Spanned<Declaration>>) -> Self::Output {
        // On its own, a schema has the built-in settings under its own
        // blocks: their default bounds apply (core#98).
        let mut units = Self::compile_declarations(declarations, None);
        crate::schema::ir::compiler::bounds::apply_default_bounds(
            &mut units,
            &crate::settings::defaults::built_in(),
        );
        units
    }
}

impl IncrementalInterpreter {
    fn compile_declarations(
        declarations: Vec<rust_sitter::Spanned<Declaration>>,
        use_context: Option<(&[String], &ProjectContext)>,
    ) -> Vec<FrozenUnit> {
        tracing::debug!("Processing {} declarations...", declarations.len());

        // What the names written in the schema mean, in a project
        // (`references`). On its own, a schema has only what it declares.
        let written = declarations.clone();
        let scope = use_context
            .map(|(namespace, project)| Scope::new(&written, namespace, project));

        // Resolve the schema's error space up front: every locally-declared
        // `error` gets an ordinal in declaration order, then every distinct
        // error a function throws that *isn't* local gets the next slot, as
        // a re-exported import. `throws` then freezes as `u16`s.
        let ErrorPlan {
            ordinals: error_ordinals,
            foreign: foreign_errors,
        } = plan_error_space(&written, scope.as_ref());

        // A size that names a constant (`char[max MAX_NAME]`, core#98) is
        // stored resolved.
        let size = |name: &str| size_constant(&written, scope.as_ref(), name);

        let mut frozen_units: Vec<FrozenUnit> = vec![];

        for spanned_decl in declarations {
            let span = spanned_decl.span;

            match spanned_decl.value {
                Declaration::Import(import) => {
                    // Legacy import support
                    frozen_units.push(FrozenUnit::Import(unit_items::Import { path: import.path(), alias: None, span }));
                }
                Declaration::Use(use_stmt) => {
                    let alias = use_stmt.alias.as_ref().map(|a| a.name.text.clone());
                    let units = match use_context {
                        Some((current_namespace, project_context)) => resolve_use_declaration(
                            project_context,
                            current_namespace,
                            &use_stmt.path,
                            alias,
                            span,
                        ),
                        None => vec![FrozenUnit::Import(unit_items::Import { path: extract_use_path(&use_stmt.path), alias, span })],
                    };
                    frozen_units.extend(units);
                }
                Declaration::Const(const_decl) => {
                    let name = const_decl.name();
                    let type_def = const_decl.type_def();
                    let value = const_decl.value();

                    frozen_units.push(FrozenUnit::Constant(unit_items::Constant {
                        docstring: const_decl.docstring(),
                        name,
                        ty: TypeRef::from_grammar_sized(type_def, &size),
                        value: Literal::from_grammar(value),
                        span,
                    }));
                }
                Declaration::Struct(struct_def) => {
                    let struct_name = struct_def.name();
                    let fields = struct_def.fields();

                    let field_units: Vec<FrozenUnit> = fields
                        .iter()
                        .map(|field| {
                            let fname = field.name();
                            let field_type = field.field_type();

                            FrozenUnit::Field(unit_items::Field {
                                docstring: field.docstring(),
                                parameters: annotation_units(&field.annotations()),
                                optional: field.optional(),
                                name: fname,
                                ty: TypeRef::from_grammar_sized(field_type, &size),
                                default: field.default_value().and_then(Literal::from_grammar),
                                span: field.span,
                            })
                        })
                        .collect();

                    frozen_units.push(FrozenUnit::Struct(unit_items::Struct {
                        docstring: struct_def.docstring(),
                        parameters: annotation_units(&struct_def.annotations()),
                        name: struct_name,
                        fields: field_units,
                        span,
                    }));
                }
                Declaration::Enum(enum_def) => {
                    let enum_name = enum_def.name();
                    let variants = enum_def.variants();

                    let variant_units: Vec<FrozenUnit> = variants
                        .iter()
                        .map(|variant| {
                            FrozenUnit::EnumVariant(
                                variant.identifier().to_string(),
                                variant.span,
                            )
                        })
                        .collect();

                    frozen_units.push(FrozenUnit::Enum(unit_items::Enum {
                        docstring: enum_def.docstring(),
                        name: enum_name,
                        variants: variant_units,
                        span,
                    }));
                }
                Declaration::Protocol(protocol) => {
                    let protocol_name = protocol.name();
                    let functions = protocol.functions();

                    let function_units: Vec<FrozenUnit> = functions
                        .iter()
                        .map(|func| {
                            let func_name = func.name();
                            let args_opt = func.args();
                            let ret_opt = func.return_type();

                            let arguments = if let Some(arg_list) = args_opt {
                                let first_arg = arg_list.first();
                                let rest_args = arg_list.rest();

                                let mut args =
                                    vec![crate::schema::ir::frozen::unit::FrozenArgument {
                                        name: first_arg
                                            .name()
                                            .map(|n| n.as_str().to_string())
                                            .unwrap_or_else(|| "arg0".to_string()),
                                        ty: TypeRef::from_grammar_sized(first_arg.arg_type(), &size),
                                        span: first_arg.arg_type_span(),
                                        parameters: annotation_units(&first_arg.annotations()),
                                    }];

                                for (i, comma_arg) in rest_args.iter().enumerate() {
                                    let arg = comma_arg.arg_type();
                                    args.push(crate::schema::ir::frozen::unit::FrozenArgument {
                                        name: arg
                                            .name()
                                            .map(|n| n.as_str().to_string())
                                            .unwrap_or_else(|| format!("arg{}", i + 1)),
                                        ty: TypeRef::from_grammar_sized(arg.arg_type(), &size),
                                        span: arg.arg_type_span(),
                                        parameters: annotation_units(&arg.annotations()),
                                    });
                                }
                                args
                            } else {
                                vec![]
                            };

                            let return_type = ret_opt
                                .as_ref()
                                .map(|rt| TypeRef::from_grammar_sized(rt.return_type(), &size));

                            FrozenUnit::Function(unit_items::Function {
                                name: func_name,
                                parameters: annotation_units(&func.annotations()),
                                arguments,
                                _return: return_type,
                                docstring: func.docstring().unwrap_or_default(),
                                throws: func
                                    .throws()
                                    .into_iter()
                                    .map(|name| {
                                        // Every throw name was given a slot by
                                        // `plan_error_space`; the default is a
                                        // defensive fallback only.
                                        error_ordinals.get(&name).copied().unwrap_or(0)
                                    })
                                    .collect(),
                                span: func.span,
                            })
                        })
                        .collect();

                    frozen_units.push(FrozenUnit::Protocol(unit_items::Protocol {
                        docstring: protocol.docstring().unwrap_or_default(),
                        name: protocol_name,
                        functions: function_units,
                        parameters: annotation_units(&protocol.annotations()),
                        span,
                    }));
                }
                Declaration::Error(error_decl) => {
                    // Local errors keep the ordinal `plan_error_space` gave
                    // them; `None` only if a Protocol arm somehow references a
                    // name before it's planned, which can't happen.
                    let ordinal = error_ordinals.get(&error_decl.name()).copied().unwrap_or(0);
                    frozen_units.push(frozen_error(&error_decl, ordinal, None, Some(span), &size));
                }
                Declaration::Settings(settings_def) => {
                    let entries: Vec<_> = settings_def
                        .entries()
                        .iter()
                        .map(|entry| entry.value.to_path_value())
                        .collect();

                    // `check_settings_conflicts` (run earlier by
                    // `check_and_from_declarations`) already rejects a
                    // conflicting block on the real `comline build`/`check`
                    // path - this lenient fallback only matters for a
                    // caller that skips that pre-pass entirely (e.g.
                    // `from_declarations`/`from_source`).
                    let values = crate::settings::desugar::desugar(&entries)
                        .unwrap_or_else(|_conflicts| crate::settings::desugar::desugar_lenient(&entries));

                    // Origin span per leaf, keyed the same dotted-path way
                    // `values` itself is read back via `get_path` - a
                    // diagnostics-only sidecar, not part of `desugar`'s
                    // nested tree (see `FrozenUnit::Settings`'s doc comment).
                    let spans = crate::settings::SettingsSpans(
                        settings_def
                            .entries()
                            .iter()
                            .map(|entry| (entry.value.key_path().join("."), entry.span))
                            .collect(),
                    );

                    frozen_units.push(FrozenUnit::Settings(unit_items::Settings {
                        docstring: settings_def.docstring(),
                        name: settings_def.name(),
                        values,
                        spans,
                    }));
                }
                Declaration::Validator(validator_def) => {
                    let properties = freeze_validator_properties_sized(&validator_def, &size);

                    let asserts = validator_def
                        .asserts()
                        .into_iter()
                        .map(|a| FrozenUnit::Assert(unit_items::Assert {
                            condition: a.condition.reconstruct(),
                            message: a.message.value.template(),
                            references: a.condition.member_paths(),
                            expr: Condition::from_grammar(&a.condition),
                            message_span: Some(a.message.span),
                            uninterpolated: a.message.value.uninterpolated(),
                        }))
                        .collect();

                    let targets =
                        validator_def.targets().into_iter().map(|t| TypeRef::from_grammar_sized(t, &size)).collect();

                    frozen_units.push(FrozenUnit::Validator(unit_items::Validator {
                        docstring: validator_def.docstring(),
                        properties,
                        name: validator_def.name(),
                        targets,
                        expression_block: Box::new(FrozenUnit::ExpressionBlock { asserts }),
                        span,
                        validate_span: validator_def.validate_span(),
                    }));
                }
                Declaration::TypeAlias(alias) => {
                    // Transparent like Rust's own `type`: a reference to
                    // this alias elsewhere (a field, an argument, ...)
                    // freezes to a plain `TypeRef::Named` just like any
                    // struct/enum reference does - no substitution happens
                    // here. The alias's *own* target freezes the same way,
                    // one level, as written (an alias-of-alias stays a
                    // `Named` reference to the other alias, not flattened) -
                    // a generator renders it with the same type mapping it
                    // uses everywhere else, plus one new top-level case to
                    // emit the declaration itself.
                    frozen_units.push(FrozenUnit::TypeAlias(unit_items::TypeAlias {
                        docstring: alias.docstring(),
                        parameters: annotation_units(&alias.annotations()),
                        name: alias.name(),
                        target: TypeRef::from_grammar_sized(alias.target_type(), &size),
                        span,
                    }));
                }
            }
        }

        // A qualified name is frozen as its path from the package's root
        // (core#290): `api::Invoice` after `use package::billing::api`, an
        // alias's `b::Invoice` and a full `package::billing::api::Invoice` are
        // all `billing::api::Invoice`. A bare name is frozen as written, but
        // for a constant or a validator that a `use` renamed.
        if let Some(scope) = &scope {
            scope.freeze(&mut frozen_units);
        }

        // Re-exported foreign errors named by a `throws`, in ordinal order,
        // after the local declarations.
        let reexports: Vec<FrozenUnit> = foreign_errors
            .iter()
            .map(|(name, ordinal)| {
                reexported_error(name, *ordinal, &written, scope.as_ref(), &frozen_units)
            })
            .collect();
        frozen_units.extend(reexports);

        tracing::debug!("Generated {} IR units", frozen_units.len());
        for unit in &frozen_units {
            tracing::trace!("  {:?}", unit);
        }
        // Return the generated IR units for testing/validation
        frozen_units
    }
}

/// The error space of one schema: every name it throws an error by, mapped to
/// the error's schema-global ordinal, and the names (with their ordinals, in
/// order) of the errors it doesn't declare, each a slot after its own.
struct ErrorPlan {
    ordinals: HashMap<String, u16>,
    foreign: Vec<(String, u16)>,
}

/// Assign schema-global error ordinals: locally-declared `error`s take
/// `0..N` in declaration order; each distinct error a function throws that
/// isn't local takes the next. Every throw name ends up with a stable `u16`,
/// and two names of one error (`Failed` and `common::Failed`, which `scope`
/// says are the same) with one.
fn plan_error_space(
    declarations: &[rust_sitter::Spanned<Declaration>],
    scope: Option<&Scope>,
) -> ErrorPlan {
    let mut ordinals: HashMap<String, u16> = HashMap::new();
    let mut next: u16 = 0;

    // Locals, in declaration order. A duplicate `error` name (a validation
    // error, reported elsewhere) keeps the first slot.
    for decl in declarations {
        if let Declaration::Error(error_decl) = &decl.value {
            ordinals.entry(error_decl.name()).or_insert_with(|| {
                let ord = next;
                next += 1;
                ord
            });
        }
    }
    let own = |name: &String| (scope.map(|s| s.namespace.clone()).unwrap_or_default(), name.clone());
    // Each error's slot, by where it is declared.
    let mut slots: HashMap<(Vec<String>, String), u16> =
        ordinals.iter().map(|(name, ordinal)| (own(name), *ordinal)).collect();

    // Foreign errors named by a `throws`, first-reference order.
    let mut foreign = vec![];
    for decl in declarations {
        let Declaration::Protocol(protocol) = &decl.value else {
            continue;
        };
        for func in protocol.functions() {
            for name in func.throws() {
                if ordinals.contains_key(&name) {
                    continue;
                }
                let target = scope.and_then(|scope| scope.resolve(&name).ok()?.target);
                let slot = target.as_ref().and_then(|target| slots.get(target).copied());
                let ordinal = slot.unwrap_or_else(|| {
                    foreign.push((name.clone(), next));
                    next += 1;
                    next - 1
                });
                slots.extend(target.map(|target| (target, ordinal)));
                ordinals.insert(name, ordinal);
            }
        }
    }

    ErrorPlan { ordinals, foreign }
}

/// The slot of an error the schema with these `declarations` throws as `name`
/// and doesn't declare: a re-export of the one `scope` says the name is, or a
/// `<unresolved: Name>` marker. `units` are the schema's own.
///
/// The names in a re-exported error are its own schema's, and are read in this
/// one, so they are frozen as paths, but for those this schema has the same
/// thing by: a type it imports too is `Data` in both.
fn reexported_error(
    name: &str,
    ordinal: u16,
    declarations: &[rust_sitter::Spanned<Declaration>],
    scope: Option<&Scope>,
    units: &[FrozenUnit],
) -> FrozenUnit {
    let known = match scope {
        Some(scope) => scope.declared(name, |declaring, declaration| match declaration {
            Declaration::Error(error_decl) => {
                // Sized by the declaring schema's own constants.
                let size = |n: &str| size_constant(declaring.declarations, Some(declaring), n);
                let from = Some(declaring.namespace.join("::"));
                let mut error = frozen_error(error_decl, ordinal, from, None, &size);
                declaring.freeze_reexported(&mut error, &|name, path| {
                    scope.path_to(name).as_deref() == Some(path) || brings(units, name, path)
                });
                Ok(error)
            }
            other => Err(declaration_kind(other)),
        }),
        None => declaration_of(declarations, name).map(|other| Err(declaration_kind(other))),
    };
    // It names something that isn't an `error` - a `struct`, an `enum` - or
    // nothing at all. The two deserve different messages, so mark which it is
    // and let `validate` phrase it; see `NOT_AN_ERROR_PREFIX` /
    // `UNRESOLVED_PREFIX`.
    let marker = match known {
        Some(Ok(error)) => return error,
        Some(Err(Some(kind))) => format!("{NOT_AN_ERROR_PREFIX}{name}: {kind}>"),
        Some(Err(None)) | None => format!("{UNRESOLVED_PREFIX}{name}>"),
    };
    FrozenUnit::Error(unit_items::Error {
        docstring: None,
        parameters: vec![],
        ordinal,
        imported_from: Some(marker),
        name: name.to_string(),
        message: String::new(),
        fields: vec![],
        span: None,
        message_span: None,
        uninterpolated: vec![],
    })
}

/// Whether what reads `units` takes the bare `name` for the declaration at
/// `path`: an import of theirs, and no other, brings it in. A whole-namespace
/// `use` is frozen as one import for each name the namespace has, so this is
/// wider than what the schema may write.
fn brings(units: &[FrozenUnit], name: &str, path: &str) -> bool {
    let mut paths = units
        .iter()
        .filter_map(Import::of)
        .filter(|import| import.bare() == Some(name))
        .map(|import| import.path)
        .peekable();
    !units.iter().any(|unit| declared_name(unit) == Some(name))
        && paths.peek().is_some()
        && paths.all(|brought| brought == path)
}

/// Freeze one `error` declaration - shared by a local declaration and a
/// re-exported import (which only differ in `ordinal` / `imported_from`).
/// `span` is `Some` only for a local declaration - see
/// [`FrozenUnit::Error`]'s own `span` doc for why a re-export's is `None`.
fn frozen_error(
    error_decl: &grammar::Error,
    ordinal: u16,
    imported_from: Option<String>,
    span: Option<(usize, usize)>,
    size: &dyn Fn(&str) -> Option<u64>,
) -> FrozenUnit {
    let field_units: Vec<FrozenUnit> = error_decl
        .fields()
        .iter()
        .map(|field| FrozenUnit::Field(unit_items::Field {
            docstring: field.docstring(),
            parameters: annotation_units(&field.annotations()),
            optional: field.optional(),
            name: field.name(),
            ty: TypeRef::from_grammar_sized(field.field_type(), size),
            default: field.default_value().and_then(Literal::from_grammar),
            span: field.span,
        }))
        .collect();

    FrozenUnit::Error(unit_items::Error {
        docstring: error_decl.docstring(),
        parameters: annotation_units(&error_decl.annotations()),
        ordinal,
        imported_from,
        name: error_decl.name(),
        message: error_decl.message().value.template(),
        fields: field_units,
        // A re-export's message was written, and is warned about, in the
        // schema declaring it.
        message_span: span.map(|_| error_decl.message().span),
        uninterpolated: match span {
            Some(_) => error_decl.message().value.uninterpolated(),
            None => Vec::new(),
        },
        span,
    })
}

/// Turn a declaration's annotations into frozen units, in source order.
///
/// A bare marker `@key` (no `=value`) becomes one `FrozenUnit::Property`
/// carrying `ConfigValue::Marker`. A scalar `@key = value` becomes the same
/// with the value's own typed form. A list `@key = [Name(k = v, ...), ...]`
/// (only `@validators` today) becomes one `FrozenUnit::ValidatorRef { name,
/// args }` per call, keeping the applied name and its keyword arguments
/// structured. A dictionary `@key = { k = v, ... }` becomes one `Property`
/// carrying `ConfigValue::Dict`, its entries in source order. `@deprecated` is the one special case: it freezes to
/// `FrozenUnit::Deprecated`, which carries its *semantics* (is-deprecated
/// plus an optional message) rather than its syntax - see
/// `deprecated_value`.
pub(crate) fn annotation_units(annotations: &[&Annotation]) -> Vec<FrozenUnit> {
    let mut units = Vec::new();
    for a in annotations {
        if a.key() == "deprecated" {
            units.push(FrozenUnit::Deprecated(deprecated_value(a)));
            continue;
        }
        // `@connection` is read and checked from the parsed schema
        // (`compiler::connection_sets`) and is not frozen: set membership
        // enters the frozen IR with core#302, so a package hashes the same
        // with the annotation as without it.
        if a.key() == crate::schema::idl::annotations::CONNECTION {
            continue;
        }
        // `@key(name = value, ...)` freezes as `@key = { name = value, ... }`.
        if let (None, Some(entries)) = (&a.assignment, a.keyed()) {
            units.push(FrozenUnit::Property {
                name: a.key(),
                value: ConfigValue::Dict(
                    entries.iter().map(|e| (e.name.text.clone(), config_value_of(&e.value))).collect(),
                ),
            });
            continue;
        }
        let Some(assignment) = &a.assignment else {
            units.push(FrozenUnit::Property { name: a.key(), value: ConfigValue::Marker });
            continue;
        };
        match &assignment.value {
            AnnotationValue::Scalar(expression) => units.push(FrozenUnit::Property {
                name: a.key(),
                value: config_value_of(expression),
            }),
            AnnotationValue::Dict(dict) => units.push(FrozenUnit::Property {
                name: a.key(),
                value: ConfigValue::Dict(
                    dict.entries
                        .iter()
                        .map(|e| (e.name.text.clone(), config_value_of(&e.value)))
                        .collect(),
                ),
            }),
            AnnotationValue::List(list) => {
                for call in &list.items {
                    units.push(FrozenUnit::ValidatorRef(unit_items::ValidatorRef {
                        name: call.name.text.clone(),
                        span: call.name.span,
                        arg_spans: call.args().iter().map(|arg| arg.name.span).collect(),
                        args: call
                            .args()
                            .iter()
                            .map(|arg| FrozenUnit::Property {
                                name: arg.name.text.clone(),
                                value: config_value_of(&arg.value),
                            })
                            .collect(),
                    }));
                }
            }
        }
    }
    units
}

/// One grammar `Expression` to its frozen, still-typed form. The single
/// place that mapping happens, for both annotation values and validator
/// call arguments - which previously took *different* text renderings of
/// the same expression (`render` strips a string's quotes, `as_text` keeps
/// them), so the two disagreed about what a value even was.
pub(crate) fn config_value_of(expression: &Expression) -> ConfigValue {
    use crate::schema::idl::grammar::BoolLiteral;
    match expression {
        Expression::Bool(BoolLiteral::True) => ConfigValue::Bool(true),
        Expression::Bool(BoolLiteral::False) => ConfigValue::Bool(false),
        Expression::Integer(i) => ConfigValue::Integer(i.value),
        Expression::String(s) => ConfigValue::Str(s.value.clone()),
        Expression::Identifier(i) => ConfigValue::Name(i.text.clone()),
        Expression::Path(p) => ConfigValue::Path(p.text.clone()),
        Expression::FString(f) => ConfigValue::FString(f.source()),
    }
}

/// `@deprecated`'s value, read from the real `Expression` before it would
/// otherwise collapse to text - this is what lets `true`/`false` be told
/// apart from a same-spelled free word, instead of `deprecation_of`
/// string-comparing already-flattened text.
fn deprecated_value(annotation: &Annotation) -> crate::schema::ir::frozen::unit::DeprecatedValue {
    use crate::schema::idl::grammar::{BoolLiteral, Expression};
    use crate::schema::ir::frozen::unit::DeprecatedValue;

    // `@deprecated(...)` is not a form it has.
    if annotation.keyed().is_some() {
        return DeprecatedValue::Malformed(annotation.value().unwrap_or_default());
    }
    let Some(assignment) = &annotation.assignment else {
        return DeprecatedValue::True; // bare marker
    };
    match &assignment.value {
        AnnotationValue::Scalar(Expression::Bool(BoolLiteral::True)) => DeprecatedValue::True,
        AnnotationValue::Scalar(Expression::Bool(BoolLiteral::False)) => DeprecatedValue::False,
        AnnotationValue::Scalar(Expression::String(s)) => DeprecatedValue::Message(s.value.clone()),
        _ => DeprecatedValue::Malformed(annotation.value().unwrap_or_default()),
    }
}

/// Marks a `! Name` that resolved to nothing at all - frozen into the
/// placeholder error's `imported_from`, which `validate` turns into a
/// diagnostic. Freeze cannot report, so it records.
pub(crate) const UNRESOLVED_PREFIX: &str = "<unresolved: ";

/// Marks a `! Name` that names a declaration which is not an `error` - a
/// `struct`, an `enum`. Only an `error` has a slot in the schema's
/// error space, so nothing else can be raised.
pub(crate) const NOT_AN_ERROR_PREFIX: &str = "<not an error: ";

/// What `declaration` is, where it isn't an `error` - the words an author
/// would recognise, article included so a diagnostic reads "is an enum" rather
/// than "is a enum".
fn declaration_kind(declaration: &Declaration) -> Option<&'static str> {
    match declaration {
        Declaration::Struct(_) => Some("a struct"),
        Declaration::Enum(_) => Some("an enum"),
        Declaration::Const(_) => Some("a constant"),
        Declaration::Protocol(_) => Some("a protocol"),
        Declaration::Validator(_) => Some("a validator"),
        Declaration::TypeAlias(_) => Some("a type alias"),
        _ => None,
    }
}

/// A validator's properties as `FrozenUnit::Field`s - its own schema's
/// lowering, and what an importing schema checks a call's arguments against.
pub fn freeze_validator_properties(validator: &crate::schema::idl::grammar::Validator) -> Vec<FrozenUnit> {
    freeze_validator_properties_sized(validator, &|_| None)
}

/// [`freeze_validator_properties`], a size that names a constant resolved
/// through `size`.
pub fn freeze_validator_properties_sized(
    validator: &crate::schema::idl::grammar::Validator,
    size: &dyn Fn(&str) -> Option<u64>,
) -> Vec<FrozenUnit> {
    validator
        .properties()
        .iter()
        .map(|prop| FrozenUnit::Field(unit_items::Field {
            docstring: prop.docstring(),
            parameters: vec![],
            optional: false,
            name: prop.name(),
            ty: TypeRef::from_grammar_sized(prop.property_type(), size),
            default: prop.default_value().and_then(Literal::from_grammar),
            span: prop.span,
        }))
        .collect()
}

/// Extract path string from UsePath enum
/// TODO: This is a placeholder - should integrate with full resolver
fn extract_use_path(use_path: &crate::schema::idl::grammar::UsePath) -> String {
    use crate::schema::idl::grammar::UsePath;

    match use_path {
        UsePath::Absolute(scoped) => scoped.to_string(),
        UsePath::Relative(rel) => {
            // Convert parent::path to absolute later in resolver
            format!("{}::{}", rel.prefix.keyword(), rel.path.to_string())
        }
        UsePath::Glob(glob) => {
            format!("{}::*", glob.path.to_string())
        }
        UsePath::Multi(multi) => {
            // For now, just use the base path
            // TODO: Handle multi-imports properly
            multi.path.to_string()
        }
        UsePath::RelativeGlob(glob) => format!("{}::*", glob.prefix.keyword()),
        UsePath::RelativeMulti(multi) => multi.prefix.keyword().to_string(),
    }
}

/// Resolve a `use` declaration against the rest of the project, emitting one
/// `FrozenUnit::Import` per resolved target (multiple for a multi-import).
///
/// Only same-package targets are actually located and symbol-checked today;
/// external dependency/stdlib paths still resolve to a namespace string (via
/// `ImportResolver`) but aren't loaded/merged into this schema's context yet.
fn resolve_use_declaration(
    project_context: &ProjectContext,
    current_namespace: &[String],
    use_path: &UsePath,
    alias: Option<String>,
    span: (usize, usize),
) -> Vec<FrozenUnit> {
    let resolver = ImportResolver::new(vec![], Default::default(), None);

    let target = match resolve_use_to_schema(project_context, &resolver, current_namespace, use_path) {
        Ok(target) => target,
        Err(message) => {
            tracing::warn!("Failed to resolve use path: {}", message);
            return vec![FrozenUnit::Import(unit_items::Import { path: format!("<unresolved: {}>", message), alias, span })];
        }
    };

    let joined_namespace = target.resolved.absolute_namespace.join("::");

    // Glob import: `use ns::*;` — an alias here is meaningless.
    if target.resolved.symbols == ["*".to_string()] {
        let mut units = vec![FrozenUnit::Import(unit_items::Import { path: format!("{}::*", joined_namespace), alias: None, span })];
        if let Some(schema) = &target.schema {
            units.extend(declared_symbol_names(&schema.borrow()).into_iter().map(|name| {
                FrozenUnit::Import(unit_items::Import { path: format!("{}::{}", joined_namespace, name), alias: None, span })
            }));
        }
        return units;
    }

    // Item imports: `use ns::{A, B};` — an alias here is meaningless.
    if !target.resolved.symbols.is_empty() {
        return target
            .resolved
            .symbols
            .iter()
            .map(|item| {
                if !matches!(&target.schema, Some(schema) if importable_names(&schema.borrow()).contains(item))
                {
                    tracing::warn!("Symbol '{}' not found in schema '{}'", item, joined_namespace);
                }
                FrozenUnit::Import(unit_items::Import { path: format!("{}::{}", joined_namespace, item), alias: None, span })
            })
            .collect();
    }

    // Whole-namespace or single-symbol import (`use ns;` / `use ns::Symbol;`).
    // The alias (`use ... as X`) binds `X` to that one target.
    match &target.schema {
        Some(schema) if target.remaining.is_empty() => {
            let ns = schema.borrow().namespace_joined();
            let mut units = vec![FrozenUnit::Import(unit_items::Import { path: ns.clone(), alias, span })];
            units.extend(
                declared_symbol_names(&schema.borrow())
                    .into_iter()
                    .map(|name| FrozenUnit::Import(unit_items::Import { path: format!("{}::{}", ns, name), alias: None, span })),
            );
            units
        }
        Some(schema) => {
            let symbol = target.remaining.join("::");
            let schema_namespace = schema.borrow().namespace_joined();

            if !importable_names(&schema.borrow()).contains(&symbol) {
                tracing::warn!("Symbol '{}' not found in schema '{}'", symbol, schema_namespace);
            }

            vec![FrozenUnit::Import(unit_items::Import { path: format!("{}::{}", schema_namespace, symbol), alias, span })]
        }
        // Not part of this project (external dependency, stdlib, or genuinely
        // unresolved) - fall back to the raw resolved namespace.
        None => vec![FrozenUnit::Import(unit_items::Import { path: joined_namespace, alias, span })],
    }
}
