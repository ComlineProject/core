// Comline IDL Grammar using rust-sitter

#[rust_sitter::grammar("idl")]
pub mod grammar {
    // Suppress dead code warnings for generated fields
    #![allow(dead_code)]

    // Whitespace and comment handling
    #[rust_sitter::extra]
    #[derive(Debug)]
    pub struct Whitespace(#[rust_sitter::leaf(pattern = r"\s+")] ());

    // A `//` comment, but never one starting with a third `/` - `///`
    // lines are docstrings (see `Docstring` below), a real grammar rule
    // rather than a discarded `extra`, and need to win the lexer's
    // longest-match comparison against this rule wherever both could
    // apply. Restricting this pattern to at most 2 characters on `///`
    // input (instead of tying with Docstring's full-line match) resolves
    // that unambiguously, rather than relying on an unspecified tie-break.
    #[rust_sitter::extra]
    #[derive(Debug)]
    pub struct Comment(
        #[rust_sitter::leaf(pattern = r"//[^/\n][^\n]*|//")]
        (),
    );

    // A `/* ... */` block comment, possibly spanning multiple lines. Not
    // nestable (same as C, Java, Rust's non-doc block comments) - the first
    // `*/` closes it, full stop. The pattern is built from character
    // classes rather than `.`, so it needs no dot-matches-newline flag to
    // cross line boundaries, same trick `\s+` above already relies on.
    #[rust_sitter::extra]
    #[derive(Debug)]
    pub struct BlockComment(
        #[rust_sitter::leaf(pattern = r"/\*([^*]|\*+[^*/])*\*+/")]
        (),
    );

    /// Document root - supports multiple declarations
    #[derive(Debug)]
    #[rust_sitter::language]
    pub struct Document(#[rust_sitter::repeat(non_empty = false)] pub Vec<rust_sitter::Spanned<Declaration>>);

    /// Language declarations - different statement types  
    #[derive(Debug, Clone)]
    pub enum Declaration {
        Use(Use),
        Const(Const),
        Struct(Struct),
        Enum(Enum),
        Protocol(Protocol),
        Error(Error),
        Settings(Settings),
        Validator(Validator),
        TypeAlias(TypeAlias),
    }

    // ===== Use Statements =====

    /// Use: use path [as alias]
    #[derive(Debug, Clone)]
    pub struct Use {
        #[rust_sitter::leaf(text = "use")]
        _use: (),
        pub path: UsePath,
        pub alias: Option<UseAlias>,
    }

    /// Use path - can be absolute, relative, glob, or multi-import
    #[derive(Debug, Clone)]
    pub enum UsePath {
        Absolute(ScopedIdentifier),
        Relative(RelativePath),
        Glob(GlobPath),
        Multi(MultiPath),
        RelativeGlob(RelativeGlobPath),
        RelativeMulti(RelativeMultiPath),
    }

    impl UsePath {
        /// The segments of its path, as they are written, and the names it
        /// lists after them: `*` for a glob, `None` for a path on its own.
        pub fn split(&self) -> (Vec<&str>, Option<Vec<&str>>) {
            fn listed(items: &[Identifier]) -> Option<Vec<&str>> {
                Some(items.iter().map(|item| item.text.as_str()).collect())
            }
            let (prefix, path, names) = match self {
                UsePath::Absolute(path) => (None, Some(path), None),
                UsePath::Relative(rel) => (Some(&rel.prefix), Some(&rel.path), None),
                UsePath::Glob(glob) => (None, Some(&glob.path), Some(vec!["*"])),
                UsePath::Multi(multi) => (None, Some(&multi.path), listed(&multi.items)),
                UsePath::RelativeGlob(glob) => (Some(&glob.prefix), None, Some(vec!["*"])),
                UsePath::RelativeMulti(multi) => (Some(&multi.prefix), None, listed(&multi.items)),
            };
            let path = path.into_iter().flat_map(|path| path.text.split("::"));
            (prefix.map(RelativePrefix::keyword).into_iter().chain(path).collect(), names)
        }
    }

    /// Relative path: self::path or parent::path or package::path.
    ///
    /// Currently unreachable through real parsing: `self`/`parent`/
    /// `package` text always lexes as part of `UsePath::Absolute`'s
    /// `ScopedIdentifier` instead (that leaf's regex greedily matches the
    /// whole `self::Profile`, always winning the lexer's longest-match
    /// tie-break over `RelativePrefix`'s short keyword leaves). Fixing that
    /// here needs another shape of `ScopedIdentifier`, which was tried, and
    /// breaks `GlobPath`'s trailing `::*` and `MultiPath`'s trailing `::{...}`.
    /// So the three words are read where a path is resolved
    /// (`import_resolver::resolve_path`), however it parsed. The one place the
    /// keyword does win is a prefix with nothing but `::*` or `::{...}` after
    /// it, which has its own productions: [`RelativeGlobPath`] and
    /// [`RelativeMultiPath`].
    #[derive(Debug, Clone)]
    pub struct RelativePath {
        pub prefix: RelativePrefix,
        #[rust_sitter::leaf(text = "::")]
        _sep: (),
        pub path: ScopedIdentifier,
    }

    /// Relative glob: `self::*`, `parent::*` or `package::*`.
    ///
    /// Unlike [`RelativePath`] this one *is* reached by real parsing. The
    /// lexer's tie-break only favors `ScopedIdentifier` when its regex
    /// matches more than the keyword (`parent::common`); with nothing after
    /// the prefix but `::*` the regex matches just `parent`, the same length
    /// as the keyword, and the keyword leaf wins. A prefix followed by a
    /// further segment still parses as `Absolute`/`Glob`/`Multi`.
    #[derive(Debug, Clone)]
    pub struct RelativeGlobPath {
        pub prefix: RelativePrefix,
        #[rust_sitter::leaf(text = "::")]
        _sep: (),
        #[rust_sitter::leaf(text = "*")]
        _star: (),
    }

    /// Relative multi-import: `parent::{Error, Page}`. Reached by real
    /// parsing for the same reason as [`RelativeGlobPath`].
    #[derive(Debug, Clone)]
    pub struct RelativeMultiPath {
        pub prefix: RelativePrefix,
        #[rust_sitter::leaf(text = "::")]
        _sep: (),
        #[rust_sitter::leaf(text = "{")]
        _open: (),
        #[rust_sitter::delimited(
            #[rust_sitter::leaf(text = ",")]
            ()
        )]
        pub items: Vec<Identifier>,
        #[rust_sitter::leaf(text = "}")]
        _close: (),
    }

    /// Relative prefix: self, parent, package
    #[derive(Debug, Clone)]
    pub enum RelativePrefix {
        #[rust_sitter::leaf(text = "self")]
        Self_,
        #[rust_sitter::leaf(text = "parent")]
        Parent,
        #[rust_sitter::leaf(text = "package")]
        Package,
    }

