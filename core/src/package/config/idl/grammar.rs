
#[rust_sitter::grammar("idc")]
pub mod grammar {
    #[rust_sitter::language]
    #[derive(Debug, Clone)]
    pub struct Congregation {
        #[rust_sitter::leaf(text = "congregation")]
        _keyword: (),
        pub name: Identifier,
        pub assignments: Vec<rust_sitter::Spanned<Assignment>>,
    }

    #[derive(Debug, Clone)]
    pub struct Assignment {
        pub key: Key,
        #[rust_sitter::leaf(text = "=")]
        _equals: (),
        pub value: Value,
    }

    #[derive(Debug, Clone)]
    pub enum Key {
        Identifier(Identifier),
        Namespaced(NamespacedKey),
        VersionMeta(ItemVersionMeta),
        DependencyAddress(DependencyAddress),
        /// A quoted key, `"com.acme.x@1" = { ... }`: for a name no bare
        /// key can spell, like a wire entry's dotted, versioned name.
        String(StringLiteral),
    }

    #[derive(Debug, Clone)]
    pub struct NamespacedKey {
        // `-` allowed per segment (not just `[a-zA-Z0-9_]`) so a diagnostic
        // code id (`validation::deprecated-type-usage`) is writable
        // verbatim as a `settings.diagnostics.<code>.level` dict key -
        // still requires at least one `::`, so this stays scoped to
        // namespaced tokens, not plain hyphenated words.
        #[rust_sitter::leaf(pattern = r"[a-zA-Z0-9_-]+(::[a-zA-Z0-9_-]+)+", transform = |v| v.to_string())]
        pub value: String,
    }

    /// A hop of a chain, as a consumer's `accept_unverified` pins it (core#317):
    /// the full namespace with `::` and `.` before a member,
    /// `shop::orders::Order.blob`, with the package's short id after its name
    /// (`blobs#1a2b3c4d::api::Blob`) where two packages on a chain share a name.
    ///
    /// A *value* only, never a key. The pattern needs a `.member` or a `#id`,
    /// so it can't match anything [`NamespacedKey`] does (a hop with neither is
    /// written, and parsed, as a `Value::Namespaced`), and the longest match
    /// takes the rest. A segment has no `-`, unlike a diagnostic code's, since
    /// a package, schema, type or member is an identifier.
    #[derive(Debug, Clone)]
    pub struct HopPath {
        #[rust_sitter::leaf(
            pattern = r"[a-zA-Z_][a-zA-Z0-9_]*(#[0-9a-f]{8}(::[a-zA-Z_][a-zA-Z0-9_]*)+(\.[a-zA-Z_][a-zA-Z0-9_]*)?|(::[a-zA-Z_][a-zA-Z0-9_]*)+\.[a-zA-Z_][a-zA-Z0-9_]*)",
            transform = |v| v.to_string()
        )]
        pub value: String,
    }

    #[derive(Debug, Clone)]
    pub struct ItemVersionMeta {
        #[rust_sitter::leaf(pattern = r"[a-zA-Z0-9_]+(::[a-zA-Z0-9_]+)*#[a-zA-Z0-9_\.]+", transform = |v| v.to_string())]
        pub value: String,
    }

    #[derive(Debug, Clone)]
    pub struct DependencyAddress {
         #[rust_sitter::leaf(pattern = r"[a-zA-Z0-9_]+(::[a-zA-Z0-9_]+)*@[a-zA-Z0-9_\.]+(::[a-zA-Z0-9_\.]+)*", transform = |v| v.to_string())]
         pub value: String,
    }

    #[derive(Debug, Clone)]
    pub enum Value {
        String(StringLiteral),
        Number(NumberLiteral),
        Boolean(BooleanLiteral),
        List(List),
        Dictionary(Dictionary),
        Variable(Variable),
        Namespaced(NamespacedKey),
        /// A hop with a `.member` or a `#id`; see [`HopPath`].
        Hop(HopPath),
        Identifier(Identifier),
    }

    #[derive(Debug, Clone)]
    pub struct List {
        #[rust_sitter::leaf(text = "[")]
        _lbracket: (),
        #[rust_sitter::delimited(
            #[rust_sitter::leaf(text = ",")]
            ()
        )]
        pub items: Vec<Value>,
        #[rust_sitter::leaf(text = "]")]
        _rbracket: (),
    }

    #[derive(Debug, Clone)]
    pub struct Dictionary {
        #[rust_sitter::leaf(text = "{")]
        _lbrace: (),
        pub assignments: Vec<rust_sitter::Spanned<Assignment>>,
        #[rust_sitter::leaf(text = "}")]
        _rbrace: (),
    }

    #[derive(Debug, Clone)]
    pub struct Identifier {
        #[rust_sitter::leaf(pattern = r"[a-zA-Z_][a-zA-Z0-9_]*", transform = |v| v.to_string())]
        pub value: String,
    }

    #[derive(Debug, Clone)]
    pub struct StringLiteral {
        #[rust_sitter::leaf(pattern = r#""([^"\\]|\\["\\/bfnrt]|u[0-9a-fA-F]{4})*""#, transform = |v| v.to_string())]
        pub value: String,
    }

    #[derive(Debug, Clone)]
    pub struct NumberLiteral {
        #[rust_sitter::leaf(pattern = r"\d+", transform = |v| v.to_string())]
        pub value: String,
    }

    /// Two literal-text leaves, not a combined regex - this is what lets
    /// tree-sitter's keyword-extraction prefer an exact `true`/`false`
    /// match over `Identifier`'s same-shaped regex at this position,
    /// mirroring `.ids`'s own `BoolLiteral`. A combined regex leaf (the
    /// previous shape here) doesn't get that preference, which is why
    /// `interpret_settings_value` used to need a defensive fallback
    /// matching `Value::Identifier` too - removed now that this is
    /// unambiguous.
    #[derive(Debug, Clone)]
    pub enum BooleanLiteral {
        #[rust_sitter::leaf(text = "true")]
        True,
        #[rust_sitter::leaf(text = "false")]
        False,
    }

    impl BooleanLiteral {
        /// The canonical textual spelling - mirrors `.ids`'s
        /// `BoolLiteral::as_text()`.
        pub fn as_text(&self) -> &'static str {
            match self {
                BooleanLiteral::True => "true",
                BooleanLiteral::False => "false",
            }
        }
    }


    #[derive(Debug, Clone)]
    pub struct Variable {
        #[rust_sitter::leaf(pattern = r"[a-zA-Z_][a-zA-Z0-9_]*(\.[a-zA-Z_][a-zA-Z0-9_]*)+", transform = |v| v.to_string())]
        pub value: String,
    }

    #[rust_sitter::extra]
    pub struct Whitespace {
        #[rust_sitter::leaf(pattern = r"\s")]
        _whitespace: (),
    }
    
    #[rust_sitter::extra]
    pub struct Comment {
        #[rust_sitter::leaf(pattern = r"(//.*|/\*([^*]|\*[^/])*\*/)")]
        _comment: (),
    }
}

pub use grammar::*;

impl Key {
    /// The key as written, quotes stripped from a quoted one.
    pub fn text(&self) -> String {
        match self {
            Key::Identifier(id) => id.value.clone(),
            Key::Namespaced(ns) => ns.value.clone(),
            Key::VersionMeta(vm) => vm.value.clone(),
            Key::DependencyAddress(da) => da.value.clone(),
            Key::String(s) => crate::package::config::dependency::strip_quotes(&s.value),
        }
    }
}
