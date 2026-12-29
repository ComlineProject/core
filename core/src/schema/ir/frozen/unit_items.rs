// External Uses
use serde::{Serialize, Deserialize};

//
use crate::schema::ir::frozen::{
    types::{Condition, Literal, TypeRef}, unit::{FrozenArgument, FrozenUnit, Span}
};



/// Frozen as the `(path, alias, span)` tuple it was before it had field
/// names, so the IR (`comline_ir_formats::v3`) and every `ir_hash` stay as
/// they were.
#[derive(Deserialize, Serialize, Debug, Eq, PartialEq, Clone)]
#[serde(from = "(String, Option<String>, Span)", into = "(String, Option<String>, Span)")]
pub struct Import {
    /// The resolved path.
    pub path: String,
    /// The `X` in `use ns::Name as X`; `None` for a plain `use`.
    pub alias: Option<String>,
    pub span: Span
}

impl From<(String, Option<String>, Span)> for Import {
    fn from((path, alias, span): (String, Option<String>, Span)) -> Self {
        Import { path, alias, span }
    }
}

impl From<Import> for (String, Option<String>, Span) {
    fn from(Import { path, alias, span }: Import) -> Self {
        (path, alias, span)
    }
}


#[derive(Deserialize, Serialize, Debug, Eq, PartialEq, Clone)]
pub struct Constant {
    pub docstring: Option<String>,
    pub name: String,
    pub ty: TypeRef,
    
    /// `None` only for a value that isn't a literal at all (an
    /// f-string), which validation rejects.
    pub value: Option<Literal>,
    
    pub span: Span,
}


#[derive(Deserialize, Serialize, Debug, Eq, PartialEq, Clone)]
pub struct Enum {
    pub docstring: Option<String>,
    pub name: String,
    pub variants: Vec<FrozenUnit>,
    pub span: Span,
}


#[derive(Deserialize, Serialize, Debug, Eq, PartialEq, Clone)]
pub struct Assert {
    /// Canonical condition text, e.g. `value.length >= params.min_chars`.
    pub condition: String,

    /// The message template: `{path}` placeholders, `{{` / `}}` literal
    /// braces.
    pub message: String,

    /// Every `root.seg...` member path used in the condition (`value.*`,
    /// `params.*`, ...), for reference checking. Literals are not listed.
    pub references: Vec<String>,

    /// The condition as a tree, for a generator to emit the check from.
    pub expr: Condition,

    /// Where the message was written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_span: Option<Span>,

    /// Paths a plain (non-f) message wrote like placeholders, which it
    /// prints as written. Recorded for `validate` to warn about.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub uninterpolated: Vec<String>,
}


#[derive(Deserialize, Serialize, Debug, Eq, PartialEq, Clone)]
pub struct Settings {
    pub docstring: Option<String>,
    pub name: Option<String>,
    #[serde(with = "crate::wire::frozen::settings")]
    pub values: crate::settings::SettingsDict,
    #[serde(with = "crate::wire::frozen::settings_spans")]
    pub spans: crate::settings::SettingsSpans,
}


#[derive(Deserialize, Serialize, Debug, Eq, PartialEq, Clone)]
pub struct Struct {
    pub docstring: Option<String>,
    pub parameters: Vec<FrozenUnit>,
    pub name: String,
    pub fields: Vec<FrozenUnit>,
    pub span: Span,
}


#[derive(Deserialize, Serialize, Debug, Eq, PartialEq, Clone)]
pub struct Protocol {
    pub docstring: String,
    pub parameters: Vec<FrozenUnit>,
    pub name: String,
    pub functions: Vec<FrozenUnit>,
    pub span: Span,
}


#[derive(Deserialize, Serialize, Debug, Eq, PartialEq, Clone)]
pub struct Function {
    pub docstring: String,
    
    // `@key = value` function annotations (per-call settings: `@timeout_ms`,
    // `@idempotent`, ...) as `Property { name, value }`, same shape as
    // `Protocol` / `Struct` carry. A consumer acts on the keys it knows and
    // ignores the rest: a schema frozen by another core may hold others.
    pub parameters: Vec<FrozenUnit>,

    pub name: String,
    
    // direction: Box<FrozenUnit>,
    pub arguments: Vec<FrozenArgument>,
    
