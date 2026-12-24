// A dependency's own dependencies, brought into the consumer (core#345).
//
// Each package in the graph is one module of the consumer's, however many
// paths reach it: a direct dependency under the name the consumer declares
// it by, one reached only through others under the first name it's declared
// by. A dependency's schemas are written with its own names for the
// packages it depends on, so where the consumer's name for one differs, the
// paths naming it are renamed, the way the dependency would have written
// them with the consumer's names.

// Standard Uses
use std::collections::{BTreeMap, BTreeSet};

// Crate Uses
use crate::schema::ir::frozen::types::{Literal, TypeRef};
use crate::schema::ir::frozen::unit::{ConfigValue, FrozenUnit};

// External Uses
use eyre::{bail, Result};

/// Rename, in the units of one schema of package `package`, every path that
/// names another package by one of `renames`' keys to its value. A path is
/// the package's own when its first segment is one of `own` (the first
/// segments of the package's own namespaces), or starts at a root
/// (`package`, `self`, `parent`): those are left as written.
///
/// Refused when a new name is one of `own`: in the package, that name
/// already means a namespace of its own.
pub(super) fn rename_packages(
    units: &mut [FrozenUnit],
    package: &str,
    own: &BTreeSet<String>,
    renames: &BTreeMap<String, String>,
) -> Result<()> {
    if renames.is_empty() {
        return Ok(());
    }
    for (from, to) in renames {
        if own.contains(to) {
            bail!(
                "package `{package}` has a namespace `{to}`, which is also the name `{from}` comes in by here\n  \
                 help: in inlined generation one package is one module, named as this package declares it; \
                 declare it under the name `{package}` uses (`{from}`), or link dependencies (`dependencies = \"link\"`)"
            );
        }
    }
    let mut rename = |path: &mut String| {
        let Some((first, rest)) = path.split_once("::") else {
            return;
        };
        if own.contains(first) || matches!(first, "package" | "self" | "parent") {
            return;
        }
        if let Some(to) = renames.get(first) {
            *path = format!("{to}::{rest}");
        }
    };
    each_path(units, &mut rename);
    Ok(())
}

/// Call `f` on every path in `units` that can name a declaration of another
/// package: `use`s, types, constant references, validator references, an
/// error's `imported_from`, an assert's references. Every unit is matched
/// by name, so a new kind of unit has to say here what paths it holds.
fn each_path(units: &mut [FrozenUnit], f: &mut impl FnMut(&mut String)) {
    for unit in units {
        match unit {
            FrozenUnit::Namespace(_)
            | FrozenUnit::Name(_)
            | FrozenUnit::Property { .. }
            | FrozenUnit::EnumVariant(..)
            | FrozenUnit::Settings(_)
            | FrozenUnit::Deprecated(_)
            | FrozenUnit::Unverified(_) => {}
            FrozenUnit::Import(import) => f(&mut import.path),
            FrozenUnit::Constant(constant) => {
                each_type(&mut constant.ty, f);
                each_literal(constant.value.as_mut(), f);
            }
            FrozenUnit::ExpressionBlock { asserts } => each_path(asserts, f),
            FrozenUnit::Assert(assert) => assert.references.iter_mut().for_each(&mut *f),
            FrozenUnit::Enum(e) => each_path(&mut e.variants, f),
            FrozenUnit::Struct(s) => {
                each_path(&mut s.parameters, f);
                each_path(&mut s.fields, f);
            }
            FrozenUnit::Protocol(protocol) => {
                each_path(&mut protocol.parameters, f);
                each_path(&mut protocol.functions, f);
            }
            FrozenUnit::Function(function) => {
                each_path(&mut function.parameters, f);
                for argument in &mut function.arguments {
                    each_type(&mut argument.ty, f);
                    each_path(&mut argument.parameters, f);
                }
                if let Some(returned) = &mut function._return {
                    each_type(returned, f);
                }
            }
            FrozenUnit::Error(error) => {
                each_path(&mut error.parameters, f);
                each_path(&mut error.fields, f);
                if let Some(from) = &mut error.imported_from {
                    f(from);
                }
            }
            FrozenUnit::Validator(validator) => {
                each_path(&mut validator.properties, f);
                validator
                    .targets
                    .iter_mut()
                    .for_each(|target| each_type(target, f));
                each_path(std::slice::from_mut(&mut *validator.expression_block), f);
            }
            FrozenUnit::ValidatorRef(validator) => {
                f(&mut validator.name);
                // An argument can name a constant.
                for argument in &mut validator.args {
                    if let FrozenUnit::Property { value: ConfigValue::Path(path), .. } = argument {
                        f(path);
                    }
                }
            }
            FrozenUnit::Field(field) => {
                each_path(&mut field.parameters, f);
                each_type(&mut field.ty, f);
                each_literal(field.default.as_mut(), f);
            }
            FrozenUnit::TypeAlias(alias) => {
                each_path(&mut alias.parameters, f);
                each_type(&mut alias.target, f);
            }
        }
    }
}

