// Standard Uses

// Crate Uses
use crate::package::config::idl::grammar::{Assignment, BooleanLiteral, Value};
use crate::package::config::ir::context::ProjectContext;
use crate::package::config::ir::frozen::{
    Dependency, FrozenUnit, LanguageDetails, ProvenGenerator, PublishRegistry, RegistryKind,
};

// External Uses
use comline_catalog::fact;

use crate::schema::ir::frozen::unit::ConfigValue;
use crate::schema::ir::compiler::settings::conformance::check_settings_conformance;

pub fn interpret_assignment(
    context: &ProjectContext,
    node: &Assignment,
    cross_package_settings: Option<&crate::settings::SettingsDict>,
) -> Result<Vec<FrozenUnit>, Box<dyn std::error::Error>> {
    let key_str = node.key.text();

    let result = match key_str.as_str() {
        "specification_version" => {
            let Value::Number(version) = &node.value else {
                return Err("'specification_version' should be a number".into());
            };

            // Only an edition this core knows (core#102); `check_config`
            // reports the same with a span and a fix where the source is at
            // hand.
            let edition = version
                .value
                .parse::<u8>()
                .ok()
                .and_then(crate::edition::Edition::from_number)
                .ok_or_else(|| {
                    format!(
                        "'specification_version = {}' isn't an edition this Comline knows (it knows {})",
                        version.value,
                        crate::edition::Edition::known()
                    )
                })?;
            vec![FrozenUnit::SpecificationVersion(edition.number())]
        }
        "code_generation" => {
            let Value::Dictionary(items) = &node.value else {
                return Err("'code_generation' should be a dictionary".into())
            };

            interpret_assignment_code_generation(&items.assignments)?
        }
        "publish_registries" => {
            let Value::Dictionary(items) = &node.value else {
                return Err("'publish_registries' should be a dictionary".into())
            };

            interpret_assigment_publish_registries(&items.assignments)?
        }
        "dependencies" => {
            let Value::Dictionary(items) = &node.value else {
                return Err("'dependencies' should be a dictionary".into())
            };

            interpret_assignment_dependencies(items)?
        }
        "settings" => {
            if let Some(resolved) = cross_package_settings {
                vec![FrozenUnit::Settings(resolved.clone())]
            } else {
                match &node.value {
                    Value::Dictionary(items) => {
                        let dict = interpret_settings_dict(items)?;
                        // The same registry check the `.ids` path runs, so
                        // an unrecognised key or wrongly-typed value in a
                        // package manifest is caught too - it subsumes the
                        // `mode`-only check that used to live here.
                        //
                        // `.idp` settings have no per-entry span tracking
                        // yet, so these carry no span rather than a wrong
                        // one. Returned as an error instead of panicking,
                        // unlike this function's other arms.
                        if let Err(diagnostics) = check_settings_conformance(
                            &dict,
                            &crate::settings::SettingsSpans::new(),
                            "the package's 'settings'",
                            None,
                        ) {
                            let joined = diagnostics
                                .iter()
                                .map(|d| format!("[{}] {}", d.code.id, d.message))
                                .collect::<Vec<_>>()
                                .join("; ");
                            return Err(format!("invalid 'settings': {joined}").into());
                        }
                        vec![FrozenUnit::Settings(dict)]
                    }
                    Value::Namespaced(ns) => {
                        return Err(format!(
                            "settings = {} is a cross-package reference, which needs a \
                             filesystem build with dependency resolution — not available in \
                             this context",
                            ns.value
                        )
                        .into())
                    }
                    _ => return Err("'settings' should be a dictionary".into()),
                }
            }
        }
        "id" => {
            let Value::String(id) = &node.value else {
                return Err("'id' should be a string, like \"3f2a...\" (`comline package build` writes one)".into())
            };
            let id = crate::package::config::dependency::strip_quotes(&id.value);
            crate::package::id::check(&id)?;
            vec![FrozenUnit::PackageId(id.to_string())]
        }
        "unverified" => vec![FrozenUnit::Unverified(interpret_assignment_unverified(&node.value)?)],
        "wire" => {
            let Value::Dictionary(items) = &node.value else {
                return Err("'wire' should be a dictionary, like \
                            { format = \"comline.packed@1\" envelope = \"comline.call@3\" handshake = \"comline.handshake@2\" }"
                    .into());
            };
            interpret_assignment_wire(Some(context), "wire", &items.assignments)?
        }
        // Each set's own wire, checked here for what it is; the sets
        // themselves are known only once the package's protocols are read, so
        // `compiler::connection_sets` judges them. Not frozen: what a set is
        // and who is in it enters the IR with core#302.
        "connections" => {
            let Value::Dictionary(items) = &node.value else {
                return Err("'connections' should be a dictionary, like \
                            { admin = { wire = { envelope = \"comline.call@3\" handshake = { name = \"comline.handshake@2\" } } } }"
                    .into());
            };
            connections_table(&items.assignments)?;
            vec![]
        }
        any => return Err(format!("'{any}' is not a recognised package-manifest key").into()),
    };

    Ok(result)
}

