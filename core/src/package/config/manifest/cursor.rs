//! What goes where the cursor is in a `config.idp`: the one question an editor
//! asks, answered from what the [`Manifest`] says it accepts.
//!
//! The text is scanned and not parsed, since what's being typed (`main = std:`)
//! doesn't parse. The answers are the keys and values themselves, so a new key
//! completes and explains itself with nothing written for it here.
//!
//! Inside `settings` there's no answer: its keys are the settings registry's
//! ([`crate::settings::keys`]).

use super::read::{FromConfig, Span};
use super::Manifest;
use crate::config_value::{dict_keys, DictKey, ItemKind, ValueType};
use crate::package::stdlib::{self, Item};
use crate::wire::official;

/// Where a cursor is.
#[derive(Debug, Clone, PartialEq)]
pub struct Place {
    /// The keys that lead there, `["publish_registries", "main"]`. For a value,
    /// the last is its own.
    pub path: Vec<String>,

    /// The word or string the cursor is in or beside, or where one would go.
    pub span: Span,

    pub expects: Expects,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Expects {
    /// A key, one of these.
    Key(Vec<&'static DictKey>),

    /// The value of this key, of this type (an item's, inside a list).
    Value(&'static DictKey, ValueType),
}

/// Something that can be written at a [`Place`].
#[derive(Debug, Clone, PartialEq)]
pub struct Suggestion {
    /// What to write in place of [`Place::span`]. A key comes without its `=`.
    pub text: String,

    pub kind: SuggestionKind,

    /// One line on what it is, where there's more to say than the text.
    pub summary: String,

    /// Markdown, empty where there's nothing to say.
    pub docs: String,

    /// Whether it's what leaving the key out means.
    pub is_default: bool,
}

impl Suggestion {
    fn value(text: String) -> Self {
        Suggestion {
            text,
            kind: SuggestionKind::Value,
            summary: String::new(),
            docs: String::new(),
            is_default: false,
        }
    }

    fn unquoted(&self) -> &str {
        self.text.trim_matches('"')
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SuggestionKind {
    /// A key, whose value is of this type.
    Key(ValueType),
    Value,

    /// The start of an address, for the rest to be typed.
    Scheme,

    /// An item some package declares.
    Item(ItemKind),
}

/// What's written under a cursor.
#[derive(Debug, Clone)]
pub enum Subject {
    /// A key, with the keys that lead to it and itself.
    Key(Vec<String>, &'static DictKey),
    Item(&'static Item),
}

/// Where `offset` is in `source`. `None` in a comment, in the package's name,
/// inside `settings`, and under a key there isn't.
pub fn at(source: &str, offset: usize) -> Option<Place> {
    let cursor = scan(source, offset)?;

    // The type of the dictionary, or the list, the cursor is in.
    let root = Manifest::value_type();
    let (mut ty, mut key) = (root, None);
    for step in &cursor.path {
        (ty, key) = match step {
            Step::Key(name) => {
                let entry = entry(&ty, name)?;
                (entry.value, Some(entry))
            }
            Step::Item => (item(&ty)?, key),
        };
    }

    let expects = if cursor.in_value {
        Expects::Value(key?, ty)
    } else {
        Expects::Key(missing_keys(&ty, &cursor.siblings)?)
    };
    let names = cursor.path.into_iter().filter_map(|step| match step {
        Step::Key(name) => Some(name),
        Step::Item => None,
    });
    Some(Place { path: names.collect(), span: cursor.span, expects })
}

/// What can be written at `offset`, and the span it replaces.
pub fn suggestions(source: &str, offset: usize) -> Option<(Span, Vec<Suggestion>)> {
    let place = at(source, offset)?;
    let suggestions = match &place.expects {
        Expects::Key(keys) => keys
            .iter()
            .filter(|key| !is_placeholder(key))
            .map(|key| Suggestion {
                text: key.key.to_string(),
                kind: SuggestionKind::Key(key.value),
                summary: key.summary(),
                docs: key.description(),
                is_default: false,
            })
            .collect(),
        Expects::Value(key, ty) => {
            let mut values = values_of(ty);
            for value in &mut values {
                value.is_default = key.default.is_some_and(|default| value.unquoted() == default);
            }
            values
        }
    };
    Some((place.span, suggestions))
}

/// What the key or the item written at `offset` is, and where it's written.
pub fn subject(source: &str, offset: usize) -> Option<(Span, Subject)> {
    let cursor = scan(source, offset)?;
    let (start, end) = cursor.span;
    let word = source[start..end].trim_matches('"');
    if word.is_empty() {
        return None;
    }

    if cursor.in_value {
        let item = [ItemKind::Registry, ItemKind::Settings]
            .into_iter()
            .flat_map(stdlib::items)
            .find(|item| item.path == word)?;
        return Some((cursor.span, Subject::Item(item)));
    }

    let (mut path, mut ty) = (vec![], Manifest::value_type());
    for step in &cursor.path {
        ty = match step {
            Step::Key(name) => {
                path.push(name.clone());
                entry(&ty, name)?.value
            }
            Step::Item => item(&ty)?,
        };
    }
    path.push(word.to_string());
    Some((cursor.span, Subject::Key(path, entry(&ty, word)?)))
}

/// Whether what's written for `key` is a name the user chooses.
fn is_placeholder(key: &DictKey) -> bool {
    key.key.starts_with('<')
}

/// The key `name` of a dictionary of type `ty`.
fn entry(ty: &ValueType, name: &str) -> Option<&'static DictKey> {
    match ty {
        ValueType::Dict(keys) => keys.iter().find(|key| key.key == name),
        ValueType::Map(entry) => Some(entry),
        ValueType::AnyOf(types) => types.iter().find_map(|ty| entry(ty, name)),
        _ => None,
    }
}

/// The type of an item of a list of type `ty`.
fn item(ty: &ValueType) -> Option<ValueType> {
    match ty {
        ValueType::List(item) => Some(**item),
        ValueType::AnyOf(types) => types.iter().find_map(item),
        _ => None,
    }
}

/// The keys a dictionary of type `ty` can still have, with `written` in it: one
/// written twice is an error.
fn missing_keys(ty: &ValueType, written: &[String]) -> Option<Vec<&'static DictKey>> {
    if let Some(keys) = dict_keys(ty) {
        return Some(keys.iter().filter(|key| !written.iter().any(|w| w == key.key)).collect());
    }
    match ty {
        ValueType::Map(entry) => Some(vec![*entry]),
        ValueType::AnyOf(types) => types.iter().find_map(|ty| missing_keys(ty, written)),
        _ => None,
    }
}

fn values_of(ty: &ValueType) -> Vec<Suggestion> {
    let quoted = |text: &str| Suggestion::value(format!("\"{text}\""));

    match ty {
        ValueType::AnyOf(types) => {
            let mut values: Vec<Suggestion> = vec![];
            for value in types.iter().flat_map(values_of) {
                // A parameter takes its words bare or quoted; one of them is enough.
                if !values.iter().any(|known| known.unquoted() == value.unquoted()) {
                    values.push(value);
                }
            }
            values
        }
        ValueType::Bool => ["true", "false"].map(|b| Suggestion::value(b.into())).into(),
        ValueType::IntegerOf(numbers) => numbers.iter().map(|n| Suggestion::value(n.to_string())).collect(),
        ValueType::Keyword(words) => words.iter().map(|word| Suggestion::value(word.to_string())).collect(),
        ValueType::StrEnum(variants) => variants.iter().map(|v| quoted(v.canonical)).collect(),
        ValueType::WireEntry(kind) => official::names(*kind).into_iter().map(quoted).collect(),
        ValueType::Address(schemes) => schemes
            .iter()
            .map(|scheme| Suggestion { kind: SuggestionKind::Scheme, ..quoted(scheme) })
            .collect(),
        ValueType::Ref(kind) => stdlib::items(*kind)
            .map(|item| Suggestion {
                kind: SuggestionKind::Item(*kind),
                summary: kind.describe().to_string(),
                docs: item.docs.clone(),
                ..Suggestion::value(item.path.clone())
            })
            .collect(),
        ValueType::Dict(_) | ValueType::Map(_) | ValueType::Settings => vec![Suggestion::value("{}".into())],
        ValueType::List(_) => vec![Suggestion::value("[]".into())],
        // Anything goes, so there's nothing to suggest.
        _ => vec![],
    }
}

/// Where a cursor is in the text alone.
struct Cursor {
    path: Vec<Step>,
    in_value: bool,
    span: Span,

    /// The other keys of the dictionary it's in.
    siblings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
enum Step {
    Key(String),

    /// Into a list.
    Item,
}

/// A dictionary or a list that's open, the whole file first.
#[derive(Default)]
struct Open {
    /// What leads to what's inside it.
    path: Vec<Step>,
    is_list: bool,

    /// The keys written in it so far.
    keys: Vec<String>,

    /// The key whose `=` or value comes next, and whether the `=` was.
    key: Option<String>,
    assigned: bool,
}

impl Open {
    /// What leads to the value that comes next.
    fn next_value(&self) -> Vec<Step> {
        let mut path = self.path.clone();
        if !self.is_list {
            path.push(Step::Key(self.key.clone().unwrap_or_default()));
        }
        path
    }
}

fn scan(source: &str, offset: usize) -> Option<Cursor> {
    let mut open = vec![Open::default()];
    let mut found: Option<(Cursor, usize)> = None;
    // `congregation <name>` opens the file, and is no key.
    let mut names_package = false;

    for (token, start, end) in (Tokens { source, at: 0 }) {
        let inside = open.last_mut()?;
        let is_word = matches!(token, Token::Word);

        let mut here = false;
        if found.is_none() {
            here = is_word && (start..=end).contains(&offset);
            let in_comment = matches!(token, Token::Comment) && start < offset && offset <= end;
            if in_comment || (here && names_package) {
                return None;
            }
            if here || offset <= start {
                let in_value = inside.assigned || inside.is_list;
                let cursor = Cursor {
                    path: if in_value { inside.next_value() } else { inside.path.clone() },
                    in_value,
                    span: if here { (start, end) } else { (offset, offset) },
                    siblings: vec![],
                };
                found = Some((cursor, open.len()));
            }
        }

        let depth = open.len();
        let inside = open.last_mut()?;
        match token {
            Token::Comment | Token::Other => {}
            Token::Word if names_package => names_package = false,
            Token::Word if inside.is_list => {}
            Token::Word if inside.assigned => (inside.key, inside.assigned) = (None, false),
            Token::Word => {
                let word = source[start..end].trim_matches('"');
                if word == "congregation" && depth == 1 && inside.keys.is_empty() {
                    names_package = true;
                    continue;
                }
                if !here {
                    inside.keys.push(word.to_string());
                }
                inside.key = Some(word.to_string());
            }
            Token::Equals => inside.assigned = inside.key.is_some(),
            Token::Open { list } => {
                let mut path = inside.next_value();
                if list {
                    path.push(Step::Item);
                }
                (inside.key, inside.assigned) = (None, false);
                open.push(Open { path, is_list: list, ..Open::default() });
            }
            // One that closes nothing is a stray.
            Token::Close if depth == 1 => {}
            Token::Close => {
                let closed = open.pop()?;
                if let Some((mut cursor, _)) = found.take_if(|(_, at)| *at == depth) {
                    cursor.siblings = closed.keys;
                    return Some(cursor);
                }
            }
            Token::End => {}
        }
    }

    // Left open, or in the file itself.
    let (mut cursor, depth) = found?;
    cursor.siblings = open.swap_remove(depth - 1).keys;
    Some(cursor)
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Token {
    /// A name, a number, a path or a quoted string.
    Word,
    Equals,
    Open { list: bool },
    Close,
    Comment,
    Other,

    /// After everything, once.
    End,
}

/// The tokens of a `config.idp`, whatever state it's in, each with where it
/// starts and ends.
struct Tokens<'a> {
    source: &'a str,
    at: usize,
}

impl Iterator for Tokens<'_> {
    type Item = (Token, usize, usize);

    fn next(&mut self) -> Option<Self::Item> {
        if self.at > self.source.len() {
            return None;
        }
        let rest = self.source[self.at..].trim_start();
        let start = self.source.len() - rest.len();
        let Some(first) = rest.chars().next() else {
            self.at = self.source.len() + 1;
            return Some((Token::End, self.source.len(), self.source.len()));
        };

        let line = rest.find('\n').unwrap_or(rest.len());
        let in_word = |c: char| c.is_alphanumeric() || "_:#.-".contains(c);
        let (token, len) = match first {
            '=' => (Token::Equals, 1),
            '{' => (Token::Open { list: false }, 1),
            '[' => (Token::Open { list: true }, 1),
            '}' | ']' => (Token::Close, 1),
            // One left open ends with its line.
            '"' => (Token::Word, rest[1..].find(['"', '\n']).map_or(rest.len(), |at| {
                at + 1 + usize::from(rest[at + 1..].starts_with('"'))
            })),
            _ if rest.starts_with("//") => (Token::Comment, line),
            _ if rest.starts_with("/*") => (Token::Comment, rest.find("*/").map_or(rest.len(), |at| at + 2)),
            c if in_word(c) => (Token::Word, rest.find(|c| !in_word(c)).unwrap_or(rest.len())),
            c => (Token::Other, c.len_utf8()),
        };
        self.at = start + len;
        Some((token, start, start + len))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `marked` with its `|` taken out, and where that was.
    fn at_bar(marked: &str) -> (String, usize) {
        let offset = marked.find('|').expect("a `|` where the cursor is");
        (marked.replacen('|', "", 1), offset)
    }

    /// What's suggested at the `|`.
    fn suggested(marked: &str) -> Vec<String> {
        let (source, offset) = at_bar(marked);
        let found = suggestions(&source, offset).map(|(_, suggestions)| suggestions).unwrap_or_default();
        found.into_iter().map(|suggestion| suggestion.text).collect()
    }

    const MAINSTREAM: &str = "std::publish::MAINSTREAM_REGISTRY";

    #[test]
    fn the_root_takes_the_keys_it_does_not_have() {
        let all = suggested("congregation app\n|");
        assert_eq!(all[0], "specification_version");
        assert_eq!(all.len(), dict_keys(&Manifest::value_type()).unwrap().len());

        // Written before the cursor or after it.
        let left = suggested("congregation app\nspecification_version = 1\npub|\nwire = {}\n");
        assert!(left.contains(&"publish_registries".to_string()));
        assert!(!left.contains(&"specification_version".to_string()));
        assert!(!left.contains(&"wire".to_string()));
    }

    #[test]
    fn a_registry_is_suggested_however_much_of_its_path_is_typed() {
        let whole = format!("congregation app\npublish_registries = {{\n    main = {MAINSTREAM}\n}}\n");
        for typed in ["|", "s|", "std|", "std:|", "std::|", "std::pub|", "std::pu|blish::X"] {
            let (source, offset) = at_bar(&whole.replace(MAINSTREAM, typed));
            let ((start, end), suggestions) = suggestions(&source, offset).unwrap();

            let item = suggestions.iter().find(|s| s.text == MAINSTREAM).expect("suggested");
            assert_eq!(item.kind, SuggestionKind::Item(ItemKind::Registry));
            assert!(item.docs.contains("official package registry"), "{}", item.docs);

            let mut picked = source.clone();
            picked.replace_range(start..end, &item.text);
            assert_eq!(picked, whole, "{typed}");
        }
        assert_eq!(
            suggested("publish_registries = { main = | }"),
            ["\"https://\"", "\"local://\"", "{}", MAINSTREAM]
        );
    }

    #[test]
    fn a_value_is_suggested_from_its_type() {
        for (marked, expected) in [
            ("specification_version = |", &["1"][..]),
            ("wire = { format = \"js| }", &["\"comline.packed@1\"", "\"json@1\"", "\"msgpack@1\""]),
            ("wire = { declares = { \"com.a.x@1\" = { kind = | } } }", &["\"format\"", "\"envelope\"", "\"handshake\""]),
            ("wire = { handshake = { scope = | } }", &["protocol", "package"]),
            ("publish_registries = { main = { | } }", &["uri"]),
            ("publish_registries = { main = { uri = | } }", &["\"https://\"", "\"local://\""]),
            ("dependencies = { a = { version = \"1\" | uri = \"x\" } }", &["path", "commit", "hash", "signature", "accept_unverified"]),
            ("code_generation = { languages = { rust#1.70.0 = { | } } }", &["generator"]),
            ("wire = |", &["{}"]),
        ] {
            assert_eq!(suggested(marked), expected, "{marked}");
        }

        // A list's items, and what's after it.
        let accepted = suggested("dependencies = { a = { accept_unverified = { P = [\"wire_agreement\", |] } } }");
        assert!(accepted.contains(&"\"schema_agreement\"".to_string()), "{accepted:?}");
        let after = suggested("dependencies = { a = { accept_unverified = { P = [[x::y]] } | } }");
        assert!(after.contains(&"path".to_string()), "{after:?}");
    }

    #[test]
    fn a_default_is_marked() {
        let (source, offset) = at_bar("wire = { envelope = | }");
        let (_, suggestions) = suggestions(&source, offset).unwrap();
        let defaults: Vec<_> = suggestions.iter().filter(|s| s.is_default).map(|s| s.text.as_str()).collect();
        assert_eq!(defaults, [format!("\"{}\"", crate::schema::idl::annotations::DEFAULT_ENVELOPE)]);
    }

    #[test]
    fn a_name_the_user_chooses_is_not_suggested() {
        for marked in ["publish_registries = { | }", "dependencies = {\n    a|\n}", "connections = { | }"] {
            assert!(suggested(marked).is_empty(), "{marked}");
            let (source, offset) = at_bar(marked);
            assert!(matches!(at(&source, offset).unwrap().expects, Expects::Key(keys) if is_placeholder(keys[0])));
        }
    }

    #[test]
    fn there_is_no_answer_where_nothing_of_the_manifest_goes() {
        for marked in [
            "congregation a|pp\n",
            "congregation app // wire|\n",
            "/* wi|re */",
            "settings = { annotations = { | } }",
            "settings = {\n    publish_registries = {\n        main = std::|\n    }\n}\n",
            "my_publish_registries = {\n    main = std::|\n}\n",
        ] {
            let (source, offset) = at_bar(marked);
            assert_eq!(at(&source, offset), None, "{marked}");
        }
    }

    #[test]
    fn a_table_left_open_and_braces_in_text_are_followed() {
        for marked in [
            "publish_registries = {\n    dev = { uri = \"local://{x\" }\n    // }\n    main = std::|\n}\n",
            "settings = { a = { b = 1 } }\npublish_registries = {\n    main = std:|",
            "}\npublish_registries = {\n    main = |",
        ] {
            assert!(suggested(marked).contains(&MAINSTREAM.to_string()), "{marked}");
        }
    }

    #[test]
    fn a_key_and_an_item_say_what_they_are() {
        let subject_at = |marked: &str| {
            let (source, offset) = at_bar(marked);
            subject(&source, offset).map(|((start, end), subject)| (source[start..end].to_string(), subject))
        };

        let Some((word, Subject::Key(path, key))) = subject_at("wire = { for|mat = \"json@1\" }") else { panic!() };
        assert_eq!((word.as_str(), path.join(".").as_str()), ("format", "wire.format"));
        assert!(key.description().contains("How values are encoded"));

        let marked = format!("publish_registries = {{ main = {} }}", MAINSTREAM.replace("pub", "pu|b"));
        let Some((_, Subject::Item(item))) = subject_at(&marked) else { panic!() };
        assert_eq!(item.path, MAINSTREAM);

        for marked in ["wrie| = {}", "publish_registries = { main = std::publish::OTHER| }", "wire = | {}"] {
            assert!(subject_at(marked).is_none(), "{marked}");
        }
    }

    /// Every offset of every prefix has an answer or none, never a panic.
    #[test]
    fn any_text_can_be_asked_about() {
        let source = "congregation é\nwire = { format = \"json@1\" [ ] } = } \"\n/* [ { = a b = [ { \"";
        for (end, _) in source.char_indices() {
            for (offset, _) in source[..end].char_indices() {
                let _ = (suggestions(&source[..end], offset), subject(&source[..end], offset));
            }
        }
    }
}
