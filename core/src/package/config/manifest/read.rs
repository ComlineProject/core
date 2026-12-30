//! Reading what `config.idp` says into Rust types.
//!
//! A type a key can hold is [`FromConfig`]: it says what it accepts, as a
//! [`ValueType`], and reads what was written. A dictionary with fixed keys is a
//! struct declared with [`config!`](crate::config), whose fields are its keys, so
//! reading it, checking it and describing it can't disagree. Unknown, repeated and
//! missing keys are refused here, for every one of them.
//!
//! Every error is a [`Diagnostic`] on the value it's about.

use std::any::TypeId;
use std::collections::HashMap;
use std::fmt;
use std::marker::PhantomData;
use std::sync::Mutex;

use rust_sitter::Spanned;

use crate::config_value::{self, DictKey, ValueForm, ValueType};
use crate::diagnostics::{Diagnostic, DiagnosticCode};
use crate::package::config::dependency::strip_quotes;
use crate::package::config::idl::grammar::{Assignment, BooleanLiteral, Congregation, Key, Value};

pub const INVALID_VALUE: DiagnosticCode = DiagnosticCode::error("config::invalid-value");
pub const UNKNOWN_KEY: DiagnosticCode = DiagnosticCode::error("config::unknown-key");
pub const REPEATED_KEY: DiagnosticCode = DiagnosticCode::error("config::repeated-key");
pub const MISSING_KEY: DiagnosticCode = DiagnosticCode::error("config::missing-key");

pub type Span = (usize, usize);
pub type Read<T> = Result<T, Diagnostic>;

/// A value `config.idp` can hold.
pub trait FromConfig: Sized + 'static {
    /// What can be written. Asked for through [`value_type`](Self::value_type),
    /// which keeps the answer.
    fn accepts() -> ValueType;

    fn read(written: &Written) -> Read<Self>;

    /// [`accepts`](Self::accepts), worked out once.
    ///
    /// Not asked for on the way to reading a valid value: some of the answers name
    /// the official wire entries, which are themselves read from a `config.idp`.
    fn value_type() -> ValueType {
        static KNOWN: Mutex<Option<HashMap<TypeId, ValueType>>> = Mutex::new(None);
        let known = |known: &mut Option<HashMap<_, _>>| known.get_or_insert_default().get(&TypeId::of::<Self>()).copied();

        if let Some(found) = known(&mut KNOWN.lock().unwrap()) {
            return found;
        }

        // Unlocked: this asks for the types inside it.
        let accepted = Self::accepts();
        KNOWN.lock().unwrap().get_or_insert_default().insert(TypeId::of::<Self>(), accepted);
        accepted
    }
}

/// A value as written, with its key's dotted path and where it is.
#[derive(Clone)]
pub struct Written<'a> {
    pub path: String,

    /// The value itself, or the key of a list or a dictionary, which can run
    /// over many lines.
    pub span: Span,

    pub value: &'a Value,
}

impl<'a> Written<'a> {
    /// The value of `entry`, a key of the dictionary at `parent` (empty at the
    /// root).
    pub fn of(parent: &str, entry: &'a Spanned<Assignment>) -> Self {
        let Assignment { key, value, .. } = &entry.value;
        let (start, end) = entry.span;

        let span = match literal(value) {
            // An entry ends where its value does.
            Some(text) => (end.saturating_sub(text.len()).max(start), end),
            None => (start, (start + key_len(key)).min(end)),
        };

        let key = key.text();
        let path = if parent.is_empty() { key } else { format!("{parent}.{key}") };
        Written { path, span, value }
    }

    /// An error about this value: `why` follows its path.
    pub fn problem(&self, why: impl fmt::Display) -> Diagnostic {
        Diagnostic::new(INVALID_VALUE, format!("'{}' {why}", self.path)).with_span(self.span)
    }

    /// The error for a value that isn't a `T`.
    pub fn mismatch<T: FromConfig>(&self) -> Diagnostic {
        self.problem(format!("should be {}, got {}", config_value::describe(&T::value_type()), self.form()))
    }

    /// The text of a quoted string.
    pub fn string(&self) -> Option<String> {
        match self.value {
            Value::String(text) => Some(strip_quotes(&text.value)),
            _ => None,
        }
    }