/// `handshake = { name = "...", k = v }`: the name as the plain form takes it,
/// and the parameters that handshake takes, each a string or a bare word as in
/// `@handshake`. With none written it freezes as the plain form does.
fn interpret_assignment_handshake(
    at: &str,
    items: &[rust_sitter::Spanned<Assignment>],
) -> Result<Vec<FrozenUnit>, Box<dyn std::error::Error>> {
    use crate::package::config::dependency::strip_quotes;
    use crate::schema::idl::annotations::{check_handshake_or_namespaced, check_handshake_params};

    let mut name = None;
    let mut written: Vec<(String, String)> = vec![];
    for assignment in items {
        let assignment = &assignment.value;
        let key = assignment.key.text();
        let value = match &assignment.value {
            Value::String(value) => strip_quotes(&value.value),
            Value::Identifier(value) => value.value.clone(),
            _ => return Err(format!("'{at}.{key}' should be a string, like \"comline.handshake@2\"").into()),
        };
        if key == "name" {
            if name.replace(value).is_some() {
                return Err(format!("'{at}.name' is set twice").into());
            }
        } else {
            written.push((key, value));
        }
    }
    let Some(name) = name else {
        return Err(format!("'{at}' needs a `name`, like {{ name = \"comline.handshake@2\" scope = \"package\" }}").into());
    };
    let name = check_handshake_or_namespaced(&name)?;
    check_handshake_params(&name, written.iter().map(|(k, v)| (k.as_str(), v.as_str())))?;

    let mut units = vec![FrozenUnit::Handshake(name)];
    if !written.is_empty() {
        units.push(FrozenUnit::HandshakeParams(written.into_iter().collect()));
    }
    Ok(units)
}

/// What `connections` states for one set: each part of its wire is `None` where
/// the set leaves it to the package's `wire`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SetWire {
    /// `wire.format`, canonical, as `wire` takes it.
    pub format: Option<String>,
    /// `wire.envelope`, canonical.
    pub envelope: Option<String>,
    /// `wire.handshake`: its name, canonical, and the parameters written with it.
    pub handshake: Option<(String, std::collections::BTreeMap<String, String>)>,
    /// `unverified`, beside `wire`: why the set gives up what its own wire
    /// does, a reason or a dictionary of them, as written.
    pub unverified: Option<ConfigValue>,
}

/// `connections = { <set> = { wire = { ... } unverified = ... } }`: what each set
/// states, in the order written, its `wire` read as the package's own is (without
/// `declares`, which only the package has). An entry the set leaves out is the
/// package's.
pub fn connections_table(
    items: &[rust_sitter::Spanned<Assignment>],
) -> Result<Vec<(String, SetWire)>, Box<dyn std::error::Error>> {
    let mut sets: Vec<(String, SetWire)> = vec![];
    for entry in items {
        let set = entry.value.key.text();
        let Value::Dictionary(fields) = &entry.value.value else {
            return Err(format!(
                "'connections.{set}' should be a dictionary, like \
                 {{ wire = {{ envelope = \"comline.call@3\" handshake = {{ name = \"comline.handshake@2\" }} }} }}"
            )
            .into());
        };
        if sets.iter().any(|(known, _)| *known == set) {
            return Err(format!("'connections.{set}' is set twice").into());
        }
        let mut set_wire = SetWire::default();
        let mut seen: Vec<String> = vec![];
        for field in &fields.assignments {
            let key = field.value.key.text();
            if seen.contains(&key) {
                return Err(format!("'connections.{set}.{key}' is set twice").into());
            }
            seen.push(key.clone());
            match key.as_str() {
                "wire" => {}
                "unverified" => {
                    let reasons = interpret_assignment_unverified(&field.value.value)
                        .map_err(|e| format!("in 'connections.{set}': {e}"))?;
                    set_wire.unverified = Some(reasons);
                    continue;
                }
                _ => {
                    return Err(format!(
                        "'{key}' is not allowed in 'connections.{set}': expected `wire` or `unverified`"
                    )
                    .into())
                }
            }
            let at = format!("connections.{set}.wire");
            let Value::Dictionary(wire) = &field.value.value else {
                return Err(format!(
                    "'{at}' should be a dictionary, like \
                     {{ format = \"comline.packed@1\" envelope = \"comline.call@3\" }}"
                )
                .into());
            };
            let mut params = std::collections::BTreeMap::new();
            let mut handshake = None;
            for unit in interpret_assignment_wire(None, &at, &wire.assignments)? {
                match unit {
                    FrozenUnit::Wire { format, envelope } => {
                        set_wire.format = format;
                        set_wire.envelope = envelope;
                    }
                    FrozenUnit::Handshake(name) => handshake = Some(name),
                    FrozenUnit::HandshakeParams(written) => params = written,
                    _ => {}
                }
            }
            set_wire.handshake = handshake.map(|name| (name, params));
        }
        sets.push((set, set_wire));
    }
    Ok(sets)
}

