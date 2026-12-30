//! What std declares for a `config.idp` to name: `main = std::publish::MAINSTREAM_REGISTRY`.

use std::sync::OnceLock;

use crate::config_value::ItemKind;
use crate::package::embedded::STD;
use crate::schema::idl::grammar::{self, Declaration, Type};

/// Something std declares for `config.idp` to name: a constant of one of
/// `std::config`'s types.
#[derive(Debug, Clone)]
pub struct Item {
    /// As it's named: `std::publish::MAINSTREAM_REGISTRY`.
    pub path: String,

    pub kind: ItemKind,

    /// Its doc comment, in Markdown.
    pub docs: String,

    /// The schema that declares it, and where in its source.
    pub namespace: Vec<String>,
    pub span: (usize, usize),
}

/// The items of `kind`, in the order std declares them.
pub fn of_kind(kind: ItemKind) -> impl Iterator<Item = &'static Item> {
    static ITEMS: OnceLock<Vec<Item>> = OnceLock::new();
    ITEMS.get_or_init(|| STD.config_schemas().flat_map(declared_items).collect()).iter().filter(move |i| i.kind == kind)
}

/// Panics if the schema doesn't parse, which a test proves it does.
fn declared_items((namespace, source): (Vec<String>, &'static str)) -> Vec<Item> {
    let document = grammar::parse(source).unwrap_or_else(|_| panic!("std's `{}` doesn't parse", namespace.join("::")));

    let items = document.0.iter().filter_map(|declaration| {
        let Declaration::Const(constant) = &declaration.value else { return None };
        let Type::Named(ty) = constant.type_def() else { return None };
        let kind = [ItemKind::Registry, ItemKind::Settings].into_iter().find(|kind| kind.type_name() == ty.text)?;

        Some(Item {
            path: format!("{}::{}", namespace.join("::"), constant.name()),
            kind,
            docs: constant.docstring().unwrap_or_default(),
            namespace: namespace.clone(),
            span: declaration.span,
        })
    });
    items.collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An item is a constant of a type `std::config` declares and its schema
    /// imports, with the keys `config.idp` takes for one written in place.
    #[test]
    fn every_item_is_of_a_config_type() {
        use crate::config_value::{check_entries, dict_keys, DictKey, ValueForm};
        use super::super::{read::FromConfig, RegistryKeys};
        use crate::schema::idl::grammar::Expression;

        let keys: Vec<DictKey> = dict_keys(&RegistryKeys::value_type())
            .unwrap()
            .iter()
            .map(|key| DictKey { required: false, ..*key })
            .collect();

        let mut found = 0;
        for (namespace, source) in STD.config_schemas() {
            let document = grammar::parse(source).unwrap();
            for declaration in &document.0 {
                match &declaration.value {
                    Declaration::Struct(ty) => {
                        assert_eq!((namespace[1].as_str(), ty.name().as_str()), ("config", "Registry"));
                        let fields: Vec<String> = ty.fields().iter().map(|f| f.value.name()).collect();
                        assert_eq!(fields, keys.iter().map(|k| k.key).collect::<Vec<_>>());
                    }
                    Declaration::Const(constant) => {
                        found += 1;
                        assert!(source.contains("use std::config::Registry\n"), "{namespace:?}");
                        let entries = constant.item().expect("an item").iter().map(|entry| {
                            let form = match &entry.value {
                                Expression::String(text) => ValueForm::Str(&text.value),
                                other => panic!("{other:?}"),
                            };
                            (entry.name.text.as_str(), form)
                        });
                        check_entries(&keys, entries).unwrap();
                    }
                    Declaration::Use(_) => {}
                    other => panic!("std's config schemas have no {other:?}"),
                }
            }
        }
        assert_eq!(found, of_kind(ItemKind::Registry).count(), "a constant of a type that isn't one");
    }
}