fn each_type(ty: &mut TypeRef, f: &mut impl FnMut(&mut String)) {
    match ty {
        TypeRef::Named(name) => f(name),
        TypeRef::Array { element, .. } => each_type(element, f),
        TypeRef::Union(members) => members.iter_mut().for_each(|member| each_type(member, f)),
        TypeRef::Primitive(_) | TypeRef::Unit => {}
    }
}

fn each_literal(literal: Option<&mut Literal>, f: &mut impl FnMut(&mut String)) {
    if let Some(Literal::Reference(reference)) = literal {
        f(reference);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::ir::frozen::unit_items::{Field, Import, Struct, ValidatorRef};

    fn field(ty: &str) -> FrozenUnit {
        FrozenUnit::Field(Field {
            docstring: None,
            parameters: vec![],
            optional: false,
            name: "f".into(),
            ty: TypeRef::Array {
                element: Box::new(TypeRef::Named(ty.into())),
                length: None,
                max: None,
            },
            default: None,
            span: (0, 0),
        })
    }

    fn argument(value: ConfigValue) -> FrozenUnit {
        FrozenUnit::Property { name: "most".into(), value }
    }

    #[test]
    fn only_paths_naming_the_renamed_package_change() {
        let mut units = vec![
            FrozenUnit::Namespace("geo".into()),
            FrozenUnit::Import(Import {
                path: "base::units::Coord".into(),
                alias: None,
                span: (0, 0),
            }),
            FrozenUnit::Import(Import {
                path: "geo::shapes::Square".into(),
                alias: None,
                span: (0, 0),
            }),
            FrozenUnit::Struct(Struct {
                docstring: None,
                parameters: vec![],
                name: "Point".into(),
                fields: vec![
                    field("base::units::Coord"),
                    field("std::time::Instant"),
                    field("package::geo::shapes::Square"),
                ],
                span: (0, 0),
            }),
            FrozenUnit::ValidatorRef(ValidatorRef {
                name: "base::text::Short".into(),
                args: vec![
                    argument(ConfigValue::Path("base::limits::MAX".into())),
                    argument(ConfigValue::Path("u32::MAX".into())),
                    argument(ConfigValue::Name("base".into())),
                ],
                span: (0, 0),
                arg_spans: vec![],
            }),
        ];
        let own = BTreeSet::from(["geo".to_string()]);
        let renames = BTreeMap::from([("base".to_string(), "b".to_string())]);
        rename_packages(&mut units, "shared", &own, &renames).unwrap();

        let mut paths = vec![];
        each_path(&mut units, &mut |path: &mut String| {
            paths.push(path.clone())
        });
        assert_eq!(
            paths,
            [
                "b::units::Coord",
                "geo::shapes::Square",
                "b::units::Coord",
                "std::time::Instant",
                "package::geo::shapes::Square",
                "b::text::Short",
                "b::limits::MAX",
                "u32::MAX"
            ]
        );
    }

    #[test]
    fn a_new_name_the_package_uses_for_itself_is_refused() {
        let own = BTreeSet::from(["b".to_string()]);
        let renames = BTreeMap::from([("base".to_string(), "b".to_string())]);
        let error = rename_packages(&mut [], "shared", &own, &renames)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("package `shared` has a namespace `b`"),
            "{error}"
        );
    }
}