/// `unverified = "..."` or `unverified = { schema_agreement = "..." }`: frozen
/// as `@unverified` freezes, a reason or a dictionary of them. What the keys
/// and reasons say is judged where the guarantees are known, so an entry that
/// isn't a string is kept for that to report, not refused here.
fn interpret_assignment_unverified(value: &Value) -> Result<ConfigValue, Box<dyn std::error::Error>> {
    use crate::package::config::dependency::strip_quotes;

    match value {
        Value::String(reason) => Ok(ConfigValue::Str(strip_quotes(&reason.value))),
        Value::Dictionary(items) => {
            let entries = items.assignments.iter().map(|assignment| {
                let assignment = &assignment.value;
                let value = match &assignment.value {
                    Value::String(reason) => ConfigValue::Str(strip_quotes(&reason.value)),
                    Value::Boolean(BooleanLiteral::True) => ConfigValue::Bool(true),
                    Value::Boolean(BooleanLiteral::False) => ConfigValue::Bool(false),
                    Value::Number(n) => n.value.parse().map(ConfigValue::Integer).unwrap_or(ConfigValue::Marker),
                    Value::Identifier(name) => ConfigValue::Name(name.value.clone()),
                    _ => ConfigValue::Marker,
                };
                (assignment.key.text(), value)
            });
            Ok(ConfigValue::Dict(entries.collect()))
        }
        _ => Err("'unverified' should be a reason, like \"the gateway pins schemas by contract\", or a \
                  dictionary with one for each guarantee, like { schema_agreement = \"...\" }"
            .into()),
    }
}