    pub _return: Option<TypeRef>,
    
    // The schema-global ordinal of each `error` this function can throw -
    // resolved at freeze from the `! Name` reference to the matching
    // `FrozenUnit::Error`'s `ordinal` (local or a re-exported import; see
    // `Error::ordinal`). An unresolvable name still gets a stable slot.
    pub throws: Vec<u16>,
    
    pub span: Span,
}


#[derive(Deserialize, Serialize, Debug, Eq, PartialEq, Clone)]
pub struct Error {
    pub docstring: Option<String>,
    pub parameters: Vec<FrozenUnit>,
    
    /// Schema-global error ordinal - this error's slot in the schema's
    /// error space. Locally-declared errors take `0..N` in declaration
    /// order; an imported error named by a `throws` gets the next slot as
    /// a re-export. This is the `u16` that travels in the response
    /// envelope. Append-only: an `error` is retired in place, its ordinal
    /// never reordered or reused.
    pub ordinal: u16,
    
    /// `Some(ns)` when this unit is a re-export slot for an `error`
    /// declared in another schema (`ns` = that schema's namespace, or
    /// `<unresolved: Name>` if it could not be located); `None` for a
    /// local `error` declaration.
    pub imported_from: Option<String>,
    pub name: String,
    
    /// The message template: `{path}` placeholders, `{{` / `}}` literal
    /// braces.
    pub message: String,
    pub fields: Vec<FrozenUnit>,
    
    /// Where this `error` was written, when it was written *here*.
    ///
    /// `None` for a re-export slot (`imported_from: Some(_)`): that
    /// declaration lives in another schema, so its span indexes another
    /// file's source and underlining it would highlight an arbitrary
    /// byte range of the wrong document. Also `None` for the
    /// `<unresolved: Name>` placeholder a `throws` synthesises, which
    /// was never written anywhere.
    #[serde(default)]
    pub span: Option<Span>,

    /// Where the message was written; `None` where `span` is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_span: Option<Span>,
    
    /// Paths a plain (non-f) message wrote like placeholders, which it
    /// prints as written. Recorded for `validate` to warn about.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub uninterpolated: Vec<String>,
}


#[derive(Deserialize, Serialize, Debug, Eq, PartialEq, Clone)]
pub struct Validator {
    pub docstring: Option<String>,
    pub properties: Vec<FrozenUnit>,
    pub name: String,

    /// The types after `for`. Empty only for a validator written
    /// without `for`, which validation rejects.
    pub targets: Vec<TypeRef>,
    
    pub expression_block: Box<FrozenUnit>,
    
    /// Always present - a `validator` is only ever frozen from a local
    /// declaration, never re-exported the way an `error` is.
    #[serde(default)]
    pub span: Span,
    
    /// Where its `validate { ... }` block was written, if it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validate_span: Option<Span>,
}


#[derive(Deserialize, Serialize, Debug, Eq, PartialEq, Clone)]
pub struct ValidatorRef {
    pub name: String,
    pub args: Vec<FrozenUnit>,

    /// The validator's name where it's called, for diagnostics; `(0, 0)`
    /// when unknown.
    #[serde(default)]
    pub span: Span,
    
    /// Each argument's name where it's written, by index into `args`;
    /// empty when unknown.
    #[serde(default)]
    pub arg_spans: Vec<Span>,
}


#[derive(Deserialize, Serialize, Debug, Eq, PartialEq, Clone)]
pub struct Field {
    pub docstring: Option<String>,
    pub parameters: Vec<FrozenUnit>,
    pub optional: bool,
    pub name: String,
    pub ty: TypeRef,
    
    /// `= value`, when one was written.
    pub default: Option<Literal>,
    
    pub span: Span,
}


#[derive(Deserialize, Serialize, Debug, Eq, PartialEq, Clone)]
pub struct TypeAlias {
    pub docstring: Option<String>,
        
    /// The alias's annotations (`@validators`, `@deprecated`), frozen
    /// as a field's are. Its validators are stored here once, not
    /// copied onto each use; a generator resolves them per use.
    #[serde(default)]
    pub parameters: Vec<FrozenUnit>,
    
    pub name: String,
    
    pub target: TypeRef,
    
    pub span: Span,
}
