//! A schema's identity: its frozen units without where they were written.
//!
//! Frozen units carry spans, byte ranges into the source, so a diagnostic
//! about a stored version can point at what it's about; the CAS keeps them
//! (see [`FrozenUnit::Import`]). But what a schema says doesn't depend on its
//! line endings, blank lines or comments, and two hashes stand for what it
//! says: a dependency's pin (`package::deps`) and the connection handshake's
//! `ir_hash` ([`super::schema_ir_hash`]). Both are taken over the units with
//! every span cleared, so a CRLF checkout or a reformatted schema hashes the
//! same as the original.
//!
//! The matches below name every field of every unit, with no `..`: a field
//! added to a unit doesn't compile here until it's decided whether it is a
//! span.

use super::unit::{FrozenArgument, FrozenUnit, Span};
use super::unit_items::{
    Assert, Constant, Enum, Error, Field, Function, Import, Protocol, Settings, Struct, TypeAlias,
    Validator, ValidatorRef,
};

/// What every span becomes.
pub const CLEARED: Span = (0, 0);

/// `units` with every span cleared.
pub fn without_spans(units: &[FrozenUnit]) -> Vec<FrozenUnit> {
    let mut units = units.to_vec();
    units.iter_mut().for_each(clear_spans);
    units
}

/// Clear every span in `unit` and the units under it.
pub fn clear_spans(unit: &mut FrozenUnit) {
    match unit {
        FrozenUnit::Namespace(_)
        | FrozenUnit::Name(_)
        | FrozenUnit::Property { name: _, value: _ }
        | FrozenUnit::Deprecated(_)
        | FrozenUnit::Unverified(_) => {}
        FrozenUnit::Import(Import { path: _, alias: _, span }) => *span = CLEARED,
        FrozenUnit::Constant(Constant { docstring: _, name: _, ty: _, value: _, span }) => {
            *span = CLEARED;
        }
        FrozenUnit::ExpressionBlock { asserts } => clear_all(asserts),
        FrozenUnit::Assert(Assert {
            condition: _,
            message: _,
            references: _,
            expr: _,
            message_span,
            uninterpolated: _,
        }) => clear_option(message_span),
        FrozenUnit::Enum(Enum { docstring: _, name: _, variants, span }) => {
            *span = CLEARED;
            clear_all(variants);
        }
        FrozenUnit::EnumVariant(_, span) => *span = CLEARED,
        FrozenUnit::Settings(Settings { docstring: _, name: _, values: _, spans }) => {
            spans.0.values_mut().for_each(|span| *span = CLEARED);
        }
        FrozenUnit::Struct(Struct { docstring: _, parameters, name: _, fields, span }) => {
            *span = CLEARED;
            clear_all(parameters);
            clear_all(fields);
        }
        FrozenUnit::Protocol(Protocol { docstring: _, parameters, name: _, functions, span }) => {
            *span = CLEARED;
            clear_all(parameters);
            clear_all(functions);
        }
        FrozenUnit::Function(Function {
            docstring: _,
            parameters,
            name: _,
            arguments,
            _return: _,
            throws: _,
            span,
        }) => {
            *span = CLEARED;
            clear_all(parameters);
            for FrozenArgument { name: _, ty: _, span, parameters } in arguments {
                *span = CLEARED;
                clear_all(parameters);
            }
        }
        FrozenUnit::Error(Error {
            docstring: _,
            parameters,
            ordinal: _,
            imported_from: _,
            name: _,
            message: _,
            fields,
            span,
            message_span,
            uninterpolated: _,
        }) => {
            clear_option(span);
            clear_option(message_span);
            clear_all(parameters);
            clear_all(fields);
        }
        FrozenUnit::Validator(Validator {
            docstring: _,
            properties,
            name: _,
            targets: _,
            expression_block,
            span,
            validate_span,
        }) => {
            *span = CLEARED;
            clear_option(validate_span);
            clear_all(properties);
            clear_spans(expression_block);
        }
        FrozenUnit::ValidatorRef(ValidatorRef { name: _, args, span, arg_spans }) => {
            *span = CLEARED;
            arg_spans.iter_mut().for_each(|span| *span = CLEARED);
            clear_all(args);
        }
        FrozenUnit::Field(Field {
            docstring: _,
            parameters,
            optional: _,
            name: _,
            ty: _,
            default: _,
            span,
        }) => {
            *span = CLEARED;
            clear_all(parameters);
        }
        FrozenUnit::TypeAlias(TypeAlias { docstring: _, parameters, name: _, target: _, span }) => {
            *span = CLEARED;
            clear_all(parameters);
        }
    }
}

fn clear_all(units: &mut [FrozenUnit]) {
    units.iter_mut().for_each(clear_spans);
}

/// A span that's absent stays absent: whether there is one says something
/// (an imported error has none), where it is doesn't.
fn clear_option(span: &mut Option<Span>) {
    if let Some(span) = span {
        *span = CLEARED;
    }
}