/// `wire = { format = "...", envelope = "...", handshake = ..., declares = { ... } }`:
/// every entry optional, each name folded onto its canonical spelling. `at` is
/// where it was written, `wire` or `connections.<set>.wire`; only the
/// package's own (`context` given) may have `declares`.
///
/// The units come in the order the entries are written: `handshake` as
/// [`FrozenUnit::Handshake`] (and its parameters), where it's written,
/// `format` and `envelope` as one [`FrozenUnit::Wire`] where the first of
/// them is (or alone, for an empty `wire`), and `declares` as one
/// [`FrozenUnit::WireDeclaration`] per entry. So a package written as the
/// top-level `handshake`, `wire` and `encodings` of before freezes to the same
/// units in the same order, when its entries are written in that order.
fn interpret_assignment_wire(
    context: Option<&ProjectContext>,
    at: &str,
    items: &[rust_sitter::Spanned<Assignment>],
) -> Result<Vec<FrozenUnit>, Box<dyn std::error::Error>> {
    use crate::package::config::dependency::strip_quotes;
    use crate::schema::idl::annotations::check_handshake_or_namespaced;

    let (mut format, mut envelope) = (None, None);
    let mut units: Vec<FrozenUnit> = vec![];
    // Where the `Wire` unit goes: at the first `format` or `envelope`.
    let mut wire_at = None;
    let (mut handshake_seen, mut declares_seen) = (false, false);
    let allowed = if context.is_some() {
        "expected `format`, `envelope`, `handshake` or `declares`"
    } else {
        "expected `format`, `envelope` or `handshake`"
    };
    for assignment in items {
        let assignment = &assignment.value;
        let key = assignment.key.text();
        match key.as_str() {
            "format" | "envelope" => {
                let Value::String(written) = &assignment.value else {
                    return Err(format!("'{at}.{key}' should be a string, like \"comline.packed@1\"").into());
                };
                let written = strip_quotes(&written.value);
                // A namespaced name is checked once dependencies are known, since
                // one of them may declare it (`compiler::interpret`).
                let (slot, name) = if key == "format" {
                    (&mut format, crate::schema::idl::annotations::check_format_or_namespaced(&written)?)
                } else {
                    (&mut envelope, crate::schema::idl::annotations::check_envelope_or_namespaced(&written)?)
                };
                if slot.replace(name.to_string()).is_some() {
                    return Err(format!("'{at}.{key}' is set twice").into());
                }
                wire_at.get_or_insert(units.len());
            }
            "handshake" => {
                if std::mem::replace(&mut handshake_seen, true) {
                    return Err(format!("'{at}.handshake' is set twice").into());
                }
                match &assignment.value {
                    Value::String(name) => {
                        let name = check_handshake_or_namespaced(&strip_quotes(&name.value))
                            .map_err(|m| format!("in '{at}': {m}"))?;
                        units.push(FrozenUnit::Handshake(name));
                    }
                    Value::Dictionary(handshake) => {
                        units.extend(interpret_assignment_handshake(&format!("{at}.handshake"), &handshake.assignments)?)
                    }
                    _ => {
                        return Err(format!(
                            "'{at}.handshake' should be a string, like \"comline.handshake@2\", or a \
                             dictionary, like {{ name = \"comline.handshake@2\" scope = \"package\" }}"
                        )
                        .into())
                    }
                }
            }
            "declares" if context.is_some() => {
                if std::mem::replace(&mut declares_seen, true) {
                    return Err(format!("'{at}.declares' is set twice").into());
                }
                let Value::Dictionary(declared) = &assignment.value else {
                    return Err(format!(
                        "'{at}.declares' should be a dictionary, like \
                         {{ \"com.acme.x@1\" = {{ kind = \"format\" profile = \"profiles/x.json\" }} }}"
                    )
                    .into());
                };
                units.extend(interpret_wire_declares(context.unwrap(), &declared.assignments)?);
            }
            other => return Err(format!("'{other}' is not allowed in '{at}': {allowed}").into()),
        }
    }
    if wire_at.is_some() || (!handshake_seen && !declares_seen) {
        units.insert(wire_at.unwrap_or(units.len()), FrozenUnit::Wire { format, envelope });
    }
    Ok(units)
}