    pub fn dictionary(&self) -> Option<Entries<'a>> {
        match self.value {
            Value::Dictionary(dictionary) => {
                Some(Entries { path: self.path.clone(), span: Some(self.span), items: &dictionary.assignments })
            }
            _ => None,
        }
    }

    /// The items of a list, each at the list's own place.
    pub fn list(&self) -> Option<Vec<Written<'a>>> {
        match self.value {
            Value::List(list) => Some(list.items.iter().map(|value| Written { value, ..self.clone() }).collect()),
            _ => None,
        }
    }

    pub fn form(&self) -> ValueForm<'a> {
        let unquoted = |text: &'a str| text.trim_matches('"');
        match self.value {
            Value::String(text) => ValueForm::Str(unquoted(&text.value)),
            Value::Number(n) => n.value.parse().map_or(ValueForm::Name(&n.value), ValueForm::Integer),
            Value::Boolean(b) => ValueForm::Bool(matches!(b, BooleanLiteral::True)),
            Value::List(_) => ValueForm::List,
            Value::Dictionary(_) => ValueForm::Dict,
            Value::Identifier(name) => ValueForm::Name(&name.value),
            Value::Variable(path) => ValueForm::Path(&path.value),
            Value::Namespaced(path) => ValueForm::Path(&path.value),
            Value::Hop(path) => ValueForm::Path(&path.value),
        }
    }
}

/// A value's own text, for one that is a single word.
fn literal(value: &Value) -> Option<&str> {
    match value {
        Value::String(text) => Some(&text.value),
        Value::Number(n) => Some(&n.value),
        Value::Boolean(b) => Some(b.as_text()),
        Value::Identifier(name) => Some(&name.value),
        Value::Variable(path) => Some(&path.value),
        Value::Namespaced(path) => Some(&path.value),
        Value::Hop(path) => Some(&path.value),
        Value::List(_) | Value::Dictionary(_) => None,
    }
}

fn key_len(key: &Key) -> usize {
    match key {
        Key::String(quoted) => quoted.value.len(),
        key => key.text().len(),
    }
}

/// The entries of a dictionary, or of the whole file.
pub struct Entries<'a> {
    pub path: String,
    pub span: Option<Span>,
    pub items: &'a [Spanned<Assignment>],
}

impl<'a> Entries<'a> {
    pub fn root(config: &'a Congregation) -> Self {
        Entries { path: String::new(), span: None, items: &config.assignments }
    }

    pub fn iter(&self) -> impl Iterator<Item = (&'a Key, Written<'a>)> + '_ {
        self.items.iter().map(|entry| (&entry.value.key, Written::of(&self.path, entry)))
    }

    pub fn missing(&self, key: &str) -> Diagnostic {
        let message = match self.path.as_str() {
            "" => format!("config.idp needs a `{key}`"),
            path => format!("'{path}' needs a `{key}`"),
        };
        Diagnostic::new(MISSING_KEY, message).maybe_span(self.span)
    }

    pub fn repeated(&self, key: &str, again: &Written) -> Diagnostic {
        let place = if self.path.is_empty() { String::new() } else { format!(" in '{}'", self.path) };
        Diagnostic::new(REPEATED_KEY, format!("`{key}` is set twice{place}")).with_span(again.span)
    }

    pub fn unknown(&self, key: &str, written: &Written, known: &[DictKey]) -> Diagnostic {
        let known: Vec<String> = known.iter().map(|k| format!("`{}`", k.key)).collect();
        let place = if self.path.is_empty() { "config.idp" } else { &self.path };
        let message = format!("`{key}` isn't allowed in '{place}': expected {}", config_value::join_or(&known));
        Diagnostic::new(UNKNOWN_KEY, message).with_span(written.span)
    }
}

/// A value and where it was written.
#[derive(Debug, Clone)]
pub struct At<T> {
    pub span: Span,
    pub value: T,
}

impl<T: FromConfig> FromConfig for At<T> {
    fn accepts() -> ValueType {
        T::value_type()
    }

    fn read(written: &Written) -> Read<Self> {
        Ok(At { span: written.span, value: T::read(written)? })
    }
}

/// A key that can be left out, with no default to stand for it.
impl<T: FromConfig> FromConfig for Option<T> {
    fn accepts() -> ValueType {
        T::value_type()
    }

    fn read(written: &Written) -> Read<Self> {
        T::read(written).map(Some)
    }
}

impl FromConfig for String {
    fn accepts() -> ValueType {
        ValueType::Str
    }

    fn read(written: &Written) -> Read<Self> {
        written.string().ok_or_else(|| written.mismatch::<Self>())
    }
}

/// What the names of a [`Map`] are.
pub trait Name: 'static {
    /// What stands for the name where keys are listed: `<registry name>`.
    const PLACEHOLDER: &'static str;
    const DOCS: &'static str;

    /// The error for a `key` that can't be one, `written` its entry.
    fn check(_key: &Key, _written: &Written) -> Read<()> {
        Ok(())
    }
}

/// `{ name = value ... }` with names the user chooses, in the order written.
#[derive(Debug, Clone)]
pub struct Map<K, V> {
    pub entries: Vec<(String, V)>,
    names: PhantomData<K>,
}

impl<K, V> Default for Map<K, V> {
    fn default() -> Self {
        Map { entries: vec![], names: PhantomData }
    }
}