    impl RelativePrefix {
        /// The keyword as written in a `use` path.
        pub fn keyword(&self) -> &'static str {
            match self {
                RelativePrefix::Self_ => "self",
                RelativePrefix::Parent => "parent",
                RelativePrefix::Package => "package",
            }
        }
    }

    /// Glob path: mypackage::types::*
    #[derive(Debug, Clone)]
    pub struct GlobPath {
        pub path: ScopedIdentifier,
        #[rust_sitter::leaf(text = "::")]
        _sep: (),
        #[rust_sitter::leaf(text = "*")]
        _star: (),
    }

    /// Multi-import: mypackage::{User, Post, Comment}
    #[derive(Debug, Clone)]
    pub struct MultiPath {
        pub path: ScopedIdentifier,
        #[rust_sitter::leaf(text = "::")]
        _sep: (),
        #[rust_sitter::leaf(text = "{")]
        _open: (),
        #[rust_sitter::delimited(
            #[rust_sitter::leaf(text = ",")]
            ()
        )]
        pub items: Vec<Identifier>,
        #[rust_sitter::leaf(text = "}")]
        _close: (),
    }

    /// Use alias: as NewName
    #[derive(Debug, Clone)]
    pub struct UseAlias {
        #[rust_sitter::leaf(text = "as")]
        _as: (),
        pub name: Identifier,
    }

    /// Constant: const NAME: TYPE = VALUE
    #[derive(Debug, Clone)]
    pub struct Const {
        #[rust_sitter::repeat(non_empty = false)]
        pub docstring: Option<Docstring>,
        #[rust_sitter::leaf(text = "const")]
        _const: (),
        pub name: Identifier,
        #[rust_sitter::leaf(text = ":")]
        _colon: (),
        pub type_def: rust_sitter::Spanned<Type>,
        #[rust_sitter::leaf(text = "=")]
        _eq: (),
        pub value: ConstValue,
    }

    /// A constant's value: a literal, or the keys of an item `config.idp` can
    /// name (`const MAINSTREAM_REGISTRY: Registry = { uri = "https://..." }`).
    #[derive(Debug, Clone)]
    pub enum ConstValue {
        Literal(Expression),
        Item(AnnotationDict),
    }

    /// Type alias: type NAME = TYPE — fully transparent (Rust's `type`, not
    /// a newtype wrapper). Freezes to its own `FrozenUnit::TypeAlias`, and a
    /// use of it freezes to `TypeRef::Named(NAME)`, so the alias's name
    /// reaches the generators. `@validators` on an alias apply wherever it
    /// is used, as part of the containing value's checks.
    #[derive(Debug, Clone)]
    pub struct TypeAlias {
        #[rust_sitter::repeat(non_empty = false)]
        pub docstring: Option<Docstring>,
        #[rust_sitter::repeat(non_empty = false)]
        pub annotations: Option<Annotations>,
        #[rust_sitter::leaf(text = "type")]
        _type: (),
        pub name: Identifier,
        #[rust_sitter::leaf(text = "=")]
        _eq: (),
        pub target_type: rust_sitter::Spanned<Type>,
    }

    // ===== Struct Definition =====

    /// Struct: struct NAME { fields }
    #[derive(Debug, Clone)]
    pub struct Struct {
        #[rust_sitter::repeat(non_empty = false)]
        pub docstring: Option<Docstring>,
        #[rust_sitter::repeat(non_empty = false)]
        pub annotations: Option<Annotations>,
        #[rust_sitter::leaf(text = "struct")]
        _struct: (),
        pub name: Identifier,
        #[rust_sitter::leaf(text = "{")]
        _open: (),
        #[rust_sitter::repeat(non_empty = false)]
        pub fields: Vec<rust_sitter::Spanned<Field>>,
        #[rust_sitter::leaf(text = "}")]
        _close: (),
    }

    /// Field: name: Type [= default]
    #[derive(Debug, Clone)]
    pub struct Field {
        #[rust_sitter::repeat(non_empty = false)]
        pub docstring: Option<Docstring>,
        #[rust_sitter::repeat(non_empty = false)]
        pub annotations: Option<Annotations>,
        #[rust_sitter::leaf(text = "optional")]
        pub optional: Option<()>,
        pub name: Identifier,
        #[rust_sitter::leaf(text = ":")]
        _colon: (),
        pub field_type: rust_sitter::Spanned<Type>,
        #[rust_sitter::repeat(non_empty = false)]
        pub default: Option<FieldDefault>,
    }

    /// Default value for a struct field: = VALUE
    #[derive(Debug, Clone)]
    pub struct FieldDefault {
        #[rust_sitter::leaf(text = "=")]
        _eq: (),
        pub value: Expression,
    }

    // ===== Error Definition =====

    /// Error: error NAME { message = "..." <fields> }
    #[derive(Debug, Clone)]
    pub struct Error {
        #[rust_sitter::repeat(non_empty = false)]
        pub docstring: Option<Docstring>,
        #[rust_sitter::repeat(non_empty = false)]
        pub annotations: Option<Annotations>,
        #[rust_sitter::leaf(text = "error")]
        _error: (),
        pub name: Identifier,
        #[rust_sitter::leaf(text = "{")]
        _open: (),
        pub message: ErrorMessage,
        #[rust_sitter::repeat(non_empty = false)]
        pub fields: Vec<rust_sitter::Spanned<Field>>,
        #[rust_sitter::leaf(text = "}")]
        _close: (),
    }

    /// message = "..." or f"...{placeholder}..." - always required, every
    /// real example has one.
    #[derive(Debug, Clone)]
    pub struct ErrorMessage {
        #[rust_sitter::leaf(text = "message")]
        _message: (),
        #[rust_sitter::leaf(text = "=")]
        _eq: (),
        pub value: rust_sitter::Spanned<MessageText>,
    }

    /// The text of an `error`'s `message` or an `assert`'s message. Only an
    /// f-string interpolates, as everywhere in the language: `f"{value.name}
    /// is empty"` substitutes the path, `"{value.name} is empty"` prints it
    /// as written.
    #[derive(Debug, Clone)]
    pub enum MessageText {
        Interpolated(FString),
        Plain(StringLiteral),
    }

    #[derive(Debug, Clone)]
    pub enum InterpolatedPart {
        Text(InterpolatedText),
        Placeholder(InterpolatedPlaceholder),
        EscapedOpenBrace(EscapedOpenBrace),
        EscapedCloseBrace(EscapedCloseBrace),
    }

    /// A run of plain characters between braces/quotes - braces are
    /// excluded here so `{`/`}`/`{{`/`}}` are always handled by the other
    /// `InterpolatedPart` alternatives instead of being silently absorbed
    /// as ordinary text.
    #[derive(Debug, Clone)]
    pub struct InterpolatedText {
        #[rust_sitter::leaf(pattern = r#"[^"{}]+"#, transform = |s| s.to_string())]
        pub text: String,
    }

    #[derive(Debug, Clone)]
    pub struct InterpolatedPlaceholder {
        #[rust_sitter::leaf(text = "{")]
        _open: (),
        pub path: DottedPath,
        #[rust_sitter::leaf(text = "}")]
        _close: (),
    }

    /// `{{` -> a single literal `{`. A 2-character leaf always wins
    /// tree-sitter's longest-match comparison against `InterpolatedPlaceholder`'s
    /// 1-character opening `{` at the same position, so there's no
    /// ambiguity between "start of an escape" and "start of a
    /// placeholder" - and even without that preference, treating the
    /// second `{` as the start of a `DottedPath` would fail immediately
    /// (`{` isn't a valid identifier start), so GLR would prune that
    /// reading anyway.
    #[derive(Debug, Clone)]
    pub struct EscapedOpenBrace(#[rust_sitter::leaf(text = "{{")] ());

    /// `}}` -> a single literal `}` - same reasoning as `EscapedOpenBrace`.
    #[derive(Debug, Clone)]
    pub struct EscapedCloseBrace(#[rust_sitter::leaf(text = "}}")] ());

    /// A dotted path like `self.recipient`, used only inside interpolated
    /// -string placeholders - not a general-purpose expression, and not
    /// reused for throws-argument-binding (out of scope for now).
    #[derive(Debug, Clone)]
    pub struct DottedPath {
        pub first: Identifier,
        #[rust_sitter::repeat(non_empty = false)]
        pub rest: Vec<DottedPathSegment>,
    }

    #[derive(Debug, Clone)]
    pub struct DottedPathSegment {
        #[rust_sitter::leaf(text = ".")]
        _dot: (),
        pub segment: Identifier,
    }

    /// `! ErrorName`, or `! A, B` for a function that can raise more than
    /// one, each a name in scope or a path (`! common::Failed`) - references
    /// only, no argument-binding into the error's fields (out of scope for
    /// now).
    ///
    /// `first` + `rest` rather than a `delimited` `Vec`, so a bare `!` with
    /// no name after it is a parse error - same shape as `ArgumentList` and
    /// `DottedPath`.
    #[derive(Debug, Clone)]
    pub struct Throws {
        #[rust_sitter::leaf(text = "!")]
        _bang: (),
        /// Spanned so a diagnostic about the error can point at its name.
        pub first: rust_sitter::Spanned<ScopedIdentifier>,
        #[rust_sitter::repeat(non_empty = false)]
        pub rest: Vec<CommaErrorName>,
    }

    /// Comma followed by another thrown error name.
    #[derive(Debug, Clone)]
    pub struct CommaErrorName {
        #[rust_sitter::leaf(text = ",")]
        _comma: (),
        pub error_name: rust_sitter::Spanned<ScopedIdentifier>,
    }

    // ===== Enum Definition =====

    /// Enum: enum NAME { variants }
    #[derive(Debug, Clone)]
    pub struct Enum {
        #[rust_sitter::repeat(non_empty = false)]
        pub docstring: Option<Docstring>,
        #[rust_sitter::leaf(text = "enum")]
        _enum: (),
        pub name: Identifier,
        #[rust_sitter::leaf(text = "{")]
        _open: (),
        #[rust_sitter::repeat(non_empty = true)]
        pub variants: Vec<rust_sitter::Spanned<EnumVariant>>,
        #[rust_sitter::leaf(text = "}")]
        _close: (),
    }

    /// Enum variant: IDENTIFIER
    #[derive(Debug, Clone)]
    pub struct EnumVariant {
        pub name: Identifier,
    }

    // ===== Settings Definition =====

    /// Settings: settings [NAME] { key = value ... }
    ///
    /// Schema-wide switches. Each value is a boolean, integer, string or bare
    /// keyword (only `mode = replace` uses the last one today) - there is no
    /// expression language here. Parsed and frozen today; not yet enforced.
    ///
    /// A block with no `NAME` applies implicitly to the whole schema file; a
    /// named block is a reusable preset, opted into per-declaration via
    /// `@settings = NAME`.
    #[derive(Debug, Clone)]
    pub struct Settings {
        #[rust_sitter::repeat(non_empty = false)]
        pub docstring: Option<Docstring>,
        #[rust_sitter::leaf(text = "settings")]
        _settings: (),
        pub name: Option<Identifier>,
        #[rust_sitter::leaf(text = "{")]
        _open: (),
        #[rust_sitter::repeat(non_empty = false)]
        pub entries: Vec<rust_sitter::Spanned<Setting>>,
        #[rust_sitter::leaf(text = "}")]
        _close: (),
    }

    /// One `key = value` line inside a `settings` block. `key` is a dotted
    /// path (`struct.field.validators.allowed`) - sugar for a nested
    /// dictionary, desugared at freeze time (`crate::settings::desugar`).
    #[derive(Debug, Clone)]
    pub struct Setting {
        pub key: SettingsKey,
        #[rust_sitter::leaf(text = "=")]
        _eq: (),
        pub value: SettingValue,
    }

    /// A settings dotted key - almost always bare identifier segments
    /// (`validators.allowed`), but a diagnostic code id
    /// (`validation::deprecated-type-usage`) needs `::`/`-` inside one
    /// segment, which no bare identifier allows. Quoting a segment is this
    /// type's own escape hatch (`diagnostics."validation::deprecated-type-
    /// usage".level`) - deliberately a separate type from `DottedPath`,
    /// which is reused by f-string interpolation placeholders and a
    /// validator `Operand`'s comparison path and must stay identifier-only
    /// there (quoting `{"self".recipient}` would be nonsense in those
    /// contexts).
    #[derive(Debug, Clone)]
    pub struct SettingsKey {
        pub first: SettingsKeySegment,
        #[rust_sitter::repeat(non_empty = false)]
        pub rest: Vec<SettingsKeyPathSegment>,
    }

    #[derive(Debug, Clone)]
    pub struct SettingsKeyPathSegment {
        #[rust_sitter::leaf(text = ".")]
        _dot: (),
        pub segment: SettingsKeySegment,
    }

    #[derive(Debug, Clone)]
    pub enum SettingsKeySegment {
        Identifier(Identifier),
        Quoted(StringLiteral),
    }

    /// A `settings` value. `BoolLiteral` is a pair of literal-text leaves
    /// (not a combined regex), which is what lets it coexist unambiguously
    /// with `Identifier` here - tree-sitter's keyword-extraction prefers an
    /// exact literal match over a same-shaped identifier regex at the same
    /// position, so `true`/`false` always parse as `Bool`, never as
    /// `Identifier`. `Identifier` itself is only for a handful of reserved
    /// bare keywords (e.g. `mode`'s `replace`), checked at freeze time, not
    /// a general value kind. [`Expression::Bool`] reuses this exact same
    /// `BoolLiteral` type and the same literal-leaf shape, so a boolean is
    /// spelled and lexed identically everywhere in `.ids` source.
    #[derive(Debug, Clone)]
    pub enum SettingValue {
        Bool(BoolLiteral),
        Integer(IntegerLiteral),
        Str(StringLiteral),
        Identifier(Identifier),
    }

    #[derive(Debug, Clone)]
    pub enum BoolLiteral {
        #[rust_sitter::leaf(text = "true")]
        True,
        #[rust_sitter::leaf(text = "false")]
        False,
    }

    impl BoolLiteral {
        /// The single canonical textual spelling - every consumer that
        /// renders a boolean back to source text goes through this, so
        /// there is exactly one place that could ever disagree with the
        /// grammar's own leaf text.
        pub fn as_text(&self) -> &'static str {
            match self {
                BoolLiteral::True => "true",
                BoolLiteral::False => "false",
            }
        }
    }

    // ===== Validator Definition =====

    /// Validator: validator NAME for TYPE[, TYPE]* { property* validate? }
    ///
    /// A named, parameterised field check, and the type(s) it applies to.
    /// `for` is required, but optional here: a validator written without
    /// one parses, so validation can say what's missing instead of the
    /// parser's generic "unrecognized syntax".
    #[derive(Debug, Clone)]
    pub struct Validator {
        #[rust_sitter::repeat(non_empty = false)]
        pub docstring: Option<Docstring>,
        #[rust_sitter::leaf(text = "validator")]
        _validator: (),
        pub name: Identifier,
        #[rust_sitter::repeat(non_empty = false)]
        pub targets: Option<ValidatorTargets>,
        #[rust_sitter::leaf(text = "{")]
        _open: (),
        #[rust_sitter::repeat(non_empty = false)]
        pub properties: Vec<rust_sitter::Spanned<ValidatorProperty>>,
        #[rust_sitter::repeat(non_empty = false)]
        pub validate: Option<rust_sitter::Spanned<ValidateBlock>>,
        #[rust_sitter::leaf(text = "}")]
        _close: (),
    }

    /// `for string` / `for u8, u16, u32` - the types a validator applies to.
    #[derive(Debug, Clone)]
    pub struct ValidatorTargets {
        #[rust_sitter::leaf(text = "for")]
        _for: (),
        pub first: rust_sitter::Spanned<Type>,
        #[rust_sitter::repeat(non_empty = false)]
        pub rest: Vec<CommaValidatorTarget>,
    }

    /// Comma followed by another validator target type.
    #[derive(Debug, Clone)]
    pub struct CommaValidatorTarget {
        #[rust_sitter::leaf(text = ",")]
        _comma: (),
        pub target: rust_sitter::Spanned<Type>,
    }

    /// `name: Type [= default]` - a validator's configuration parameter. Same
    /// shape as a struct field, minus `optional` and annotations.
    #[derive(Debug, Clone)]
    pub struct ValidatorProperty {
        #[rust_sitter::repeat(non_empty = false)]
        pub docstring: Option<Docstring>,
        pub name: Identifier,
        #[rust_sitter::leaf(text = ":")]
        _colon: (),
        pub property_type: rust_sitter::Spanned<Type>,
        #[rust_sitter::repeat(non_empty = false)]
        pub default: Option<FieldDefault>,
    }

    /// `validate { assert(...) ... }`. The assert conditions use a deliberately
    /// small expression language - member access, comparisons, `and` / `or` -
    /// captured as text, not evaluated (see the validators design note).
    #[derive(Debug, Clone)]
    pub struct ValidateBlock {
        #[rust_sitter::leaf(text = "validate")]
        _validate: (),
        #[rust_sitter::leaf(text = "{")]
        _open: (),
        #[rust_sitter::repeat(non_empty = false)]
        pub asserts: Vec<rust_sitter::Spanned<AssertCall>>,
        #[rust_sitter::leaf(text = "}")]
        _close: (),
    }

    /// `assert(<condition>, <message>)`
    #[derive(Debug, Clone)]
    pub struct AssertCall {
        #[rust_sitter::leaf(text = "assert")]
        _assert: (),
        #[rust_sitter::leaf(text = "(")]
        _open: (),
        pub condition: Condition,
        #[rust_sitter::leaf(text = ",")]
        _comma: (),
        pub message: rust_sitter::Spanned<MessageText>,
        #[rust_sitter::leaf(text = ")")]
        _close: (),
    }

    /// One or more comparisons joined by `and` / `or`. Precedence is not
    /// modelled - the block is text, not an evaluated AST.
    #[derive(Debug, Clone)]
    pub struct Condition {
        pub first: Comparison,
        #[rust_sitter::repeat(non_empty = false)]
        pub rest: Vec<ConditionTail>,
    }

    #[derive(Debug, Clone)]
    pub struct ConditionTail {
        pub op: LogicalOp,
        pub comparison: Comparison,
    }

    #[derive(Debug, Clone)]
    pub enum LogicalOp {
        #[rust_sitter::leaf(text = "and")]
        And,
        #[rust_sitter::leaf(text = "or")]
        Or,
    }

    #[derive(Debug, Clone)]
    pub struct Comparison {
        pub left: Operand,
        pub op: CompareOp,
        pub right: Operand,
    }

    #[derive(Debug, Clone)]
    pub enum CompareOp {
        #[rust_sitter::leaf(text = "==")]
        Eq,
        #[rust_sitter::leaf(text = "!=")]
        Ne,
        #[rust_sitter::leaf(text = ">=")]
        Ge,
        #[rust_sitter::leaf(text = "<=")]
        Le,
        #[rust_sitter::leaf(text = ">")]
        Gt,
        #[rust_sitter::leaf(text = "<")]
        Lt,
    }

    /// A value in a comparison: a member path (`value.length`,
    /// `params.min_chars`, or a bare name), an integer, or a plain string.
    #[derive(Debug, Clone)]
    pub enum Operand {
        Path(DottedPath),
        Integer(IntegerLiteral),
        Str(StringLiteral),
    }

    // ===== Protocol Definition =====

    // ===== Annotation Definition =====
    /// `@key = value`, or a bare `@key` marker with no value at all (e.g.
    /// `@idempotent`) — [`assignment`](Annotation::value) is `None` for
    /// the latter. `@key(name = value, ...)` is the keyed form, the same as
    /// `@key = { name = value, ... }` ([`Annotation::keyed`]); writing both
    /// is an error, found by [`Annotation::both_forms`].
    ///
    /// `prec_right`: after a function's `(`, `@key (` could be the keyed form
    /// or a bare marker on an argument of unit type `()`; the keyed form wins.
    #[derive(Debug, Clone)]
    #[rust_sitter::prec_right(1)]
    pub struct Annotation {
        #[rust_sitter::leaf(text = "@")]
        _at: (),
        pub key: Identifier,
        #[rust_sitter::repeat(non_empty = false)]
        pub assignment: Option<AnnotationAssignment>,
        #[rust_sitter::repeat(non_empty = false)]
        pub call: Option<AnnotationCallArgs>,
    }

    /// The `= value` half of an annotation, factored out so `Annotation`
    /// can make the whole thing optional (same shape as `FieldDefault` for
    /// a struct field's `= value`).
    #[derive(Debug, Clone)]
    pub struct AnnotationAssignment {
        #[rust_sitter::leaf(text = "=")]
        _eq: (),
        pub value: AnnotationValue,
    }

    /// An annotation's value: a scalar (`@timeout_ms = 1000`), a list of
    /// calls (`@validators = [StringBounds(min_chars = 3, max_chars = 12)]`),
    /// or a dictionary (`@envelope = { name = "jsonrpc", method_names = qualified }`).
    #[derive(Debug, Clone)]
    pub enum AnnotationValue {
        Scalar(Expression),
        List(AnnotationList),
        Dict(AnnotationDict),
    }

    /// `{ key = value, key = value }` - the same `key = value` entries a
    /// call's arguments are.
    #[derive(Debug, Clone)]
    pub struct AnnotationDict {
        #[rust_sitter::leaf(text = "{")]
        _open: (),
        #[rust_sitter::delimited(
            #[rust_sitter::leaf(text = ",")]
            ()
        )]
        pub entries: Vec<AnnotationArg>,
        #[rust_sitter::leaf(text = "}")]
        _close: (),
    }

    /// `[Call(args), Call(args), ...]`
    #[derive(Debug, Clone)]
    pub struct AnnotationList {
        #[rust_sitter::leaf(text = "[")]
        _open: (),
        #[rust_sitter::delimited(
            #[rust_sitter::leaf(text = ",")]
            ()
        )]
        pub items: Vec<AnnotationCall>,
        #[rust_sitter::leaf(text = "]")]
        _close: (),
    }

    /// `Name(key = value, key = value)` - a named call with keyword
    /// arguments - or a bare `Name`, the same as `Name()`. The name may be a
    /// path: `common::Name()`.
    #[derive(Debug, Clone)]
    pub struct AnnotationCall {
        /// Spanned so a diagnostic about the call can point at its name.
        pub name: rust_sitter::Spanned<ScopedIdentifier>,
        #[rust_sitter::repeat(non_empty = false)]
        pub call: Option<AnnotationCallArgs>,
    }

    /// The `(key = value, ...)` half of an [`AnnotationCall`], factored out
    /// so the call can leave it off (same shape as `AnnotationAssignment`).
    #[derive(Debug, Clone)]
    pub struct AnnotationCallArgs {
        #[rust_sitter::leaf(text = "(")]
        _open: (),
        #[rust_sitter::delimited(
            #[rust_sitter::leaf(text = ",")]
            ()
        )]
        pub args: Vec<AnnotationArg>,
        #[rust_sitter::leaf(text = ")")]
        _close: (),
    }

    #[derive(Debug, Clone)]
    pub struct AnnotationArg {
        /// Spanned so a diagnostic about the argument can point at its name.
        pub name: rust_sitter::Spanned<Identifier>,
        #[rust_sitter::leaf(text = "=")]
        _eq: (),
        pub value: Expression,
    }

    /// A non-empty list of `@key=value` annotations, as a single named
    /// grammar rule shared by every declaration kind that can carry them
    /// (`Struct`, `Field`, `Protocol`, `Function`), always used behind
    /// `Option<Annotations>` (`None` = zero annotations) rather than
    /// letting this rule itself expand to nothing. Each of those used to
    /// declare its own independent, inline `Vec<Annotation>` repeat, which
    /// tree-sitter's grammar generator couldn't disambiguate between at
    /// parse time (it can't tell, from an `Annotation` alone, which
    /// parent's list it belongs to when several appear back to back before
    /// the next declaration) - one shared rule referenced by all four
    /// avoids the ambiguity entirely instead of resolving it.
    #[derive(Debug, Clone)]
    pub struct Annotations {
        pub first: Annotation,
        #[rust_sitter::repeat(non_empty = false)]
        pub rest: Vec<Annotation>,
    }

    // ===== Docstring Definition =====

    /// One `///` line of documentation - either a plain description line
    /// or an `/// @name: description` line documenting one field/argument.
    /// Both forms are captured as raw text (the `///` marker and one
    /// following space stripped); the `@name:` form isn't parsed out into
    /// structured data - see `Docstring` below for why.
    ///
    /// The pattern runs to the end of the line, so on a CRLF file it takes
    /// the `\r` too; the transform drops it. A docstring is frozen into the
    /// schema and hashed into a dependency's pin, so a checkout with CRLF
    /// line endings has to read the same as one with LF. Only the `\r` goes:
    /// other trailing whitespace stays, so no LF schema freezes differently.
    #[derive(Debug, Clone)]
    pub struct DocLine {
        #[rust_sitter::leaf(
            pattern = r"///[^\n]*",
            transform = |s| s.trim_start_matches('/').trim_start().trim_end_matches('\r').to_string()
        )]
        pub text: String,
    }

    /// A non-empty block of consecutive `///` lines, as a single named
    /// grammar rule shared by every declaration kind that can carry one
    /// (`Const`, `Struct`, `Field`, `Enum`, `Protocol`, `Function`), always
    /// used behind `Option<Docstring>` (`None` = no docstring) - same
    /// reasoning as `Annotations` above: one shared rule referenced by six
    /// parents avoids a tree-sitter parse-table conflict that six
    /// independently-declared identical-shaped repeats would very likely
    /// hit.
    #[derive(Debug, Clone)]
    pub struct Docstring {
        pub first: DocLine,
        #[rust_sitter::repeat(non_empty = false)]
        pub rest: Vec<DocLine>,
    }

    /// Protocol: protocol NAME { functions }
    #[derive(Debug, Clone)]
    pub struct Protocol {
        #[rust_sitter::repeat(non_empty = false)]
        pub docstring: Option<Docstring>,
        #[rust_sitter::repeat(non_empty = false)]
        pub annotations: Option<Annotations>,
        #[rust_sitter::leaf(text = "protocol")]
        _protocol: (),
        pub name: Identifier,
        #[rust_sitter::leaf(text = "{")]
        _open: (),
        #[rust_sitter::repeat(non_empty = false)]
        pub functions: Vec<rust_sitter::Spanned<Function>>,
        #[rust_sitter::leaf(text = "}")]
        _close: (),
    }

    /// Function: function NAME(args) returns Type
    #[derive(Debug, Clone)]
    pub struct Function {
        #[rust_sitter::repeat(non_empty = false)]
        pub docstring: Option<Docstring>,
        #[rust_sitter::repeat(non_empty = false)]
        pub annotations: Option<Annotations>,
        #[rust_sitter::leaf(text = "function")]
        _fn: (),
        pub name: Identifier,
        #[rust_sitter::leaf(text = "(")]
        _open: (),
        #[rust_sitter::repeat(non_empty = false)]
        pub args: Option<ArgumentList>,
        #[rust_sitter::leaf(text = ")")]
        _close: (),
        #[rust_sitter::repeat(non_empty = false)]
        pub return_type: Option<ReturnType>,
        #[rust_sitter::repeat(non_empty = false)]
        pub throws: Option<Throws>,
        #[rust_sitter::leaf(text = ";")]
        _semi: (),
    }

    /// Argument list: first arg, then (comma + arg)*
    #[derive(Debug, Clone)]
    pub struct ArgumentList {
        pub first: Argument,
        #[rust_sitter::repeat(non_empty = false)]
        pub rest: Vec<CommaArgument>,
    }

    /// Comma followed by an argument
    #[derive(Debug, Clone)]
    pub struct CommaArgument {
        #[rust_sitter::leaf(text = ",")]
        _comma: (),
        pub arg: Argument,
    }

    /// Optional `name:` prefix on a function argument.
    #[derive(Debug, Clone)]
    pub struct ArgumentName {
        pub name: ScopedIdentifier,
        #[rust_sitter::leaf(text = ":")]
        _colon: (),
    }

    /// Function argument: optional annotations, an optional `name:` prefix,
    /// then the type - e.g. `string` (bare), `value: string` (named) or
    /// `@unverified(bounded_size = "legacy blob") data: u8[]` (annotated).
    #[derive(Debug, Clone)]
    pub struct Argument {
        #[rust_sitter::repeat(non_empty = false)]
        pub annotations: Option<Annotations>,
        #[rust_sitter::repeat(non_empty = false)]
        pub name: Option<ArgumentName>,
        pub arg_type: rust_sitter::Spanned<Type>,
    }

    /// Return type: returns Type
    #[derive(Debug, Clone)]
    pub struct ReturnType {
        #[rust_sitter::leaf(text = "->")]
        _arrow: (),
        pub return_type: rust_sitter::Spanned<Type>,
    }

    // ===== Types =====

    /// Type
    #[derive(Debug, Clone)]
    pub enum Type {
        S8(S8Type),
        S16(S16Type),
        S32(S32Type),
        S64(S64Type),
        U8(U8Type),
        U16(U16Type),
        U32(U32Type),
        U64(U64Type),
        F32(F32Type),
        F64(F64Type),
        Bool(BoolType),
        String(StringType),
        /// One Unicode scalar value. `char[…]` is a string (bounds on types,
        /// core#98).
        Char(CharType),
        Named(ScopedIdentifier),
        Array(Box<ArrayType>),
        Union(UnionType),
        Unit(UnitType),
    }

    /// The unit type `()` - an explicit "reply, but no value" (an empty ack),
    /// distinct from omitting `->` entirely, which means "no reply at all".
    #[derive(Debug, Clone)]
    pub struct UnitType {
        #[rust_sitter::leaf(text = "(")]
        _open: (),
        #[rust_sitter::leaf(text = ")")]
        _close: (),
    }

    /// Array type: `T[]`, `T[N]` (exactly N) or `T[max N]` (at most N).
    #[derive(Debug, Clone)]
    pub struct ArrayType {
        pub key: Type,
        #[rust_sitter::leaf(text = "[")]
        _open: (),
        #[rust_sitter::repeat(non_empty = false)]
        pub size: Option<ArraySize>,
        #[rust_sitter::leaf(text = "]")]
        _close: (),
    }

    /// What's between an array's brackets: a maximum, or an exact length.
    /// `max` is a keyword only here, right after `[`; anywhere else it's a
    /// name like any other.
    #[derive(Debug, Clone)]
    pub enum ArraySize {
        Max(MaxSize),
        Exact(SizeValue),
    }

    /// `max N`: at most N items (characters, for a string).
    #[derive(Debug, Clone)]
    pub struct MaxSize {
        #[rust_sitter::leaf(text = "max")]
        _max: (),
        pub value: SizeValue,
    }

    /// A size: an integer, or a constant naming one.
    #[derive(Debug, Clone)]
    pub enum SizeValue {
        Integer(IntegerLiteral),
        Constant(ScopedIdentifier),
    }

    /// Union type: union(Type Type ...)
    #[derive(Debug, Clone)]
    pub struct UnionType {
        #[rust_sitter::leaf(text = "union")]
        _union: (),
        #[rust_sitter::leaf(text = "(")]
        _open: (),
        #[rust_sitter::repeat(non_empty = true)]
        pub members: Vec<Type>,
        #[rust_sitter::leaf(text = ")")]
        _close: (),
    }

    #[derive(Debug, Clone)]
    #[rust_sitter::leaf(text = "s8")]
    pub struct S8Type;

    #[derive(Debug, Clone)]
    #[rust_sitter::leaf(text = "s16")]
    pub struct S16Type;

    #[derive(Debug, Clone)]
    #[rust_sitter::leaf(text = "s32")]
    pub struct S32Type;

    #[derive(Debug, Clone)]
    #[rust_sitter::leaf(text = "s64")]
    pub struct S64Type;

    #[derive(Debug, Clone)]
    #[rust_sitter::leaf(text = "u8")]
    pub struct U8Type;

    #[derive(Debug, Clone)]
    #[rust_sitter::leaf(text = "u16")]
    pub struct U16Type;

    #[derive(Debug, Clone)]
    #[rust_sitter::leaf(text = "u32")]
    pub struct U32Type;

    #[derive(Debug, Clone)]
    #[rust_sitter::leaf(text = "u64")]
    pub struct U64Type;

    #[derive(Debug, Clone)]
    #[rust_sitter::leaf(text = "f32")]
    pub struct F32Type;

    #[derive(Debug, Clone)]
    #[rust_sitter::leaf(text = "f64")]
    pub struct F64Type;

    #[derive(Debug, Clone)]
    #[rust_sitter::leaf(text = "bool")]
    pub struct BoolType;

    #[derive(Debug, Clone)]
    #[rust_sitter::leaf(text = "string")]
    pub struct StringType;

    #[derive(Debug, Clone)]
    #[rust_sitter::leaf(text = "char")]
    pub struct CharType;

    // ===== Expressions (Simplified) =====

    /// Expression (simplified for now)
    #[derive(Debug, Clone)]
    pub enum Expression {
        Bool(BoolLiteral),
        Integer(IntegerLiteral),
        String(StringLiteral),
        FString(FString),
        Path(ScopedPath),
        Identifier(Identifier),
    }

    /// A `::`-separated path used as a value: `u32::MIN`, `pkg::mod::DEFAULT`.
    /// Requires at least one `::` so it never overlaps a bare `Identifier`.
    /// The path is recorded as text; `compiler::references` says what it names.
    #[derive(Debug, Clone)]
    pub struct ScopedPath {
        #[rust_sitter::leaf(
            pattern = r"[a-zA-Z_][a-zA-Z0-9_]*(::[a-zA-Z_][a-zA-Z0-9_]*)+",
            transform = |s| s.to_string()
        )]
        pub text: String,
    }

    /// An f-string value: `f"flower power: {POWER}"`. Same interpolation as an
    /// `error` message - `{dotted.path}` placeholders, `{{` / `}}` escapes. The
    /// opening `f"` is a single token, so a bare identifier `f` is never
    /// mistaken for the start of one. Recorded as text; `{POWER}` is not
    /// resolved to the constant's value yet.
    #[derive(Debug, Clone)]
    pub struct FString {
        #[rust_sitter::leaf(text = "f\"")]
        _open: (),
        #[rust_sitter::repeat(non_empty = false)]
        pub parts: Vec<InterpolatedPart>,
        #[rust_sitter::leaf(text = "\"")]
        _close: (),
    }

    #[derive(Debug, Clone)]
    pub struct IntegerLiteral {
        /// The literal's value. One too large for an `i64` saturates here
        /// rather than panicking, so every caller of [`parse`] gets a tree;
        /// [`crate::schema::idl::parse::parse_schema`] refuses it (through
        /// [`crate::diagnostics::find_out_of_range_integers`]) before the
        /// tree is used.
        #[rust_sitter::leaf(
            pattern = r"-?\d+",
            transform = |s| s.parse().unwrap_or(if s.starts_with('-') { i64::MIN } else { i64::MAX })
        )]
        pub value: i64,
    }

    #[derive(Debug, Clone)]
    pub struct StringLiteral {
        #[rust_sitter::leaf(pattern = r#""([^"]*)""#, transform = |s| s[1..s.len()-1].to_string())]
        pub value: String,
    }

    /// Simple Identifier: variable/type names (no ::)
    #[derive(Debug, Clone)]
    pub struct Identifier {
        #[rust_sitter::leaf(pattern = r"[a-zA-Z_][a-zA-Z0-9_]*", transform = |s| s.to_string())]
        pub text: String,
    }

    /// Scoped Identifier: paths with :: (e.g. package::module::Type)
    #[derive(Debug, Clone)]
    pub struct ScopedIdentifier {
        #[rust_sitter::leaf(pattern = r"[a-zA-Z_][a-zA-Z0-9_]*(::[a-zA-Z_][a-zA-Z0-9_]*)*", transform = |s| s.to_string())]
        pub text: String,
    }

    // Accessor methods for grammar types
    impl Const {
        pub fn docstring(&self) -> Option<String> {
            self.docstring.as_ref().map(|d| d.joined())
        }
        pub fn name(&self) -> String {
            self.name.text.clone()
        }
        pub fn type_def(&self) -> &Type {
            &self.type_def.value
        }
        pub fn type_def_span(&self) -> (usize, usize) {
            self.type_def.span
        }
        /// Its value, for one that is a literal.
        pub fn value(&self) -> Option<&Expression> {
            match &self.value {
                ConstValue::Literal(value) => Some(value),
                ConstValue::Item(_) => None,
            }
        }

        /// The keys of an item `config.idp` can name.
        pub fn item(&self) -> Option<&[AnnotationArg]> {
            match &self.value {
                ConstValue::Item(item) => Some(&item.entries),
                ConstValue::Literal(_) => None,
            }
        }
    }

    impl TypeAlias {
        pub fn docstring(&self) -> Option<String> {
            self.docstring.as_ref().map(|d| d.joined())
        }
        pub fn annotations(&self) -> Vec<&Annotation> {
            self.annotations
                .as_ref()
                .map(|a| a.iter().collect())
                .unwrap_or_default()
        }
        pub fn name(&self) -> String {
            self.name.text.clone()
        }
        pub fn target_type(&self) -> &Type {
            &self.target_type.value
        }
        pub fn target_type_span(&self) -> (usize, usize) {
            self.target_type.span
        }
    }

    impl Struct {
        pub fn docstring(&self) -> Option<String> {
            self.docstring.as_ref().map(|d| d.joined())
        }
        pub fn annotations(&self) -> Vec<&Annotation> {
            self.annotations
                .as_ref()
                .map(|a| a.iter().collect())
                .unwrap_or_default()
        }
        pub fn name(&self) -> String {
            self.name.text.clone()
        }
        pub fn fields(&self) -> &Vec<rust_sitter::Spanned<Field>> {
            &self.fields
        }
    }

    impl Field {
        pub fn docstring(&self) -> Option<String> {
            self.docstring.as_ref().map(|d| d.joined())
        }
        pub fn annotations(&self) -> Vec<&Annotation> {
            self.annotations
                .as_ref()
                .map(|a| a.iter().collect())
                .unwrap_or_default()
        }
        pub fn optional(&self) -> bool {
            self.optional.is_some()
        }
        pub fn name(&self) -> String {
            self.name.text.clone()
        }
        pub fn field_type(&self) -> &Type {
            &self.field_type.value
        }
        pub fn field_type_span(&self) -> (usize, usize) {
            self.field_type.span
        }
        pub fn default_value(&self) -> Option<&Expression> {
            self.default.as_ref().map(|d| &d.value)
        }
    }

    impl Error {
        pub fn docstring(&self) -> Option<String> {
            self.docstring.as_ref().map(|d| d.joined())
        }
        pub fn annotations(&self) -> Vec<&Annotation> {
            self.annotations
                .as_ref()
                .map(|a| a.iter().collect())
                .unwrap_or_default()
        }
        pub fn name(&self) -> String {
            self.name.text.clone()
        }
        pub fn message(&self) -> &rust_sitter::Spanned<MessageText> {
            &self.message.value
        }
        pub fn fields(&self) -> &Vec<rust_sitter::Spanned<Field>> {
            &self.fields
        }
    }

    impl MessageText {
        /// The message as a template: `{a.b.c}` is a placeholder and `{{` /
        /// `}}` are literal braces. A plain string's braces are all literal,
        /// so they come out doubled.
        pub fn template(&self) -> String {
            match self {
                MessageText::Interpolated(f) => f.template(),
                MessageText::Plain(s) => s.value.replace('{', "{{").replace('}', "}}"),
            }
        }

        /// The message as written: `"..."` or `f"..."`.
        pub fn source(&self) -> String {
            match self {
                MessageText::Interpolated(f) => f.source(),
                MessageText::Plain(s) => format!("\"{}\"", s.value),
            }
        }

        /// What a plain string has written like a placeholder, `{value.name}`,
        /// which it prints as written. Empty for an f-string.
        pub fn uninterpolated(&self) -> Vec<String> {
            let MessageText::Plain(s) = self else {
                return Vec::new();
            };
            s.value
                .split('{')
                .skip(1)
                .filter_map(|part| part.split_once('}').map(|(path, _)| path))
                .filter(|path| {
                    !path.is_empty()
                        && path.split('.').all(|seg| {
                            seg.starts_with(|c: char| c.is_alphabetic() || c == '_')
                                && seg.chars().all(|c| c.is_alphanumeric() || c == '_')
                        })
                })
                .map(str::to_string)
                .collect()
        }
    }

    impl FString {
        /// The template between the quotes: `flower power: {POWER}`, its
        /// `{{` / `}}` escapes kept.
        pub fn template(&self) -> String {
            render_interpolated_parts(&self.parts)
        }
        /// The full source form: `f"flower power: {POWER}"`.
        pub fn source(&self) -> String {
            format!("f\"{}\"", self.template())
        }
    }

    fn render_interpolated_parts(parts: &[InterpolatedPart]) -> String {
        let mut out = String::new();
        for part in parts {
            match part {
                InterpolatedPart::Text(t) => out.push_str(&t.text),
                InterpolatedPart::Placeholder(p) => {
                    out.push('{');
                    out.push_str(&p.path.joined());
                    out.push('}');
                }
                // Kept escaped: a template reader must tell a literal brace
                // from a placeholder.
                InterpolatedPart::EscapedOpenBrace(_) => out.push_str("{{"),
                InterpolatedPart::EscapedCloseBrace(_) => out.push_str("}}"),
            }
        }
        out
    }

    impl DottedPath {
        pub fn joined(&self) -> String {
            let mut segments = vec![self.first.text.clone()];
            segments.extend(self.rest.iter().map(|s| s.segment.text.clone()));
            segments.join(".")
        }
    }

    impl SettingsKeySegment {
        fn text(&self) -> String {
            match self {
                SettingsKeySegment::Identifier(id) => id.text.clone(),
                SettingsKeySegment::Quoted(s) => s.value.clone(),
            }
        }
    }

    impl SettingsKey {
        pub fn joined(&self) -> String {
            let mut segments = vec![self.first.text()];
            segments.extend(self.rest.iter().map(|s| s.segment.text()));
            segments.join(".")
        }
    }

    impl Enum {
        pub fn docstring(&self) -> Option<String> {
            self.docstring.as_ref().map(|d| d.joined())
        }
        pub fn name(&self) -> String {
            self.name.text.clone()
        }
        pub fn variants(&self) -> &Vec<rust_sitter::Spanned<EnumVariant>> {
            &self.variants
        }
    }

    impl Settings {
        pub fn docstring(&self) -> Option<String> {
            self.docstring.as_ref().map(|d| d.joined())
        }
        pub fn name(&self) -> Option<String> {
            self.name.as_ref().map(|n| n.text.clone())
        }
        pub fn entries(&self) -> &Vec<rust_sitter::Spanned<Setting>> {
            &self.entries
        }
    }

    impl Setting {
        /// The full dotted path, joined (`"a.b.c"` - same as a bare
        /// identifier when there's no dot).
        pub fn key(&self) -> String {
            self.key.joined()
        }
        /// The dotted path's segments, for desugaring into a nested
        /// dictionary (`crate::settings::desugar`).
        pub fn key_path(&self) -> Vec<String> {
            let mut path = vec![self.key.first.text()];
            path.extend(self.key.rest.iter().map(|s| s.segment.text()));
            path
        }
        /// The value rendered as a plain string (`"true"`, `"8"`, `"core"`,
        /// `"replace"`).
        pub fn value_string(&self) -> String {
            match &self.value {
                SettingValue::Bool(b) => b.as_text().to_string(),
                SettingValue::Integer(i) => i.value.to_string(),
                SettingValue::Str(s) => s.value.clone(),
                SettingValue::Identifier(id) => id.text.clone(),
            }
        }
        /// `(path, value)` as `crate::settings` wants them - the one place
        /// the grammar's `SettingValue` maps onto the frozen `SettingsValue`.
        pub fn to_path_value(&self) -> (Vec<String>, crate::settings::value::SettingsValue) {
            use crate::settings::value::SettingsValue;
            let value = match &self.value {
                SettingValue::Bool(BoolLiteral::True) => SettingsValue::Bool(true),
                SettingValue::Bool(BoolLiteral::False) => SettingsValue::Bool(false),
                SettingValue::Integer(i) => SettingsValue::Integer(i.value),
                SettingValue::Str(s) => SettingsValue::Str(s.value.clone()),
                SettingValue::Identifier(id) => SettingsValue::Identifier(id.text.clone()),
            };
            (self.key_path(), value)
        }
    }

    impl Validator {
        pub fn docstring(&self) -> Option<String> {
            self.docstring.as_ref().map(|d| d.joined())
        }
        pub fn name(&self) -> String {
            self.name.text.clone()
        }
        pub fn properties(&self) -> &Vec<rust_sitter::Spanned<ValidatorProperty>> {
            &self.properties
        }
        /// The types after `for`, in order. Empty when `for` was left out.
        pub fn targets(&self) -> Vec<&Type> {
            match &self.targets {
                Some(t) => std::iter::once(&t.first.value)
                    .chain(t.rest.iter().map(|r| &r.target.value))
                    .collect(),
                None => Vec::new(),
            }
        }
        /// The `assert(...)` calls in the `validate` block, in order. Empty
        /// when there is no block.
        /// Where its `validate { ... }` block is, if it has one.
        pub fn validate_span(&self) -> Option<(usize, usize)> {
            self.validate.as_ref().map(|v| v.span)
        }
        pub fn asserts(&self) -> Vec<&AssertCall> {
            self.validate
                .as_ref()
                .map(|v| v.value.asserts.iter().map(|a| &a.value).collect())
                .unwrap_or_default()
        }
    }

    impl AssertCall {
        pub fn reconstruct(&self) -> String {
            format!(
                "assert({}, {})",
                self.condition.reconstruct(),
                self.message.value.source()
            )
        }
    }

    impl Condition {
        pub fn reconstruct(&self) -> String {
            let mut out = self.first.reconstruct();
            for tail in &self.rest {
                out.push_str(&format!(
                    " {} {}",
                    tail.op.as_str(),
                    tail.comparison.reconstruct()
                ));
            }
            out
        }

        /// Every member-path operand in the condition, `.`-joined
        /// (`value.length`, `params.min_chars`). Integer / string operands are
        /// not included.
        pub fn member_paths(&self) -> Vec<String> {
            let comparisons =
                std::iter::once(&self.first).chain(self.rest.iter().map(|t| &t.comparison));
            let mut out = Vec::new();
            for c in comparisons {
                for operand in [&c.left, &c.right] {
                    if let Operand::Path(p) = operand {
                        out.push(p.joined());
                    }
                }
            }
            out
        }
    }

    impl Comparison {
        pub fn reconstruct(&self) -> String {
            format!(
                "{} {} {}",
                self.left.reconstruct(),
                self.op.as_str(),
                self.right.reconstruct()
            )
        }
    }

    impl LogicalOp {
        pub fn as_str(&self) -> &'static str {
            match self {
                LogicalOp::And => "and",
                LogicalOp::Or => "or",
            }
        }
    }

    impl CompareOp {
        pub fn as_str(&self) -> &'static str {
            match self {
                CompareOp::Eq => "==",
                CompareOp::Ne => "!=",
                CompareOp::Ge => ">=",
                CompareOp::Le => "<=",
                CompareOp::Gt => ">",
                CompareOp::Lt => "<",
            }
        }
    }

    impl Operand {
        pub fn reconstruct(&self) -> String {
            match self {
                Operand::Path(p) => p.joined(),
                Operand::Integer(i) => i.value.to_string(),
                Operand::Str(s) => format!("{:?}", s.value),
            }
        }
    }

    impl ValidatorProperty {
        pub fn docstring(&self) -> Option<String> {
            self.docstring.as_ref().map(|d| d.joined())
        }
        pub fn name(&self) -> String {
            self.name.text.clone()
        }
        pub fn property_type(&self) -> &Type {
            &self.property_type.value
        }
        pub fn default_value(&self) -> Option<&Expression> {
            self.default.as_ref().map(|d| &d.value)
        }
    }

    impl Protocol {
        pub fn docstring(&self) -> Option<String> {
            self.docstring.as_ref().map(|d| d.joined())
        }
        pub fn annotations(&self) -> Vec<&Annotation> {
            self.annotations
                .as_ref()
                .map(|a| a.iter().collect())
                .unwrap_or_default()
        }
        pub fn name(&self) -> String {
            self.name.text.clone()
        }
        pub fn functions(&self) -> &Vec<rust_sitter::Spanned<Function>> {
            &self.functions
        }
    }

    impl Function {
        pub fn docstring(&self) -> Option<String> {
            self.docstring.as_ref().map(|d| d.joined())
        }
        pub fn annotations(&self) -> Vec<&Annotation> {
            self.annotations
                .as_ref()
                .map(|a| a.iter().collect())
                .unwrap_or_default()
        }
        pub fn name(&self) -> String {
            self.name.text.clone()
        }
        pub fn args(&self) -> &Option<ArgumentList> {
            &self.args
        }
        pub fn return_type(&self) -> &Option<ReturnType> {
            &self.return_type
        }
        /// Every error name in the `!` clause, in source order, as written
        /// (`Failed`, `common::Failed`). Empty when the function declares
        /// none.
        pub fn throws(&self) -> Vec<String> {
            self.throws.as_ref().map(Throws::names).unwrap_or_default()
        }
    }

    impl Throws {
        /// The clause's error names, in source order. Never empty - the
        /// grammar requires at least one name after the `!`.
        pub fn names(&self) -> Vec<String> {
            self.iter().map(|name| name.text.clone()).collect()
        }

        /// [`Throws::names`], each with where it is written.
        pub fn iter(&self) -> impl Iterator<Item = &rust_sitter::Spanned<ScopedIdentifier>> {
            std::iter::once(&self.first).chain(self.rest.iter().map(|c| &c.error_name))
        }
    }

    impl ArgumentList {
        pub fn first(&self) -> &Argument {
            &self.first
        }
        pub fn rest(&self) -> &Vec<CommaArgument> {
            &self.rest
        }
    }

    impl CommaArgument {
        pub fn arg_type(&self) -> &Argument {
            &self.arg
        }
    }

    impl Identifier {
        pub fn as_str(&self) -> &str {
            &self.text
        }
        pub fn to_string(&self) -> String {
            self.text.clone()
        }
    }

    impl IntegerLiteral {
        pub fn value(&self) -> i64 {
            self.value
        }
    }

    impl StringLiteral {
        pub fn value(&self) -> &str {
            &self.value
        }
    }

    impl ArrayType {
        pub fn elem_type(&self) -> &Type {
            &self.key
        }

        /// The exact length written (`T[N]`), if any.
        pub fn exact(&self) -> Option<&SizeValue> {
            match &self.size {
                Some(ArraySize::Exact(value)) => Some(value),
                _ => None,
            }
        }

        /// The maximum written (`T[max N]`), if any.
        pub fn max(&self) -> Option<&SizeValue> {
            match &self.size {
                Some(ArraySize::Max(max)) => Some(&max.value),
                _ => None,
            }
        }
    }

    impl SizeValue {
        /// As written: `16`, `MAX_NAME`, `limits::MAX`.
        pub fn text(&self) -> String {
            match self {
                SizeValue::Integer(i) => i.value.to_string(),
                SizeValue::Constant(c) => c.text.clone(),
            }
        }
    }

    impl UnionType {
        pub fn members(&self) -> &Vec<Type> {
            &self.members
        }
    }

    impl EnumVariant {
        pub fn identifier(&self) -> &Identifier {
            &self.name
        }
    }

    impl Argument {
        pub fn annotations(&self) -> Vec<&Annotation> {
            self.annotations
                .as_ref()
                .map(|a| a.iter().collect())
                .unwrap_or_default()
        }
        pub fn arg_type(&self) -> &Type {
            &self.arg_type.value
        }
        pub fn arg_type_span(&self) -> (usize, usize) {
            self.arg_type.span
        }
        pub fn name(&self) -> Option<&ScopedIdentifier> {
            self.name.as_ref().map(|n| &n.name)
        }
    }

    impl ReturnType {
        pub fn return_type(&self) -> &Type {
            &self.return_type.value
        }
        pub fn return_type_span(&self) -> (usize, usize) {
            self.return_type.span
        }
    }

    impl ScopedIdentifier {
        pub fn as_str(&self) -> &str {
            &self.text
        }
        pub fn to_string(&self) -> String {
            self.text.clone()
        }
    }

    impl Annotations {
        pub fn iter(&self) -> impl Iterator<Item = &Annotation> {
            std::iter::once(&self.first).chain(self.rest.iter())
        }
    }

    impl Docstring {
        pub fn lines(&self) -> impl Iterator<Item = &str> {
            std::iter::once(self.first.text.as_str())
                .chain(self.rest.iter().map(|line| line.text.as_str()))
        }
        pub fn joined(&self) -> String {
            self.lines().collect::<Vec<_>>().join("\n")
        }
    }

    impl Annotation {
        pub fn key(&self) -> String {
            self.key.text.clone()
        }
        /// The value rendered back to canonical text, if this annotation
        /// has one — `None` for a bare marker (`@idempotent`, no
        /// `=value`).
        pub fn value(&self) -> Option<String> {
            match (&self.assignment, &self.call) {
                (Some(a), _) => Some(a.value.render()),
                (None, Some(call)) => Some(call.render()),
                (None, None) => None,
            }
        }
        /// The entries of the keyed form `@key(name = value, ...)`, if
        /// that's how this was written.
        pub fn keyed(&self) -> Option<&[AnnotationArg]> {
            self.call.as_ref().map(|c| c.args.as_slice())
        }
        /// Whether this writes both `= value` and `(...)`, which says
        /// nothing a reader could trust.
        pub fn both_forms(&self) -> bool {
            self.assignment.is_some() && self.call.is_some()
        }
    }

    impl AnnotationCallArgs {
        /// `{ name = value, ... }`, as the same entries after `=` render.
        fn render(&self) -> String {
            let entries: Vec<String> =
                self.args.iter().map(|e| format!("{} = {}", e.name.text, e.value.as_text())).collect();
            format!("{{ {} }}", entries.join(", "))
        }
    }

    impl AnnotationCall {
        /// The call's arguments - none for a bare `Name`.
        pub fn args(&self) -> &[AnnotationArg] {
            self.call.as_ref().map(|c| c.args.as_slice()).unwrap_or_default()
        }
    }

    impl AnnotationValue {
        /// Render back to canonical text. Scalars round-trip as written; a
        /// list normalises to `[Name(a = 1, b = 2), ...]`.
        fn render(&self) -> String {
            match self {
                // Scalars keep their plain rendering (a bare string, not a
                // quoted literal) for back-compat with existing consumers.
                AnnotationValue::Scalar(Expression::Bool(b)) => b.as_text().to_string(),
                AnnotationValue::Scalar(Expression::Integer(i)) => i.value.to_string(),
                AnnotationValue::Scalar(Expression::String(s)) => s.value.clone(),
                AnnotationValue::Scalar(Expression::Identifier(i)) => i.text.clone(),
                AnnotationValue::Scalar(Expression::Path(p)) => p.text.clone(),
                AnnotationValue::Scalar(Expression::FString(f)) => f.source(),
                AnnotationValue::List(list) => {
                    let calls: Vec<String> = list
                        .items
                        .iter()
                        .map(|call| {
                            let args: Vec<String> = call
                                .args()
                                .iter()
                                .map(|a| {
                                    format!("{} = {}", a.name.text, a.value.as_text())
                                })
                                .collect();
                            format!("{}({})", call.name.text, args.join(", "))
                        })
                        .collect();
                    format!("[{}]", calls.join(", "))
                }
                AnnotationValue::Dict(dict) => {
                    let entries: Vec<String> = dict
                        .entries
                        .iter()
                        .map(|e| format!("{} = {}", e.name.text, e.value.as_text()))
                        .collect();
                    format!("{{ {} }}", entries.join(", "))
                }
            }
        }
    }

    impl Expression {
        /// Render back to canonical source text — a quoted string literal, a
        /// bare identifier, a `::`-path, or an `f"..."`.
        pub fn as_text(&self) -> String {
            match self {
                Expression::Bool(b) => b.as_text().to_string(),
                Expression::Integer(i) => i.value.to_string(),
                Expression::String(s) => format!("{:?}", s.value),
                Expression::Identifier(i) => i.text.clone(),
                Expression::Path(p) => p.text.clone(),
                Expression::FString(f) => f.source(),
            }
        }
    }
}

// Re-export
pub use grammar::*;