/// `wire.declares = { "<name>@<n>" = { kind, profile, map }, ... }`: each
/// entry freezes to a [`FrozenUnit::WireDeclaration`], its profile read from
/// the package directory and checked. Errors point at the entry in `config.idp`.
fn interpret_wire_declares(
    context: &ProjectContext,
    items: &[rust_sitter::Spanned<Assignment>],
) -> Result<Vec<FrozenUnit>, Box<dyn std::error::Error>> {
    use crate::diagnostics::Diagnostic;
    use crate::wire::{self, Profile, ProfileKind};
    use crate::package::config::dependency::strip_quotes;
    use crate::package::config::ir::context::Origin;

    let config_path = match &context.origin {
        Origin::Disk(path) => Some(path.as_path()),
        Origin::Virtual | Origin::Official => None,
    };
    let fail = |code, message: String, span: (usize, usize)| -> Box<dyn std::error::Error> {
        let diagnostic = Diagnostic::new(code, message).with_span(span);
        let source = config_path.and_then(|p| std::fs::read_to_string(p).ok());
        match source {
            Some(source) => crate::diagnostics::render(&diagnostic, "config.idp", &source).into(),
            None => diagnostic.message.into(),
        }
    };
    let policy = wire::name_policy(context);

    let mut units = vec![];
    let mut seen = std::collections::HashSet::new();
    for entry in items {
        let name = entry.value.key.text();
        // The key's own span: the entry starts with it.
        let key_len = match &entry.value.key {
            crate::package::config::idl::grammar::Key::String(s) => s.value.len(),
            _ => name.len(),
        };
        let span = (entry.span.0, (entry.span.0 + key_len).min(entry.span.1));
        wire::check_declared_name(&name, policy)
            .map_err(|m| fail(wire::WIRE_DECLARATION_NAME, m, span))?;
        if !seen.insert(name.clone()) {
            return Err(fail(wire::WIRE_DECLARATION_NAME, format!("declaration `{name}` is declared twice"), span));
        }
        let Value::Dictionary(fields) = &entry.value.value else {
            return Err(fail(
                wire::WIRE_DECLARATION,
                format!("declaration `{name}` should be a dictionary, like {{ kind = \"format\", profile = \"profiles/x.json\" }}"),
                span,
            ));
        };

        let (mut kind, mut profile, mut map) = (None, None, wire::WireMap::new());
        for field in &fields.assignments {
            let key = field.value.key.text();
            match (key.as_str(), &field.value.value) {
                ("kind", Value::String(k)) => {
                    kind = Some(match strip_quotes(&k.value).as_str() {
                        "format" => ProfileKind::Format,
                        "envelope" => ProfileKind::Envelope,
                        "handshake" => ProfileKind::Handshake,
                        other => {
                            return Err(fail(
                                wire::WIRE_DECLARATION,
                                format!("declaration `{name}`: kind `{other}` isn't one: expected `format`, `envelope` or `handshake`"),
                                span,
                            ))
                        }
                    })
                }
                ("profile", Value::String(p)) => profile = Some(strip_quotes(&p.value)),
                ("map", Value::Dictionary(languages)) => {
                    for language in &languages.assignments {
                        let id = language.value.key.text();
                        let mapping = interpret_wire_mapping(&language.value.value)
                            .map_err(|m| fail(wire::WIRE_DECLARATION, format!("declaration `{name}`, `map.{id}`: {m}"), span))?;
                        map.insert(id, mapping);
                    }
                }
                ("kind" | "profile", _) => {
                    return Err(fail(wire::WIRE_DECLARATION, format!("declaration `{name}`: `{key}` should be a string"), span))
                }
                ("map", _) => {
                    return Err(fail(
                        wire::WIRE_DECLARATION,
                        format!("declaration `{name}`: `map` should be a dictionary, like {{ rust = {{ type = \"...\" }} }}"),
                        span,
                    ))
                }
                (other, _) => {
                    return Err(fail(
                        wire::WIRE_DECLARATION,
                        format!("declaration `{name}`: `{other}` isn't allowed: expected `kind`, `profile` or `map`"),
                        span,
                    ))
                }
            }
        }
        let kind = kind.ok_or_else(|| fail(wire::WIRE_DECLARATION, format!("declaration `{name}` needs a `kind`"), span))?;
        let profile = profile.ok_or_else(|| fail(wire::WIRE_DECLARATION_PROFILE, format!("declaration `{name}` needs a `profile`"), span))?;

        // The profile, relative to the package root: a directory, or the
        // official package's embedded files.
        let root = match (&context.origin, config_path.and_then(|p| p.parent())) {
            (Origin::Official, _) => Some(ProfileRoot::Official),
            (_, Some(dir)) => Some(ProfileRoot::Dir(dir)),
            (_, None) => None,
        };
        let Some(root) = root else {
            return Err(fail(
                wire::WIRE_DECLARATION_PROFILE,
                format!("declaration `{name}`: its profile `{profile}` can't be read without a package directory"),
                span,
            ));
        };
        let profile_path = std::path::Path::new(&profile);
        if profile_path.is_absolute() || profile_path.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
            return Err(fail(
                wire::WIRE_DECLARATION_PROFILE,
                format!("declaration `{name}`: its profile `{profile}` must be a path inside the package, relative to it"),
                span,
            ));
        }
        let bytes = root.read(profile_path).map_err(|e| {
            fail(wire::WIRE_DECLARATION_PROFILE, format!("declaration `{name}`: its profile `{profile}` can't be read: {e}"), span)
        })?;
        let parsed = Profile::parse(&bytes).map_err(|m| {
            fail(wire::WIRE_DECLARATION_PROFILE, format!("declaration `{name}`: its profile `{profile}` is malformed: {m}"), span)
        })?;
        if parsed.kind != kind {
            return Err(fail(
                wire::WIRE_DECLARATION_PROFILE,
                format!(
                    "declaration `{name}` is {} {}, but its profile `{profile}` is {} {} profile",
                    article(kind.as_str()),
                    kind.as_str(),
                    article(parsed.kind.as_str()),
                    parsed.kind.as_str()
                ),
                span,
            ));
        }
        if parsed.name != name {
            return Err(fail(
                wire::WIRE_DECLARATION_PROFILE,
                format!("declaration `{name}`: its profile `{profile}` is for `{}`", parsed.name),
                span,
            ));
        }

        // Conformance vectors sit beside the profile: `profiles/x.json`'s
        // are `profiles/x.vectors.json`. Official wire entries always have them
        // (the runtime's corpus).
        let has_vectors = match root {
            ProfileRoot::Official => true,
            ProfileRoot::Dir(dir) => {
                let path = vectors_path(profile_path);
                let refuse = |m: String| {
                    let message = format!("declaration `{name}`: its vectors `{}` {m}", path.display());
                    fail(wire::WIRE_DECLARATION_VECTORS, message, span)
                };

                match std::fs::read(dir.join(&path)) {
                    Ok(bytes) => {
                        wire::vectors::check(&bytes, &parsed)
                            .map_err(|m| refuse(format!("can't prove its profile: {m}")))?;
                        true
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
                    Err(e) => return Err(refuse(format!("can't be read: {e}"))),
                }
            }
        };

        units.push(FrozenUnit::WireDeclaration {
            name,
            kind,
            profile_hash: blake3::hash(&bytes).to_hex().to_string(),
            map,
            establishes: parsed.establishes(),
            has_vectors,
            grammar: parsed.grammar(),
            calls: parsed.stated(fact::CALLS),
            directions: parsed.stated(fact::DIRECTIONS),
            facts: parsed.facts.iter().map(|(fact, stated)| (fact.clone(), stated.value.clone())).collect(),
        });
    }
    Ok(units)
}