impl<K: Name, V: FromConfig> Map<K, V> {
    pub fn read_entries(entries: &Entries) -> Read<Self> {
        let mut map = Self::default();
        for (key, written) in entries.iter() {
            K::check(key, &written)?;
            let name = key.text();
            if map.entries.iter().any(|(known, _)| *known == name) {
                return Err(entries.repeated(&name, &written));
            }
            map.entries.push((name, V::read(&written)?));
        }

        Ok(map)
    }
}

impl<K: Name, V: FromConfig> FromConfig for Map<K, V> {
    fn accepts() -> ValueType {
        let entry = DictKey { docs: K::DOCS, ..DictKey::new(K::PLACEHOLDER, V::value_type()) };
        ValueType::Map(Box::leak(Box::new(entry)))
    }

    fn read(written: &Written) -> Read<Self> {
        Self::read_entries(&written.dictionary().ok_or_else(|| written.mismatch::<Self>())?)
    }
}

/// `types` as one that takes any of them.
pub fn any_of<const N: usize>(types: [ValueType; N]) -> ValueType {
    ValueType::AnyOf(Box::leak(Box::new(types)))
}

/// Declares what a [`Map`]'s names are: their placeholder, and in the doc
/// comment what an entry is.
#[macro_export]
#[doc(hidden)]
macro_rules! config_names {
    ($($(#[doc = $docs:literal])* pub struct $name:ident = $placeholder:literal;)*) => {$(
        $(#[doc = $docs])*
        #[derive(Debug, Clone)]
        pub struct $name;

        impl $crate::package::config::manifest::read::Name for $name {
            const PLACEHOLDER: &'static str = $placeholder;
            const DOCS: &'static str = concat!($($docs, "\n"),*);
        }
    )*};
}

/// Declares a dictionary of `config.idp`: each field is a key, its doc comment
/// what an editor shows, its type what it accepts, and its default, where it has
/// one, what leaving it out means. A field without a default is required.
/// `#[left_out("...")]` names the value that then applies, for the docs.
#[macro_export]
#[doc(hidden)]
macro_rules! config {
    ($(
        $(#[doc = $about:literal])*
        pub struct $name:ident {
            $($(#[doc = $docs:literal])* $(#[left_out($left_out:expr)])? pub $key:ident: $ty:ty $(= $default:expr)?,)*
        }
    )*) => {$(
        $(#[doc = $about])*
        #[derive(Debug, Clone)]
        pub struct $name {
            $($(#[doc = $docs])* pub $key: $ty,)*
        }

        impl $name {
            pub fn read_entries(entries: &$crate::package::config::manifest::read::Entries) -> $crate::package::config::manifest::read::Read<Self> {
                use $crate::package::config::manifest::read::FromConfig;

                $(let mut $key: Option<$ty> = None;)*
                for (key, written) in entries.iter() {
                    let key = key.text();
                    match key.as_str() {
                        $(name if name == $crate::config!(@name $key) => {
                            if $key.replace(<$ty>::read(&written)?).is_some() {
                                return Err(entries.repeated(&key, &written));
                            }
                        })*
                        _ => {
                            let known = $crate::config_value::dict_keys(&Self::value_type()).unwrap_or_default();
                            return Err(entries.unknown(&key, &written, known));
                        }
                    }
                }

                Ok($name {
                    $($key: match $key {
                        Some(value) => value,
                        None => $crate::config!(@absent entries, $key $(, $default)?),
                    },)*
                })
            }
        }

        impl $crate::package::config::manifest::read::FromConfig for $name {
            fn accepts() -> $crate::config_value::ValueType {
                use $crate::config_value::{DictKey, ValueType};
                ValueType::Dict(Box::leak(Box::new([$(DictKey {
                    docs: concat!($($docs, "\n"),*),
                    required: $crate::config!(@required $($default)?),
                    default: $crate::config!(@left_out $($left_out)?),
                    ..DictKey::new($crate::config!(@name $key), <$ty>::value_type())
                },)*])))
            }

            fn read(written: &$crate::package::config::manifest::read::Written) -> $crate::package::config::manifest::read::Read<Self> {
                Self::read_entries(&written.dictionary().ok_or_else(|| written.mismatch::<Self>())?)
            }
        }
    )*};

    // A key that is a Rust keyword is written `r#type`.
    (@name $key:ident) => { stringify!($key).trim_start_matches("r#") };
    (@left_out) => { None };
    (@left_out $is:expr) => { Some($is) };
    (@required) => { true };
    (@required $default:expr) => { false };
    (@absent $entries:ident, $key:ident) => { return Err($entries.missing($crate::config!(@name $key))) };
    (@absent $entries:ident, $key:ident, $default:expr) => { $default };
}