/// Where a wire entry's conformance vectors sit, by convention: beside its
/// profile, `profiles/x.json` → `profiles/x.vectors.json`.
pub fn vectors_path(profile: &std::path::Path) -> std::path::PathBuf {
    profile.with_extension("vectors.json")
}

/// Where a package's profile paths resolve: its directory, or the official
/// package's embedded files.
enum ProfileRoot<'a> {
    Dir(&'a std::path::Path),
    Official,
}

impl ProfileRoot<'_> {
    fn read(&self, path: &std::path::Path) -> std::io::Result<Vec<u8>> {
        match self {
            ProfileRoot::Dir(dir) => std::fs::read(dir.join(path)),
            ProfileRoot::Official => comline_core_stdlib::OFFICIAL_PROFILES
                .iter()
                .find(|(embedded, _)| std::path::Path::new(embedded) == path)
                .map(|(_, contents)| contents.as_bytes().to_vec())
                .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotFound)),
        }
    }
}

/// One language's `{ type = "...", package = "...", version = "..." }`.
fn interpret_wire_mapping(
    value: &Value,
) -> Result<crate::wire::WireMapping, String> {
    use crate::package::config::dependency::strip_quotes;

    let Value::Dictionary(fields) = value else {
        return Err("should be a dictionary, like { type = \"...\" }".to_string());
    };
    let (mut ty, mut package, mut version) = (None, None, None);
    for field in &fields.assignments {
        let key = field.value.key.text();
        let Value::String(text) = &field.value.value else {
            return Err(format!("`{key}` should be a string"));
        };
        let slot = match key.as_str() {
            "type" => &mut ty,
            "package" => &mut package,
            "version" => &mut version,
            other => return Err(format!("`{other}` isn't allowed: expected `type`, `package` or `version`")),
        };
        if slot.replace(strip_quotes(&text.value)).is_some() {
            return Err(format!("`{key}` is set twice"));
        }
    }
    Ok(crate::wire::WireMapping {
        ty: ty.ok_or("needs a `type`")?,
        package,
        version,
    })
}

pub(crate) fn interpret_assignment_code_generation(
    items: &[rust_sitter::Spanned<Assignment>],
) -> Result<Vec<FrozenUnit>, Box<dyn std::error::Error>> {
    let mut languages = vec![];

    for assignment in items {
        let assignment = &assignment.value;
        let key_str = assignment.key.text();

        match key_str.as_str() {
            "languages" => {
                // Value should be Dictionary of Language -> Details
                let Value::Dictionary(lang_dict) = &assignment.value else {
                    return Err("'code_generation.languages' should be a dictionary".into())
                };

                for lang_assign in &lang_dict.assignments {
                    let lang_assign = &lang_assign.value;
                    let lang_name = lang_assign.key.text();

                    let Value::Dictionary(details) = &lang_assign.value else {
                        return Err(format!(
                            "'code_generation.languages.{lang_name}' should be a dictionary"
                        )
                        .into())
                    };

                    // A capability declaration, and what proved it. Output
                    // location and which package versions to generate are
                    // consumer-side config, not the congregation.
                    let mut generator = None;
                    for detail in &details.assignments {
                        let detail_key = detail.key.text();
                        if detail_key != "generator" {
                            return Err(format!(
                                "`code_generation.languages.{lang_name}` takes only `generator` \
                                 (got `{detail_key}`); for none, write `{lang_name} = {{}}`"
                            )
                            .into());
                        }
                        let proven = proven_generator(&detail.value.value).map_err(|why| {
                            format!("`code_generation.languages.{lang_name}.generator` {why}")
                        })?;
                        if generator.replace(proven).is_some() {
                            return Err(format!(
                                "`code_generation.languages.{lang_name}.generator` is set twice"
                            )
                            .into());
                        }
                    }

                    languages.push(FrozenUnit::CodeGeneration(LanguageDetails {
                        name: lang_name,
                        generator,
                    }));
                }
            }
            other => {
                return Err(format!("'{other}' is not allowed in 'code_generation'").into())
            }
        }
    }

    Ok(languages)
}

/// `{ name = "comline/rust" version = "0.3.0" hash = "blake3:..." }`, all three
/// required. Only their form is checked: whether there is such a generator, and
/// whether it can generate the language, is for what runs it to say.
fn proven_generator(value: &Value) -> Result<ProvenGenerator, String> {
    use crate::package::config::dependency::strip_quotes;
    let Value::Dictionary(dictionary) = value else {
        return Err("should be a dictionary with a `name`, a `version` and a `hash`".into());
    };
    let (mut name, mut version, mut hash) = (None, None, None);
    for field in &dictionary.assignments {
        let key = field.value.key.text();
        let Value::String(text) = &field.value.value else {
            return Err(format!("has a `{key}` that isn't a string"));
        };
        let slot = match key.as_str() {
            "name" => &mut name,
            "version" => &mut version,
            "hash" => &mut hash,
            other => {
                return Err(format!("has a `{other}`: expected `name`, `version` or `hash`"))
            }
        };
        if slot.replace(strip_quotes(&text.value)).is_some() {
            return Err(format!("has `{key}` twice"));
        }
    }
    let proven = ProvenGenerator {
        name: name.ok_or("needs a `name`")?,
        version: version.ok_or("needs a `version`")?,
        hash: hash.ok_or("needs a `hash`")?,
    };
    proven.check()?;
    Ok(proven)
}

/// `{ name = "https://..." }` or `{ name = { uri = "https://..." } }`, the same
/// registry either way, or `{ name = std::publish::MAINSTREAM_REGISTRY }`, one
/// `std` names. Any other name or path is an error.
fn interpret_assigment_publish_registries(
    items: &[rust_sitter::Spanned<Assignment>],
) -> Result<Vec<FrozenUnit>, Box<dyn std::error::Error>> {
    let mut targets = vec![];

    for assignment in items {
        let assignment = &assignment.value;
        let key_str = assignment.key.text();

        let registry = match &assignment.value {
            Value::String(uri) => publish_registry(&key_str, &uri.value)?,
            Value::Identifier(name) => return Err(unknown_registry(&key_str, &name.value).into()),
            Value::Namespaced(path) => std_registry(&path.value)
                .ok_or_else(|| unknown_registry(&key_str, &path.value))?,
            Value::Dictionary(dict) => {
                let mut registry = None;

                for item in &dict.assignments {
                    let item = &item.value;
                    let item_key = item.key.text();

                    match item_key.as_str() {
                        "uri" => {
                            let Value::String(uri) = &item.value else {
                                return Err("'uri' should be a string".into())
                            };
                            registry = Some(publish_registry(&key_str, &uri.value)?);
                        }
                        // method...
                        other => {
                            return Err(format!(
                                "'{other}' is not allowed in 'publish_registries'"
                            )
                            .into())
                        }
                    }
                }

                registry.ok_or_else(|| format!("publish registry '{key_str}' needs a 'uri'"))?
            }
            other => {
                return Err(format!(
                    "publish registry '{key_str}' should be a string or a dictionary with a \
                     'uri', got {other:?}"
                )
                .into())
            }
        };

        targets.push(FrozenUnit::PublishRegistry((key_str, registry)));
    }

    Ok(targets)
}

/// The registry at `literal`, a string as the grammar gives it, quotes
/// included. The address's scheme says which kind it is; the rest is kept as
/// written, for the registry client to read.
fn publish_registry(name: &str, literal: &str) -> Result<PublishRegistry, String> {
    let uri = crate::package::config::dependency::strip_quotes(literal);
    let has_scheme = |scheme| uri.strip_prefix(scheme).is_some_and(|rest| !rest.is_empty());

    let kind = if has_scheme("local://") {
        RegistryKind::LocalStorage
    } else if has_scheme("https://") {
        RegistryKind::RegistryServer
    } else {
        return Err(format!(
            "publish registry '{name}' has the address \"{uri}\", which should be \
             \"https://...\" for a server or \"local://...\" for a directory"
        ));
    };

    Ok(PublishRegistry { kind, uri })
}

/// The registry `std` names `path`. Its `uri` is the path itself, for what
/// publishes to look up: the address is the toolchain's to know and to change,
/// not a frozen version's.
fn std_registry(path: &str) -> Option<PublishRegistry> {
    crate::package::stdlib::registries()
        .any(|(known, _)| known == path)
        .then(|| PublishRegistry { kind: RegistryKind::RegistryServer, uri: path.to_string() })
}

fn unknown_registry(name: &str, reference: &str) -> String {
    let known: Vec<String> =
        crate::package::stdlib::registries().map(|(path, _)| format!("`{path}`")).collect();
    format!(
        "publish registry '{name}' is `{reference}`, which names no registry: write one std has \
         ({}), or an address, \"https://...\" or \"local://...\"",
        known.join(", ")
    )
}

/// `dependencies = { name = { version, uri/path/commit, hash }, ... }` — each
/// entry freezes to a `FrozenUnit::Dependency`. A `Path` dependency has no
/// declared version (there's nothing to read without touching the
/// filesystem, which this interpretation pass deliberately never does); it
/// freezes with a placeholder `"unresolved"` version that
/// `package::deps::resolve` overwrites with the dependency's actual current
/// version once it resolves it (see `compile_package`).
fn interpret_assignment_dependencies(
    dict: &crate::package::config::idl::grammar::Dictionary,
) -> Result<Vec<FrozenUnit>, Box<dyn std::error::Error>> {
    use crate::package::config::dependency::DependencyConfig;

    let deps = DependencyConfig::parse_dict(dict).map_err(|msg| -> Box<dyn std::error::Error> {
        msg.into()
    })?;

    let mut names: Vec<&String> = deps.keys().collect();
    names.sort(); // deterministic freeze order regardless of HashMap iteration

    Ok(names
        .into_iter()
        .map(|name| {
            let dep = &deps[name];
            FrozenUnit::Dependency(Dependency {
                author: dep.author(),
                project: dep.name.clone(),
                version: dep.declared_version().unwrap_or("unresolved").to_string(),
            })
        })
        .collect())
}

/// `settings = { ... }` - package-wide authoring policy, applying to
/// every schema by default. Unlike `code_generation`/`publish_registries`,
/// this dictionary's own nesting is meaningful content (not just grammar
/// structure) - converted recursively into `crate::settings::SettingsDict`,
/// the same shared tree `.ids`'s dotted-key settings desugar into.
fn interpret_settings_dict(
    dict: &crate::package::config::idl::grammar::Dictionary,
) -> Result<crate::settings::SettingsDict, Box<dyn std::error::Error>> {
    use crate::settings::value::SettingsDict;

    let mut out = SettingsDict::new();
    for assignment in &dict.assignments {
        let assignment = &assignment.value;
        let key_str = assignment.key.text();
        out.0.insert(key_str, interpret_settings_value(&assignment.value)?);
    }
    Ok(out)
}

fn interpret_settings_value(
    value: &Value,
) -> Result<crate::settings::SettingsValue, Box<dyn std::error::Error>> {
    use crate::package::config::dependency::strip_quotes;
    use crate::settings::value::SettingsValue;

    Ok(match value {
        Value::Boolean(BooleanLiteral::True) => SettingsValue::Bool(true),
        Value::Boolean(BooleanLiteral::False) => SettingsValue::Bool(false),
        Value::Number(n) => SettingsValue::Integer(
            n.value
                .parse()
                .map_err(|_| format!("'{}' is not a valid settings integer", n.value))?,
        ),
        Value::String(s) => SettingsValue::Str(strip_quotes(&s.value)),
        // A reserved bare keyword (`replace`) - `true`/`false` are now
        // `Boolean`'s literal-text leaves, never `Identifier`'s regex, so
        // this arm no longer needs (or has) a `true`/`false` special case.
        Value::Identifier(id) => SettingsValue::Identifier(id.value.clone()),
        Value::Dictionary(d) => SettingsValue::Dict(interpret_settings_dict(d)?),
        other => {
            return Err(format!(
                "a settings value must be a boolean, number, string, bare keyword, or \
                 nested dictionary; got {other:?}"
            )
            .into())
        }
    })
}

/// `a` or `an`, for a kind's name.
fn article(word: &str) -> &'static str {
    if word.starts_with(['a', 'e', 'i', 'o', 'u']) { "an" } else { "a" }
}
