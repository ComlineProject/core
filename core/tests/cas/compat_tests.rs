// What each version provides for `comline.handshake@2`: the package id, each
// protocol's line and wire-shape hash, each function's "since", and the
// wire entries' parameter hashes (`comline_core::compat`).

use std::fs;
use comline_core::schema::ir::frozen::unit_items;
use std::path::Path;

use comline_core::compat::{self, PackageFacts};
use comline_core::package::build::cas::objects::{Commit, Tree};
use comline_core::package::build::cas::{REF_HEAD_MAIN_FILENAME, read_ref, ObjectStore};
use comline_core::package::build::{build, release, ReleaseRequest, VersionBump};
use tempfile::TempDir;

const ID: &str = "0123456789abcdef0123456789abcdef";

fn package(source: &str) -> TempDir {
    let dir = TempDir::new().unwrap();
    config(dir.path(), "");
    fs::create_dir(dir.path().join("src")).unwrap();
    schema(dir.path(), source);
    dir
}

fn config(dir: &Path, extra: &str) {
    fs::write(
        dir.join("config.idp"),
        format!("congregation test\nid = \"{ID}\"\nspecification_version = 1\nsettings = {{\n    bounds = {{\n        string = {{\n            max = 256\n        }}\n        array = {{\n            max = 1024\n        }}\n    }}\n}}\n{extra}"),
    )
    .unwrap();
}

fn schema(dir: &Path, source: &str) {
    fs::write(dir.join("src/ping.ids"), source).unwrap();
}

fn facts(dir: &Path) -> PackageFacts {
    compat::facts(dir, None).unwrap()
}

fn line(facts: &PackageFacts, protocol: &str) -> String {
    facts.protocols.iter().find(|p| p.name == protocol).unwrap().line.clone()
}

fn since(facts: &PackageFacts, protocol: &str, function: &str) -> String {
    let p = facts.protocols.iter().find(|p| p.name == protocol).unwrap();
    p.functions.iter().find(|f| f.name == function).unwrap().since.clone()
}

fn shape(facts: &PackageFacts, protocol: &str) -> String {
    facts.protocols.iter().find(|p| p.name == protocol).unwrap().shape_hash.clone()
}

const V1: &str = "struct User {\n    id: u64\n}\n\nprotocol Users {\n    function get(id: u64) -> User;\n}\n\nprotocol Health {\n    function ping() -> u32;\n}\n";

/// Every commit's stored history is what recomputing it from what came
/// before gives.
fn assert_reproducible(dir: &Path) {
    let store = ObjectStore::new(dir);
    let mut hash = read_ref(dir, REF_HEAD_MAIN_FILENAME).unwrap();
    loop {
        let commit = Commit::from_bytes(&store.read(&hash).unwrap()).unwrap();
        let tree = Tree::from_bytes(&store.read(&commit.tree).unwrap()).unwrap();
        let stored = compat::read_history(&store, &tree).unwrap().expect("a stored history");
        let computed = compat::compute_history_of_commit(&store, &commit, &tree).unwrap();
        assert_eq!(stored, computed, "history of {}", commit.version);
        match commit.parents.first() {
            Some(parent) => hash = *parent,
            None => break,
        }
    }
}

#[test]
fn lines_move_only_for_the_protocol_that_breaks() {
    let dir = package(V1);
    build(dir.path()).unwrap();
    let first = facts(dir.path());
    assert_eq!(first.id.as_deref(), Some(ID));
    assert_eq!(first.version, "0.1.0-dev.1");
    assert_eq!(line(&first, "Users"), "0.1.0");
    release(dir.path(), &ReleaseRequest::default()).unwrap();

    // A function added: a minor, no line moves, it's new since 0.1.1.
    schema(dir.path(), &V1.replace("    function ping() -> u32;\n", "    function ping() -> u32;\n    function version() -> u32;\n"));
    build(dir.path()).unwrap();
    let added = facts(dir.path());
    assert_eq!(added.version, "0.1.1-dev.1");
    assert_eq!(line(&added, "Health"), "0.1.0");
    assert_eq!(since(&added, "Health", "ping"), "0.1.0");
    assert_eq!(since(&added, "Health", "version"), "0.1.1");

    // A type `Users` reaches breaks: its line moves to the release this
    // leads to, `Health`'s stays.
    let broken = V1.replace("id: u64\n}", "id: string\n}")
        .replace("    function ping() -> u32;\n", "    function ping() -> u32;\n    function version() -> u32;\n");
    schema(dir.path(), &broken);
    build(dir.path()).unwrap();
    let built = facts(dir.path());
    assert_eq!(built.version, "0.2.0-dev.2");
    assert_eq!(line(&built, "Users"), "0.2.0");
    assert_eq!(line(&built, "Health"), "0.1.0");
    // What a build leads to now, not what an earlier build led to.
    assert_eq!(since(&built, "Health", "version"), "0.2.0");

    let released = release(dir.path(), &ReleaseRequest::default()).unwrap();
    assert_eq!(released.version, "0.2.0");
    let at_release = facts(dir.path());
    assert_eq!(line(&at_release, "Users"), "0.2.0");
    assert_eq!(line(&at_release, "Health"), "0.1.0");
    assert_eq!(compat::facts(dir.path(), Some("0.1.0")).unwrap().protocols.len(), 2);

    assert_reproducible(dir.path());
}

/// What a protocol uses under another name is the thing it stands for, when
/// that is what changes.
#[test]
fn a_line_moves_with_what_is_behind_another_name() {
    let one = "struct User {\n    id: u64\n}\n";
    let mid = "use package::one::User as Person\n\ntype Entry = Person\n";
    for (uses, user) in [
        ("use package::one::User as Person", "Person"),
        ("use package::one as people", "people::User"),
        // The other name is another schema's.
        ("use package::mid", "mid::Entry"),
    ] {
        let dir = package(&format!("{uses}\n\nprotocol Users {{\n    function get(id: u64) -> {user};\n}}\n"));
        let schema = |name: &str, source: &str| fs::write(dir.path().join("src").join(name), source).unwrap();
        schema("one.ids", one);
        schema("mid.ids", mid);
        build(dir.path()).unwrap();
        release(dir.path(), &ReleaseRequest::default()).unwrap();
        schema("one.ids", &one.replace("id: u64", "id: char[max 8]"));
        build(dir.path()).unwrap();
        assert_reproducible(dir.path());
        assert_eq!(line(&facts(dir.path()), "Users"), "0.2.0", "{uses}");
    }
}

#[test]
fn a_function_removed_and_added_again_starts_again() {
    let dir = package(V1);
    build(dir.path()).unwrap();
    release(dir.path(), &ReleaseRequest::default()).unwrap();

    schema(dir.path(), &V1.replace("    function ping() -> u32;\n", ""));
    build(dir.path()).unwrap();
    assert_eq!(line(&facts(dir.path()), "Health"), "0.2.0");
    release(dir.path(), &ReleaseRequest::default()).unwrap();

    schema(dir.path(), V1);
    build(dir.path()).unwrap();
    let back = facts(dir.path());
    assert_eq!(since(&back, "Health", "ping"), "0.2.1");
    assert_eq!(line(&back, "Users"), "0.1.0");
    assert_reproducible(dir.path());
}

#[test]
fn a_release_as_another_version_renames_what_its_builds_led_to() {
    let dir = package(V1);
    build(dir.path()).unwrap();
    release(dir.path(), &ReleaseRequest::default()).unwrap();

    schema(dir.path(), &V1.replace("    function ping() -> u32;\n", "    function ping() -> u32;\n    function version() -> u32;\n"));
    build(dir.path()).unwrap();
    assert_eq!(since(&facts(dir.path()), "Health", "version"), "0.1.1");

    let raised = ReleaseRequest { raise: Some(VersionBump::Major), reason: Some("behaviour".into()), stable: false };
    assert_eq!(release(dir.path(), &raised).unwrap().version, "0.2.0");
    let released = facts(dir.path());
    assert_eq!(since(&released, "Health", "version"), "0.2.0");
    // A raise isn't a break: the lines stay.
    assert_eq!(line(&released, "Health"), "0.1.0");
    assert_reproducible_except_releases(dir.path());
}

/// A release made as another version than its builds led to stores the
/// renamed history; every build's stored one still recomputes.
fn assert_reproducible_except_releases(dir: &Path) {
    let store = ObjectStore::new(dir);
    let mut hash = read_ref(dir, REF_HEAD_MAIN_FILENAME).unwrap();
    loop {
        let commit = Commit::from_bytes(&store.read(&hash).unwrap()).unwrap();
        let tree = Tree::from_bytes(&store.read(&commit.tree).unwrap()).unwrap();
        let stored = compat::read_history(&store, &tree).unwrap().unwrap();
        let computed = compat::compute_history_of_commit(&store, &commit, &tree).unwrap();
        assert_eq!(stored, computed, "history of {}", commit.version);
        match commit.parents.first() {
            Some(parent) => hash = *parent,
            None => break,
        }
    }
}

#[test]
fn a_package_wire_change_moves_every_line() {
    let dir = package(V1);
    build(dir.path()).unwrap();
    release(dir.path(), &ReleaseRequest::default()).unwrap();
    let before = facts(dir.path());

    config(dir.path(), "wire = { format = \"msgpack@1\" }\n");
    build(dir.path()).unwrap();
    let after = facts(dir.path());
    assert_eq!(line(&after, "Users"), "0.2.0");
    assert_eq!(line(&after, "Health"), "0.2.0");
    assert_ne!(shape(&before, "Health"), shape(&after, "Health"));
    assert!(after.wire_entries.iter().any(|e| e.kind == "format" && e.name == "msgpack@1"));
    assert_reproducible(dir.path());
}

#[test]
fn the_shape_hash_sees_the_wire_and_nothing_else() {
    let shape_of = |source: &str, file: &str| {
        let dir = package("");
        fs::remove_file(dir.path().join("src/ping.ids")).unwrap();
        fs::write(dir.path().join("src").join(file), source).unwrap();
        build(dir.path()).unwrap();
        let f = facts(dir.path());
        (shape(&f, "Users"), shape(&f, "Health"))
    };
    let (base, health) = shape_of(V1, "ping.ids");

    // Docstrings, spans, the namespace and spelling a type through an
    // alias leave it alone.
    let documented = V1.replace("protocol Users {", "/// The users.\nprotocol Users {");
    assert_eq!(shape_of(&documented, "ping.ids").0, base);
    let moved = format!("\n\n\n{V1}");
    assert_eq!(shape_of(&moved, "ping.ids").0, base);
    assert_eq!(shape_of(V1, "pong.ids").0, base);
    let aliased = V1.replace("get(id: u64)", "get(id: UserId)").replace("struct User", "type UserId = u64\n\nstruct User");
    assert_eq!(shape_of(&aliased, "ping.ids").0, base);
    let constant = format!("const LIMIT: u32 = 3\n\n{V1}");
    assert_eq!(shape_of(&constant, "ping.ids").0, base);

    // What travels changes it, and only for the protocol that reaches it.
    let field = V1.replace("id: u64\n}", "id: u64\n    name: string\n}");
    let (users, health_after) = shape_of(&field, "ping.ids");
    assert_ne!(users, base);
    assert_eq!(health_after, health);
    let renamed_function = V1.replace("function get(", "function fetch(");
    assert_ne!(shape_of(&renamed_function, "ping.ids").0, base);
    let argument = V1.replace("get(id: u64)", "get(id: u32)");
    assert_ne!(shape_of(&argument, "ping.ids").0, base);
    let throws = format!("error NotFound {{\n    message = \"no such user\"\n}}\n\n{}", V1.replace("-> User;", "-> User ! NotFound;"));
    assert_ne!(shape_of(&throws, "ping.ids").0, base);
}

#[test]
fn the_shape_hash_sees_bounds() {
    let shape_of = |source: &str| {
        let dir = package(source);
        build(dir.path()).unwrap();
        shape(&facts(dir.path()), "Users")
    };
    let v = |name: &str, tags: &str| {
        format!(
            "struct User {{\n    id: u64\n    name: {name}\n    tags: {tags}\n}}\n\nprotocol Users {{\n    function get(id: u64) -> User;\n}}\n"
        )
    };
    let base = shape_of(&v("char[max 32]", "u32[max 8]"));

    // A docstring leaves it alone; spelling the same maximum through a
    // constant does too, since it's stored resolved.
    let documented = v("char[max 32]", "u32[max 8]").replace("    name:", "    /// The name.\n    name:");
    assert_eq!(shape_of(&documented), base);
    let constant = format!("const NAME: u32 = 32\n\n{}", v("char[max NAME]", "u32[max 8]"));
    assert_eq!(shape_of(&constant), base);

    // Every maximum travels: a string's, an array's, and the settings
    // default an unwritten one takes (`bounds.string.max = 256`).
    assert_ne!(shape_of(&v("char[max 33]", "u32[max 8]")), base);
    assert_ne!(shape_of(&v("char[max 32]", "u32[max 9]")), base);
    assert_eq!(shape_of(&v("string", "u32[max 8]")), shape_of(&v("char[max 256]", "u32[max 8]")));
    assert_ne!(shape_of(&v("string", "u32[max 8]")), base);
    // A single `char` isn't a string of one.
    assert_ne!(shape_of(&v("char", "u32[max 8]")), shape_of(&v("char[max 1]", "u32[max 8]")));

    // `@max_depth` travels too.
    let tree = |depth: u32| {
        format!(
            "@max_depth = {depth}\nstruct Node {{\n    children: Node[max 4]\n}}\n\nprotocol Users {{\n    function get(id: u64) -> Node;\n}}\n"
        )
    };
    assert_ne!(shape_of(&tree(8)), shape_of(&tree(9)));
    assert_eq!(shape_of(&tree(8).replace("@max_depth", "/// A node.\n@max_depth")), shape_of(&tree(8)));
}

#[test]
fn wire_carry_a_hash_of_their_parameters() {
    use std::collections::BTreeMap;
    let a = compat::wire_facts("envelope", "jsonrpc", BTreeMap::new());
    let b = compat::wire_facts("envelope", "jsonrpc", BTreeMap::from([("method_names".to_string(), "qualified".to_string())]));
    assert_ne!(a.param_hash, b.param_hash);
    assert_eq!(a, compat::wire_facts("envelope", "jsonrpc", BTreeMap::new()));
}

#[test]
fn changing_the_id_is_major_and_a_malformed_one_is_refused() {
    let dir = package(V1);
    build(dir.path()).unwrap();
    fs::write(
        dir.path().join("config.idp"),
        "congregation test\nid = \"ffffffffffffffffffffffffffffffff\"\nspecification_version = 1\n",
    )
    .unwrap();
    assert_eq!(build(dir.path()).unwrap().version_bump, VersionBump::Major);

    fs::write(dir.path().join("config.idp"), "congregation test\nid = \"nope\"\nspecification_version = 1\n").unwrap();
    let err = build(dir.path()).err().expect("a malformed id is refused").to_string();
    assert!(err.contains("hex"), "{err}");
}

#[test]
fn a_version_built_before_facts_gets_them_computed() {
    let dir = package(V1);
    build(dir.path()).unwrap();
    let store = ObjectStore::new(dir.path());
    let hash = read_ref(dir.path(), REF_HEAD_MAIN_FILENAME).unwrap();
    let commit = Commit::from_bytes(&store.read(&hash).unwrap()).unwrap();
    let tree = Tree::from_bytes(&store.read(&commit.tree).unwrap()).unwrap();
    let bare = compat::without_facts(&tree);
    assert!(compat::read_history(&store, &bare).unwrap().is_none());
    let computed = compat::compute_history_of_commit(&store, &commit, &bare).unwrap();
    assert_eq!(Some(computed), compat::read_history(&store, &tree).unwrap());
}

/// The `Users` shape hash of `source` under `config.idp` extras `wire`.
fn shape_under(wire: &str, source: &str) -> String {
    let dir = package(source);
    config(dir.path(), wire);
    build(dir.path()).unwrap();
    shape(&facts(dir.path()), "Users")
}

const TWO: &str = "struct User {\n    id: u64\n    name: string\n}\n\nprotocol Users {\n    function get(id: u64) -> User;\n    function count() -> u32;\n}\n";

#[test]
fn function_order_counts_only_where_calls_go_by_index() {
    let reordered = TWO.replace(
        "    function get(id: u64) -> User;\n    function count() -> u32;\n",
        "    function count() -> u32;\n    function get(id: u64) -> User;\n",
    );
    // JSON-RPC calls by name: a reorder is no change on the wire.
    let jsonrpc = "wire = { envelope = \"jsonrpc\" }\n";
    assert_eq!(shape_under(jsonrpc, TWO), shape_under(jsonrpc, &reordered));
    // `comline.call@2` calls by index: it is.
    assert_ne!(shape_under("", TWO), shape_under("", &reordered));
}

#[test]
fn field_order_counts_only_where_fields_go_by_position() {
    let reordered = TWO.replace("    id: u64\n    name: string\n", "    name: string\n    id: u64\n");
    // `json@1` keys fields by name.
    let json = "wire = { format = \"json@1\" }\n";
    assert_eq!(shape_under(json, TWO), shape_under(json, &reordered));
    // `comline.packed@1` by position.
    assert_ne!(shape_under("", TWO), shape_under("", &reordered));
}

#[test]
fn protocols_of_the_same_name_in_two_schemas_have_their_own_facts() {
    let api = |ty: &str, field: &str| {
        format!("struct {ty} {{\n    v: {field}\n}}\n\nprotocol Api {{\n    function get() -> {ty};\n}}\n")
    };
    let dir = package("");
    fs::remove_file(dir.path().join("src/ping.ids")).unwrap();
    fs::write(dir.path().join("src/alpha.ids"), api("Alpha", "u32")).unwrap();
    fs::write(dir.path().join("src/beta.ids"), api("Beta", "u32")).unwrap();
    build(dir.path()).unwrap();
    release(dir.path(), &ReleaseRequest::default()).unwrap();

    // Only beta's `Api` breaks.
    fs::write(dir.path().join("src/beta.ids"), api("Beta", "string")).unwrap();
    build(dir.path()).unwrap();
    let f = facts(dir.path());
    let apis: Vec<_> = f.protocols.iter().filter(|p| p.name == "Api").collect();
    assert_eq!(apis.len(), 2, "{f:?}");
    let line_of = |ns: &str| apis.iter().find(|p| p.namespace.ends_with(ns)).unwrap().line.clone();
    assert_eq!(line_of("alpha"), "0.1.0");
    assert_eq!(line_of("beta"), "0.2.0");
    assert!(apis.iter().all(|p| p.path == format!("{}::Api", p.namespace)));
    assert_reproducible(dir.path());
}

#[test]
fn a_renamed_namespace_keeps_its_protocols_history() {
    let dir = package(V1);
    build(dir.path()).unwrap();
    release(dir.path(), &ReleaseRequest::default()).unwrap();
    fs::rename(dir.path().join("src/ping.ids"), dir.path().join("src/pong.ids")).unwrap();
    build(dir.path()).unwrap();
    let f = facts(dir.path());
    assert_eq!(f.version, "0.2.0-dev.1", "a rename is still major for code");
    assert!(f.protocols.iter().all(|p| p.namespace.ends_with("pong")), "{f:?}");
    assert_eq!(line(&f, "Users"), "0.1.0");
    assert_eq!(since(&f, "Health", "ping"), "0.1.0");
}

// ---------- wire numbers (core#127) ----------

fn number(facts: &PackageFacts, protocol: &str) -> u16 {
    facts.protocols.iter().find(|p| p.name == protocol).unwrap().number
}

fn fnumber(facts: &PackageFacts, protocol: &str, function: &str) -> u16 {
    let p = facts.protocols.iter().find(|p| p.name == protocol).unwrap();
    p.functions.iter().find(|f| f.name == function).unwrap().number
}

fn history(dir: &Path) -> compat::History {
    let store = ObjectStore::new(dir);
    compat::history_of_commit(&store, &read_ref(dir, REF_HEAD_MAIN_FILENAME).unwrap()).unwrap()
}

#[test]
fn numbers_are_assigned_in_order_and_kept_across_builds_and_releases() {
    let dir = package(V1);
    build(dir.path()).unwrap();
    let first = facts(dir.path());
    assert_eq!((number(&first, "Users"), number(&first, "Health")), (0, 1));
    assert_eq!(fnumber(&first, "Users", "get"), 0);
    assert_eq!(fnumber(&first, "Health", "ping"), 0);
    release(dir.path(), &ReleaseRequest::default()).unwrap();

    // A function inserted before the others and a protocol added first:
    // the released ones keep theirs, the new ones come after.
    let more = format!(
        "protocol Admin {{\n    function reset();\n}}\n\n{}",
        V1.replace("    function ping() -> u32;\n", "    function version() -> u32;\n    function ping() -> u32;\n")
    );
    schema(dir.path(), &more);
    build(dir.path()).unwrap();
    let built = facts(dir.path());
    assert_eq!(number(&built, "Admin"), 2);
    assert_eq!((number(&built, "Users"), number(&built, "Health")), (0, 1));
    assert_eq!(fnumber(&built, "Health", "ping"), 0);
    assert_eq!(fnumber(&built, "Health", "version"), 1);
    release(dir.path(), &ReleaseRequest::default()).unwrap();
    let released = facts(dir.path());
    assert_eq!(number(&released, "Admin"), 2);
    assert_eq!(fnumber(&released, "Health", "version"), 1);
    // The earlier release's facts didn't change.
    let old = compat::facts(dir.path(), Some("0.1.0")).unwrap();
    assert_eq!((number(&old, "Users"), number(&old, "Health")), (0, 1));
    assert_reproducible(dir.path());
}

#[test]
fn a_removed_number_is_retired_and_a_re_added_item_gets_a_new_one() {
    let dir = package(V1);
    build(dir.path()).unwrap();
    release(dir.path(), &ReleaseRequest::default()).unwrap();

    // Removed and added back before a release: what builds did and undid
    // doesn't count, it keeps its number.
    schema(dir.path(), &V1.replace("    function ping() -> u32;\n", "    function version() -> u32;\n"));
    build(dir.path()).unwrap();
    assert_eq!(fnumber(&facts(dir.path()), "Health", "version"), 1);
    schema(dir.path(), V1);
    build(dir.path()).unwrap();
    assert_eq!(fnumber(&facts(dir.path()), "Health", "ping"), 0);

    // Removed in a release: retired, under the name that had it.
    let without = V1
        .replace("    function ping() -> u32;\n", "    function version() -> u32;\n")
        .replace("protocol Users {\n    function get(id: u64) -> User;\n}\n\n", "");
    schema(dir.path(), &without);
    build(dir.path()).unwrap();
    release(dir.path(), &ReleaseRequest::default()).unwrap();
    let h = history(dir.path());
    assert_eq!(h.retired, vec![compat::Retired { number: 0, name: "ping::Users".into() }]);
    let health = h.protocols.iter().find(|p| p.path == "ping::Health").unwrap();
    assert_eq!(health.retired, vec![compat::Retired { number: 0, name: "ping".into() }]);
    assert_eq!(health.functions[0].number, 1);

    // Added back: new numbers, above everything the scope ever had.
    schema(dir.path(), &format!("{without}\n{}", "protocol Users {\n    function get(id: u64) -> User;\n}\n")
        .replace("    function version() -> u32;\n", "    function version() -> u32;\n    function ping() -> u32;\n"));
    build(dir.path()).unwrap();
    let back = facts(dir.path());
    assert_eq!(number(&back, "Users"), 2);
    assert_eq!(number(&back, "Health"), 1);
    assert_eq!(fnumber(&back, "Health", "ping"), 2);
    assert_eq!(fnumber(&back, "Health", "version"), 1);
    // Still retired: the numbers are held by new items, the old ones' stay
    // reserved.
    assert!(history(dir.path()).retired.iter().any(|r| r.number == 0));
    assert_reproducible(dir.path());
}

#[test]
fn an_explicit_id_wins_and_assigned_numbers_skip_it() {
    let dir = package(&V1.replace("protocol Health", "@id = 0\nprotocol Health").replace(
        "    function ping() -> u32;\n",
        "    function ping() -> u32;\n    @id = 0\n    function version() -> u32;\n",
    ));
    build(dir.path()).unwrap();
    let f = facts(dir.path());
    assert_eq!((number(&f, "Users"), number(&f, "Health")), (1, 0));
    assert_eq!((fnumber(&f, "Health", "ping"), fnumber(&f, "Health", "version")), (1, 0));
    assert_reproducible(dir.path());

    // Two of the same in one scope.
    schema(dir.path(), &V1.replace("protocol Health", "@id = 3\nprotocol Health").replace("protocol Users", "@id = 3\nprotocol Users"));
    let err = build(dir.path()).unwrap_err().to_string();
    assert!(err.contains("`ping::Users` and `ping::Health` both have `@id = 3`"), "{err}");

    // Out of range.
    schema(dir.path(), &V1.replace("protocol Health", "@id = 70000\nprotocol Health"));
    let err = build(dir.path()).unwrap_err().to_string();
    assert!(err.contains("'@id' must be an integer from 0 to 65535, got 70000"), "{err}");
}

#[test]
fn the_reuse_guard_refuses_an_id_history_gave_another_item() {
    let dir = package(V1);
    build(dir.path()).unwrap();
    release(dir.path(), &ReleaseRequest::default()).unwrap();

    // Users holds 0.
    schema(dir.path(), &V1.replace("protocol Health", "@id = 0\nprotocol Health"));
    let err = build(dir.path()).unwrap_err().to_string();
    assert!(err.contains("`@id = 0` on protocol `ping::Health`: 0 was protocol `ping::Users`'s number"), "{err}");

    // `ping` is retired: its number stays reserved.
    schema(dir.path(), &V1.replace("    function ping() -> u32;\n", "    function version() -> u32;\n"));
    build(dir.path()).unwrap();
    release(dir.path(), &ReleaseRequest::default()).unwrap();
    schema(dir.path(), &V1.replace("    function ping() -> u32;\n", "    function version() -> u32;\n    @id = 0\n    function status() -> u32;\n"));
    let err = build(dir.path()).unwrap_err().to_string();
    assert!(err.contains("`@id = 0` on function `status`: 0 was function `ping`'s number"), "{err}");

    // The item that had it may take it back explicitly.
    schema(dir.path(), &V1.replace("    function ping() -> u32;\n", "    function version() -> u32;\n    @id = 0\n    function ping() -> u32;\n"));
    build(dir.path()).unwrap();
    assert_eq!(fnumber(&facts(dir.path()), "Health", "ping"), 0);
    assert!(history(dir.path()).protocols.iter().all(|p| p.retired.is_empty()));
    assert_reproducible(dir.path());
}

#[test]
fn a_released_item_keeps_its_number_when_its_explicit_id_is_dropped() {
    let dir = package(&V1.replace("protocol Health", "@id = 7\nprotocol Health"));
    build(dir.path()).unwrap();
    release(dir.path(), &ReleaseRequest::default()).unwrap();
    assert_eq!(number(&facts(dir.path()), "Health"), 7);
    schema(dir.path(), V1);
    build(dir.path()).unwrap();
    let f = facts(dir.path());
    assert_eq!((number(&f, "Users"), number(&f, "Health")), (0, 7));
    // Changing it is a new number: the old one is retired.
    schema(dir.path(), &V1.replace("protocol Health", "@id = 9\nprotocol Health"));
    build(dir.path()).unwrap();
    assert_eq!(number(&facts(dir.path()), "Health"), 9);
    assert_eq!(history(dir.path()).retired, vec![compat::Retired { number: 7, name: "ping::Health".into() }]);
    assert_reproducible(dir.path());
}

#[test]
fn a_renamed_protocol_keeps_its_number() {
    let dir = package(V1);
    build(dir.path()).unwrap();
    release(dir.path(), &ReleaseRequest::default()).unwrap();
    schema(dir.path(), &V1.replace("protocol Health", "protocol Status"));
    build(dir.path()).unwrap();
    let f = facts(dir.path());
    assert_eq!(number(&f, "Status"), 1);
    assert_eq!(fnumber(&f, "Status", "ping"), 0);
    assert!(history(dir.path()).retired.is_empty());
    assert_reproducible(dir.path());
}

// ---------- what a number stands for (core#440) ----------

fn identity(facts: &PackageFacts, protocol: &str) -> String {
    facts.protocols.iter().find(|p| p.name == protocol).unwrap().identity.clone()
}

fn fidentity(facts: &PackageFacts, protocol: &str, function: &str) -> String {
    let p = facts.protocols.iter().find(|p| p.name == protocol).unwrap();
    p.functions.iter().find(|f| f.name == function).unwrap().identity.clone()
}

/// The package in `dir` as another person has it, history included.
fn another_copy(dir: &Path) -> TempDir {
    fn copy(from: &Path, to: &Path) {
        fs::create_dir_all(to).unwrap();
        for entry in fs::read_dir(from).unwrap().map(Result::unwrap) {
            let to = to.join(entry.file_name());
            if entry.path().is_dir() {
                copy(&entry.path(), &to);
            } else {
                fs::copy(entry.path(), to).unwrap();
            }
        }
    }
    let other = TempDir::new().unwrap();
    copy(dir, other.path());
    other
}

/// What two people build from one release, each with their own source.
fn two_builds(released: &str, ours: &str, theirs: &str) -> (PackageFacts, PackageFacts) {
    let dir = package(released);
    build(dir.path()).unwrap();
    release(dir.path(), &ReleaseRequest::default()).unwrap();
    let other = another_copy(dir.path());
    schema(dir.path(), ours);
    schema(other.path(), theirs);
    build(dir.path()).unwrap();
    build(other.path()).unwrap();
    (facts(dir.path()), facts(other.path()))
}

const GET: &str = "    function get(id: u64) -> User;\n";

#[test]
fn two_builds_that_add_different_things_tell_them_apart() {
    let ours = V1.replace(GET, &format!("{GET}    function rename(from: string, to: string);\n"))
        + "\nprotocol Admin {\n    function reset();\n}\n";
    let theirs = V1.replace(GET, &format!("{GET}    function rename(to: string, from: string);\n"))
        + "\nprotocol Billing {\n    function reset();\n}\n";
    let (a, b) = two_builds(V1, &ours, &theirs);

    // One line and one number in both, so only the identity tells.
    assert_eq!(line(&a, "Users"), line(&b, "Users"));
    assert_eq!(fnumber(&a, "Users", "rename"), fnumber(&b, "Users", "rename"));
    assert_ne!(fidentity(&a, "Users", "rename"), fidentity(&b, "Users", "rename"));
    assert_eq!(line(&a, "Admin"), line(&b, "Billing"));
    assert_eq!(number(&a, "Admin"), number(&b, "Billing"));
    assert_ne!(identity(&a, "Admin"), identity(&b, "Billing"));

    // What the release has is the same thing in both.
    assert_eq!(identity(&a, "Users"), identity(&b, "Users"));
    assert_eq!(fidentity(&a, "Users", "get"), fidentity(&b, "Users", "get"));
}

/// Both break one protocol, so both have it at the next release's line.
#[test]
fn two_builds_that_break_a_function_differently_tell_them_apart() {
    let released = "protocol Bank {\n    function pay(amount: u64, to: u64);\n    function balance() -> u64;\n}\n";
    let pay = |arguments: &str| released.replace("amount: u64, to: u64", arguments);
    let (a, b) =
        two_builds(released, &pay("amount: u64, to: u64, tip: u64"), &pay("amount: u64, tip: u64, to: u64"));

    assert_eq!((line(&a, "Bank"), line(&b, "Bank")), ("0.2.0".into(), "0.2.0".into()));
    assert_eq!(identity(&a, "Bank"), identity(&b, "Bank"));
    assert_eq!(fnumber(&a, "Bank", "pay"), fnumber(&b, "Bank", "pay"));
    assert_ne!(fidentity(&a, "Bank", "pay"), fidentity(&b, "Bank", "pay"));
    assert_eq!(fidentity(&a, "Bank", "balance"), fidentity(&b, "Bank", "balance"), "neither changed it");
}

/// Names of protocols and schemas don't reach the wire, so renaming one doesn't
/// change what its number stands for, in a build or in any release after it.
#[test]
fn a_rename_keeps_the_identity() {
    let dir = package(V1);
    build(dir.path()).unwrap();
    release(dir.path(), &ReleaseRequest::default()).unwrap();
    let first = facts(dir.path());
    let assert_same = |f: &PackageFacts| {
        assert_eq!(identity(f, "Status"), identity(&first, "Health"), "{}", f.version);
        assert_eq!(fidentity(f, "Status", "ping"), fidentity(&first, "Health", "ping"), "{}", f.version);
        assert_eq!(identity(f, "Users"), identity(&first, "Users"), "{}", f.version);
    };

    schema(dir.path(), &V1.replace("protocol Health", "protocol Status"));
    build(dir.path()).unwrap();
    assert_same(&facts(dir.path()));
    release(dir.path(), &ReleaseRequest::default()).unwrap();
    assert_same(&facts(dir.path()));

    // Its schema's file, and with it the namespace.
    fs::rename(dir.path().join("src/ping.ids"), dir.path().join("src/pong.ids")).unwrap();
    build(dir.path()).unwrap();
    assert_same(&facts(dir.path()));
    release(dir.path(), &ReleaseRequest::default()).unwrap();
    assert_same(&facts(dir.path()));
}

/// Older peers still call a function that changed compatibly, so its number
/// stands for what it did. A break makes it another.
#[test]
fn a_function_is_what_it_was_released_as() {
    let source = |colors: &str, arguments: &str| {
        format!("enum Color {{\n{colors}}}\n\nprotocol Walls {{\n    function paint({arguments});\n}}\n")
    };
    let (two, three) = ("    Red\n    Green\n", "    Red\n    Green\n    Blue\n");
    let dir = package(&source(two, "color: Color"));
    build(dir.path()).unwrap();
    release(dir.path(), &ReleaseRequest::default()).unwrap();
    let first = facts(dir.path());

    // Another color: compatible, though it changes the shape.
    schema(dir.path(), &source(three, "color: Color"));
    build(dir.path()).unwrap();
    let built = facts(dir.path());
    assert_eq!(line(&built, "Walls"), "0.1.0");
    assert_ne!(shape(&built, "Walls"), shape(&first, "Walls"));
    assert_eq!(fidentity(&built, "Walls", "paint"), fidentity(&first, "Walls", "paint"));
    release(dir.path(), &ReleaseRequest::default()).unwrap();
    assert_eq!(fidentity(&facts(dir.path()), "Walls", "paint"), fidentity(&first, "Walls", "paint"));

    schema(dir.path(), &source(three, "color: Color, coats: u32"));
    build(dir.path()).unwrap();
    let second = facts(dir.path());
    assert_eq!(line(&second, "Walls"), "0.2.0");
    assert_ne!(fidentity(&second, "Walls", "paint"), fidentity(&first, "Walls", "paint"));
    assert_eq!(identity(&second, "Walls"), identity(&first, "Walls"), "the same protocol, broken");

    // Released as another version than the build led to, it's what was built.
    let stable = ReleaseRequest { stable: true, ..Default::default() };
    assert_eq!(release(dir.path(), &stable).unwrap().version, "1.0.0");
    assert_eq!(fidentity(&facts(dir.path()), "Walls", "paint"), fidentity(&second, "Walls", "paint"));

    // And so it stays.
    schema(dir.path(), &source(&format!("{three}    Black\n"), "color: Color, coats: u32"));
    build(dir.path()).unwrap();
    let after = facts(dir.path());
    assert_eq!(line(&after, "Walls"), "1.0.0");
    assert_eq!(fidentity(&after, "Walls", "paint"), fidentity(&second, "Walls", "paint"));
}

/// A function's identity is its own, so another's change leaves it. Its place
/// is part of it only where the envelope calls by it.
#[test]
fn position_counts_in_an_identity_only_where_calls_go_by_index() {
    let get = |envelope: &str, source: &str| {
        let dir = package(source);
        config(dir.path(), &format!("wire = {{ envelope = \"{envelope}\" }}\n"));
        build(dir.path()).unwrap();
        fidentity(&facts(dir.path()), "Users", "get")
    };
    let count = "    function count(since: u32) -> u32;\n";
    let before = V1.replace(GET, &format!("{count}{GET}"));
    let after = V1.replace(GET, &format!("{GET}{count}"));
    for envelope in ["comline.call@2", "comline.call@3"] {
        assert_eq!(get(envelope, V1), get(envelope, &after), "{envelope}");
    }
    assert_ne!(get("comline.call@2", V1), get("comline.call@2", &before));
    assert_eq!(get("comline.call@3", V1), get("comline.call@3", &before));
}

/// Peers compare identities whichever core made each, so these never change.
#[test]
fn identities_are_pinned() {
    let dir = package(V1);
    build(dir.path()).unwrap();
    let f = facts(dir.path());
    assert_eq!(f.protocols[0].path, "ping::Users");
    let pinned = [
        // Of the path.
        "916814d5e8a4da28840d35a765e27b80a3e3f5ccc950c643e6c532e76b48cf19",
        "ab0000441d9c8257c7c426c1839fb67155efe65fd3569c7309311ded5061cbed",
        "7d82e39297001f645189489e0584f19524a9f0d104c8430f3d793066752d669d",
    ];
    assert_eq!([identity(&f, "Users"), fidentity(&f, "Users", "get"), fidentity(&f, "Health", "ping")], pinned);

    let throws = PAINT.replace("Color);", "Color) ! Closed;");
    let (f, _) = two_builds(&walls("Red Green", "Wet", PAINT), &walls("Red Green Blue", "Wet", &throws), "");
    let added = f.protocols[0].additions.iter().flat_map(|a| [a.place.clone(), a.added[0].identity.clone()]);
    let pinned = [
        // Of `error 0`, then of `Closed` and what it holds.
        "6a6680d662c441cb048a77f2dcabaf825c0c0bc4ded49bad5aeaf2c9ce525ce4",
        "9822fad6bef7e32cfbfb369123b7d1cc4081c78618f403de208729a2ced0fb27",
        // Of `ping::Color`, then of `Blue`.
        "aafe8b7dd0c872f35ff928ff649af566e39696df9538d0697fc08440aeaad2e2",
        "22613c16bd774baa3b563cf04f4660962ccd4eee5dd6fa221a25035467c9c599",
    ];
    assert_eq!(added.collect::<Vec<_>>(), pinned);
}

// ---------- what a released function's calls gained (core#440) ----------

/// What the functions of the protocol `Walls` carry that they weren't released
/// with: `<path> (<functions>): <number> <name>, ..`.
fn additions(facts: &PackageFacts) -> Vec<String> {
    let p = facts.protocols.iter().find(|p| p.name == "Walls").unwrap();
    let name = |number: &u16| p.functions.iter().find(|f| f.number == *number).unwrap().name.as_str();
    let show = |a: &compat::AdditionFacts| {
        let functions: Vec<_> = a.functions.iter().map(name).collect();
        let added: Vec<_> = a.added.iter().map(|n| format!("{} {}", n.number, n.name)).collect();
        format!("{} ({}): {}", a.path, functions.join(" "), added.join(", "))
    };
    p.additions.iter().map(show).collect()
}

/// The functions of the protocol `Walls` whose calls one end would misread: those
/// of each place where both have one number with another identity. It's how
/// `comline.handshake@2` finds them.
fn misread(a: &PackageFacts, b: &PackageFacts) -> Vec<u16> {
    let places = |facts: &PackageFacts| facts.protocols.iter().find(|p| p.name == "Walls").unwrap().additions.clone();
    let mut functions = vec![];
    for ours in places(a) {
        for theirs in places(b).into_iter().filter(|theirs| theirs.place == ours.place) {
            let other = |n: &compat::AddedFacts| {
                theirs.added.iter().any(|m| m.number == n.number && m.identity != n.identity)
            };
            if ours.added.iter().any(other) {
                functions.extend(ours.functions.iter().chain(&theirs.functions));
            }
        }
    }
    functions.sort();
    functions.dedup();
    functions
}

/// `colors` and `reasons` are the variants of two enums: `Color`, which `paint`
/// takes, and `Reason`, which only the error `Closed` holds.
fn walls(colors: &str, reasons: &str, functions: &str) -> String {
    let variants = |names: &str| names.split(' ').map(|name| format!("    {name}\n")).collect::<String>();
    format!(
        "enum Color {{\n{}}}\n\nenum Reason {{\n{}}}\n\nerror Closed {{\n    message = \"closed\"\n    why: Reason\n}}\n\n\
         error Dry {{\n    message = \"dry\"\n}}\n\nprotocol Walls {{\n{functions}}}\n",
        variants(colors),
        variants(reasons),
    )
}

const PAINT: &str = "    function paint(color: Color);\n    function strip() -> u32;\n";

/// The number is one in both, and so are the line and what the function is.
#[test]
fn two_builds_that_add_different_variants_tell_them_apart() {
    let with = |colors: &str| walls(colors, "Wet", PAINT);
    let (a, b) = two_builds(&with("Red Green"), &with("Red Green Blue"), &with("Red Green Black White"));
    assert_eq!(line(&a, "Walls"), line(&b, "Walls"));
    assert_eq!(fidentity(&a, "Walls", "paint"), fidentity(&b, "Walls", "paint"));
    assert_eq!(additions(&a), ["ping::Color (paint): 2 Blue"]);
    assert_eq!(additions(&b), ["ping::Color (paint): 2 Black, 3 White"]);
    assert_eq!(misread(&a, &b), [0], "`paint`, and not `strip`");

    let (a, b) = two_builds(&with("Red Green"), &with("Red Green Blue"), &with("Red Green Blue White"));
    assert_eq!(misread(&a, &b), [0; 0], "one of them only has more");
}

/// An error travels by its ordinal, and what it holds is part of what it is.
#[test]
fn two_builds_that_add_different_errors_tell_them_apart() {
    let with = |reasons: &str, functions: &str| walls("Red Green", reasons, functions);
    let throws = |error: &str| PAINT.replace("Color);", &format!("Color) ! {error};"));
    let (a, b) = two_builds(&with("Wet", PAINT), &with("Wet", &throws("Closed")), &with("Wet Cold", &throws("Closed")));
    assert_eq!(additions(&a), ["ping::Closed (paint): 0 Closed"]);
    assert_eq!(additions(&b), additions(&a));
    assert_eq!(misread(&a, &b), [0]);

    let (a, b) = two_builds(&with("Wet", PAINT), &with("Wet", &throws("Closed")), &with("Wet", &throws("Dry")));
    assert_eq!(misread(&a, &b), [0; 0], "two errors, which have two ordinals");

    // Two that were declared after the release have one.
    let released = "protocol Walls {\n    function paint();\n}\n";
    let with = |error: &str| {
        format!("error {error} {{\n    message = \"no\"\n}}\n\n{}", released.replace("paint()", &format!("paint() ! {error}")))
    };
    let (a, b) = two_builds(released, &with("Closed"), &with("Frozen"));
    assert_eq!(fidentity(&a, "Walls", "paint"), fidentity(&b, "Walls", "paint"));
    assert_eq!(misread(&a, &b), [0]);
}

/// Each release adds something that older ones still connect with, so nothing
/// two of them have may read as different. What a build of any of them adds is
/// told apart from what each later one has there.
#[test]
fn a_packages_own_versions_never_conflict() {
    let strip = PAINT.replace("u32;", "u32 ! Closed;");
    let fill = format!("{strip}    function fill(color: Color);\n");
    let both = fill.replace("paint(color: Color)", "paint(color: Color) ! Closed");
    let steps = [
        ("ping", "Red Green", "Wet", PAINT),
        ("ping", "Red Green Blue", "Wet", PAINT),
        ("ping", "Red Green Blue", "Wet Cold", strip.as_str()),
        ("ping", "Red Green Blue Black", "Wet Cold Late", &strip),
        ("ping", "Red Green Blue Black", "Wet Cold Late", &fill),
        ("ping", "Red Green Blue Black", "Wet Cold Late", &both),
        // The schema has another name from here on.
        ("walls", "Red Green Blue Black White", "Wet Cold Late", &both),
        ("walls", "Red Green Blue Black White Grey", "Wet Cold Late Dark", &both),
    ];

    let dir = package("");
    let (mut versions, mut forks) = (vec![], vec![]);
    for (step, (file, colors, reasons, functions)) in steps.into_iter().enumerate() {
        let write = |dir: &Path, colors: &str| {
            for entry in fs::read_dir(dir.join("src")).unwrap() {
                fs::remove_file(entry.unwrap().path()).unwrap();
            }
            fs::write(dir.join("src").join(file).with_extension("ids"), walls(colors, reasons, functions)).unwrap();
        };
        write(dir.path(), colors);
        build(dir.path()).unwrap();
        versions.push((step, facts(dir.path())));
        release(dir.path(), &ReleaseRequest::default()).unwrap();
        versions.push((step, facts(dir.path())));

        let fork = another_copy(dir.path());
        write(fork.path(), &format!("{colors} Other"));
        build(fork.path()).unwrap();
        forks.push((step, facts(fork.path())));
    }
    let count = |step: usize| steps[step].1.split(' ').count();
    for (step, version) in &versions {
        assert_eq!(line(version, "Walls"), "0.1.0", "{}", version.version);
        for (_, other) in &versions {
            assert_eq!(misread(version, other), [0; 0], "{} and {}", version.version, other.version);
        }
        for (forked, fork) in &forks {
            let found = misread(version, fork).contains(&0);
            assert_eq!(found, count(*step) > count(*forked), "{} and a build after step {forked}", version.version);
        }
    }

    let last = [
        "walls::Closed (paint strip): 0 Closed",
        "walls::Color (paint fill): 2 Blue, 3 Black, 4 White, 5 Grey",
        // Those since the release that first threw `Closed`.
        "walls::Reason (paint strip): 2 Late, 3 Dark",
    ];
    assert_eq!(additions(&versions.last().unwrap().1), last);
}

/// On a line where an older core missed a break (core#392), a release's calls can
/// reach other enums than today's. None is taken for one of those.
#[test]
fn an_enum_is_never_taken_for_another() {
    use comline_core::package::build::cas::update_ref;

    let with = |fields: &str| {
        format!(
            "enum Kind {{\n    Flat\n    Round\n}}\n\nenum Color {{\n    Red\n    Green\n    Blue\n}}\n\n\
             struct Wall {{\n{fields}    kind: Kind\n}}\n\nprotocol Walls {{\n    function paint(wall: Wall);\n}}\n"
        )
    };
    let dir = package(&with(""));
    build(dir.path()).unwrap();
    release(dir.path(), &ReleaseRequest::default()).unwrap();
    schema(dir.path(), &with("    color: Color\n"));
    build(dir.path()).unwrap();
    assert_eq!(line(&facts(dir.path()), "Walls"), "0.2.0");

    let store = ObjectStore::new(dir.path());
    let head = read_ref(dir.path(), REF_HEAD_MAIN_FILENAME).unwrap();
    let mut commit = Commit::from_bytes(&store.read(&head).unwrap()).unwrap();
    let tree = Tree::from_bytes(&store.read(&commit.tree).unwrap()).unwrap();
    let mut history = compat::read_history(&store, &tree).unwrap().unwrap();
    history.protocols[0].line = "0.1.0".to_string();
    let tree = compat::with_facts(&store, &tree, &history).unwrap();
    commit.tree = store.write(&tree.to_bytes().unwrap()).unwrap();
    let head = store.write(&commit.to_bytes().unwrap()).unwrap();
    update_ref(dir.path(), REF_HEAD_MAIN_FILENAME, &head).unwrap();

    let all = ["ping::Color (paint): 0 Red, 1 Green, 2 Blue", "ping::Kind (paint): 0 Flat, 1 Round"];
    assert_eq!(additions(&facts(dir.path())), all);
}

/// A break makes the functions others, which cover all they carry.
#[test]
fn nothing_is_added_to_a_function_no_release_had() {
    let with = |colors: &str, functions: &str| walls(colors, "Wet", functions);
    let dir = package(&with("Red Green", PAINT));
    build(dir.path()).unwrap();
    assert_eq!(additions(&facts(dir.path())), [""; 0]);
    release(dir.path(), &ReleaseRequest::default()).unwrap();

    let fill = format!("{PAINT}    function fill(color: Color);\n");
    schema(dir.path(), &with("Red Green Blue", &fill));
    build(dir.path()).unwrap();
    assert_eq!(additions(&facts(dir.path())), ["ping::Color (paint): 2 Blue"]);

    schema(dir.path(), &with("Red Green Blue", &fill.replace("paint(color: Color)", "paint(color: Color, coats: u32)")));
    build(dir.path()).unwrap();
    let f = facts(dir.path());
    assert_eq!((line(&f, "Walls").as_str(), additions(&f)), ("0.2.0", vec![]));
}

/// Only what travels by a number is listed.
#[test]
fn a_variant_is_listed_only_where_its_position_travels() {
    let under = |format: &str| {
        let dir = package(&walls("Red Green", "Wet", PAINT));
        config(dir.path(), &format!("wire = {{ format = \"{format}\" }}\n"));
        build(dir.path()).unwrap();
        release(dir.path(), &ReleaseRequest::default()).unwrap();
        schema(dir.path(), &walls("Red Green Blue", "Wet", &PAINT.replace("Color);", "Color) ! Closed;")));
        build(dir.path()).unwrap();
        let f = facts(dir.path());
        assert_eq!(line(&f, "Walls"), "0.1.0", "{format}");
        additions(&f)
    };
    let (closed, color) = ("ping::Closed (paint): 0 Closed", "ping::Color (paint): 2 Blue");
    assert_eq!(under("comline.packed@1"), [closed, color]);
    for by_name in ["json@1", "msgpack@1"] {
        assert_eq!(under(by_name), [closed], "{by_name}");
    }
}

/// A dependency's enum gains variants when the dependency does.
#[cfg(feature = "deps")]
#[test]
fn a_dependencys_variants_are_listed_too() {
    let dir = package("protocol Walls {\n    function paint(color: colors::api::Color);\n}\n");
    config(dir.path(), "dependencies = {\n    colors = { path = \"colors\" }\n}\n");
    fs::create_dir_all(dir.path().join("colors/src")).unwrap();
    let write = |path: &str, text: &str| fs::write(dir.path().join("colors").join(path), text).unwrap();
    write("config.idp", "congregation colors\nspecification_version = 1\n");
    write("src/api.ids", "enum Color {\n    Red\n}\n");
    build(dir.path()).unwrap();
    release(dir.path(), &ReleaseRequest::default()).unwrap();
    write("src/api.ids", "enum Color {\n    Red\n    Green\n}\n");
    build(dir.path()).unwrap();
    assert_eq!(additions(&facts(dir.path())), ["colors::api::Color (paint): 1 Green"]);
}

/// A history as stored before numbers: no `number`, `retired` or `numbered`.
#[derive(serde_derive::Serialize)]
struct OldHistory {
    protocols: Vec<OldProtocol>,
}
#[derive(serde_derive::Serialize)]
struct OldProtocol {
    path: String,
    line: String,
    functions: Vec<OldFunction>,
}
#[derive(serde_derive::Serialize)]
struct OldFunction {
    name: String,
    since: String,
}

#[test]
fn a_version_stored_without_numbers_gets_them_computed_when_read() {
    use comline_core::package::build::cas::objects::{Blob, EntryMode};
    use comline_core::package::build::cas::storage::to_cbor;
    use comline_core::package::build::cas::update_ref;

    let dir = package(V1);
    build(dir.path()).unwrap();
    let as_built = facts(dir.path());
    let store = ObjectStore::new(dir.path());
    let hash = read_ref(dir.path(), REF_HEAD_MAIN_FILENAME).unwrap();
    let mut commit = Commit::from_bytes(&store.read(&hash).unwrap()).unwrap();
    let tree = Tree::from_bytes(&store.read(&commit.tree).unwrap()).unwrap();
    let stored = compat::read_history(&store, &tree).unwrap().unwrap();
    assert!(stored.numbered);

    // The same commit, its facts as an older core stored them.
    let old = OldHistory {
        protocols: stored
            .protocols
            .iter()
            .map(|p| OldProtocol {
                path: p.path.clone(),
                line: p.line.clone(),
                functions: p.functions.iter().map(|f| OldFunction { name: f.name.clone(), since: f.since.clone() }).collect(),
            })
            .collect(),
    };
    let blob = store.write(&Blob::new(to_cbor(&old).unwrap()).to_bytes().unwrap()).unwrap();
    let mut old_tree = compat::without_facts(&tree);
    old_tree.add_entry(EntryMode::Blob, compat::FACTS_ENTRY.to_string(), blob);
    commit.tree = store.write(&old_tree.to_bytes().unwrap()).unwrap();
    let old_hash = store.write(&commit.to_bytes().unwrap()).unwrap();
    update_ref(dir.path(), REF_HEAD_MAIN_FILENAME, &old_hash).unwrap();

    let read = compat::read_history(&store, &old_tree).unwrap().unwrap();
    assert!(!read.numbered);
    assert_eq!(compat::history_of_commit(&store, &old_hash).unwrap(), stored);
    let f = facts(dir.path());
    assert_eq!((number(&f, "Users"), number(&f, "Health")), (0, 1));
    assert_eq!(f, as_built);

    // A build after it numbers against it.
    schema(dir.path(), &format!("{V1}\nprotocol Admin {{\n    function reset();\n}}\n"));
    build(dir.path()).unwrap();
    assert_eq!(number(&facts(dir.path()), "Admin"), 2);
}

/// Makes the last build one an older core stored. Before core#391 the copy of an
/// error, in the schema that throws it, named its field's type as the schema
/// that declares the error does: `written`, where it is `path` now.
fn stored_by_an_older_core(dir: &Path, path: &str, written: &str) {
    use comline_core::package::build::cas::storage::Hash;
    use comline_core::package::build::cas::update_ref;
    use comline_core::schema::ir::frozen::cas::blob::{build_tree_from_schema, load_schema_from_tree};
    use comline_core::schema::ir::frozen::types::TypeRef;
    use comline_core::schema::ir::frozen::unit::FrozenUnit;

    let store = ObjectStore::new(dir);
    let read_tree = |hash: &Hash| Tree::from_bytes(&store.read(hash).unwrap()).unwrap();
    let head = read_ref(dir, REF_HEAD_MAIN_FILENAME).unwrap();
    let mut commit = Commit::from_bytes(&store.read(&head).unwrap()).unwrap();
    let mut tree = read_tree(&commit.tree);
    let mut copies = 0;
    for entry in tree.entries.iter_mut().filter(|entry| entry.name.starts_with("schema_")) {
        let mut units = load_schema_from_tree(&store, &read_tree(&entry.hash)).unwrap();
        for unit in &mut units {
            if !matches!(unit, FrozenUnit::Error(unit_items::Error { imported_from: Some(_), .. })) {
                continue;
            }
            copies += 1;
            unit.for_each_type_mut(&mut |ty| {
                *ty = ty.map_named(&mut |name| {
                    assert_eq!(name, path);
                    Some(TypeRef::Named(written.to_string()))
                });
            });
        }
        let units = build_tree_from_schema(&units, &store).unwrap();
        entry.hash = store.write(&units.to_bytes().unwrap()).unwrap();
    }
    assert_eq!(copies, 1);
    commit.tree = store.write(&tree.to_bytes().unwrap()).unwrap();
    update_ref(dir, REF_HEAD_MAIN_FILENAME, &store.write(&commit.to_bytes().unwrap()).unwrap()).unwrap();
}

/// `Data` can be nothing in the schema that throws the error.
#[test]
fn a_thrown_error_an_older_core_stored_is_read_in_its_own_schema() {
    let common = "struct Data {\n    id: u64\n}\n\nerror Failed {\n    message = \"failed\"\n    data: Data\n}\n";
    let dir = package("protocol Users {\n    function get(id: u64) -> u64 ! package::common::Failed;\n}\n");
    fs::write(dir.path().join("src/common.ids"), common).unwrap();
    build(dir.path()).unwrap();
    release(dir.path(), &ReleaseRequest::default()).unwrap();
    let released = facts(dir.path());
    stored_by_an_older_core(dir.path(), "common::Data", "Data");

    assert_eq!(shape(&facts(dir.path()), "Users"), shape(&released, "Users"));
    // And a build on top of it finds nothing changed.
    let built = build(dir.path()).unwrap();
    assert_eq!(built.release_bump, VersionBump::None, "{:?}", built.schema_changes);
    assert_eq!(line(&facts(dir.path()), "Users"), "0.1.0");
}

/// An error travels by its number in the schema that throws it, whatever else
/// the schema that declares it has.
#[test]
fn a_thrown_error_has_the_number_it_is_thrown_by() {
    let shape_after = |other: &str| {
        let dir = package("protocol Users {\n    function get(id: u64) -> u64 ! package::common::Failed;\n}\n");
        let common = format!("{other}error Failed {{\n    message = \"failed\"\n}}\n");
        fs::write(dir.path().join("src/common.ids"), common).unwrap();
        build(dir.path()).unwrap();
        shape(&facts(dir.path()), "Users")
    };
    assert_eq!(shape_after("error Other {\n    message = \"other\"\n}\n\n"), shape_after(""));
}

/// A dependency's schemas can be named like its package. `rules::words` in the
/// copy of its error is the package's `words` then too, not `rules::words`
/// within it.
#[cfg(feature = "deps")]
#[test]
fn a_thrown_error_of_a_dependency_is_read_in_its_own_schema() {
    let built = |folder: &str| {
        let dir = package("protocol Users {\n    function get(id: u64) -> u64 ! rules::api::Failed;\n}\n");
        config(dir.path(), "dependencies = {\n    rules = { path = \"rules\" }\n}\n");
        let rules = dir.path().join("rules");
        fs::create_dir_all(rules.join("src").join(folder)).unwrap();
        let write = |path: &str, text: &str| fs::write(rules.join(path), text).unwrap();
        write("config.idp", "congregation rules\nspecification_version = 1\n");
        write("src/words.ids", "type Word = char[max 8]\n");
        write(&format!("src/{folder}/words.ids"), "type Word = u64\n");
        write("src/api.ids", "use package::words\n\nerror Failed {\n    message = \"failed\"\n    word: words::Word\n}\n");
        build(dir.path()).unwrap();
        dir
    };
    let expected = shape(&facts(built("other").path()), "Users");
    let named = built("rules");
    assert_eq!(shape(&facts(named.path()), "Users"), expected);
    stored_by_an_older_core(named.path(), "rules::words::Word", "words::Word");
    assert_eq!(shape(&facts(named.path()), "Users"), expected);
}

// ---------- `comline.handshake@2`'s parameters ----------

/// A package with `handshake = <written>`, whose protocol says why where it
/// gives something up.
fn handshake_config(dir: &Path, written: &str) {
    fs::write(
        dir.join("config.idp"),
        format!("congregation test\nid = \"{ID}\"\nspecification_version = 1\nwire = {{ handshake = {written} }}\nsettings = {{ annotations = {{ unverified = {{ allowed = true }} }} }}\n"),
    )
    .unwrap();
}

const MARKED: &str = "@unverified = \"rolling out\"\nprotocol P {\n    function f();\n}\n";
const UNMARKED: &str = "protocol P {\n    function f();\n}\n";

fn handshake_facts(written: &str) -> compat::WireEntryFacts {
    let dir = package(MARKED);
    handshake_config(dir.path(), written);
    build(dir.path()).unwrap();
    facts(dir.path()).wire_entries.into_iter().find(|e| e.kind == "handshake").unwrap()
}

#[test]
fn only_a_changed_exchange_moves_the_handshakes_parameter_hash() {
    let plain = handshake_facts("\"comline.handshake@2\"");
    assert!(plain.params.is_empty());

    // A default written out hashes as leaving it out.
    for written in [
        "{ name = \"comline.handshake@2\" }",
        "{ name = \"comline.handshake@2\" exchange = \"offer\" }",
        "{ name = \"comline.handshake@2\" scope = \"protocol\" newer_consumer = \"degrade\" same_version_differs = \"refuse\" exchange = \"offer\" }",
    ] {
        assert_eq!(handshake_facts(written), plain, "{written}");
    }
    // A policy isn't in it.
    for written in [
        "{ name = \"comline.handshake@2\" scope = \"package\" }",
        "{ name = \"comline.handshake@2\" newer_consumer = \"refuse\" }",
        "{ name = \"comline.handshake@2\" same_version_differs = \"warn\" }",
    ] {
        assert_eq!(handshake_facts(written).param_hash, plain.param_hash, "{written}");
    }
    // `exchange` is.
    let symmetric = handshake_facts("{ name = \"comline.handshake@2\" exchange = \"symmetric\" }");
    assert_ne!(symmetric.param_hash, plain.param_hash);
    assert_eq!(symmetric.params.get("exchange").map(String::as_str), Some("symmetric"));
    assert_eq!(symmetric, compat::wire_facts("handshake", "comline.handshake@2", symmetric.params.clone()));
    // A policy written with it still isn't in it.
    let both = handshake_facts("{ name = \"comline.handshake@2\" exchange = \"symmetric\" scope = \"package\" }");
    assert_eq!(both.param_hash, symmetric.param_hash);
}

/// Where the comparison says that an envelope didn't change, a peer from before
/// has the hash that `comline.handshake@2` compares; and only there.
#[test]
fn an_envelope_that_compares_equal_hashes_equal() {
    let write = |dir: &Path, envelope: &str| {
        schema(dir, &format!("@envelope = {envelope}\n{UNMARKED}"));
        build(dir).unwrap()
    };
    let hash = |dir: &Path| facts(dir).wire_entries.into_iter().find(|e| e.kind == "envelope").unwrap().param_hash;
    let forms = [
        ("jsonrpc", "\"jsonrpc\""),
        ("jsonrpc", "{ name = \"json-rpc\" }"),
        ("jsonrpc", "{ method_names = \"bare\", name = \"jsonrpc\" }"),
        ("jsonrpc, qualified", "{ name = \"jsonrpc\", method_names = qualified }"),
        ("comline.call@3", "\"comline.call@3\""),
    ];
    for (old_means, old) in forms {
        for (new_means, new) in forms.into_iter().filter(|(_, new)| *new != old) {
            let dir = package(UNMARKED);
            let allowed = "settings = { annotations = { envelope = { allowed = true } } }\n";
            fs::write(dir.path().join("config.idp"), format!("congregation test\nspecification_version = 1\n{allowed}")).unwrap();
            write(dir.path(), old);
            release(dir.path(), &ReleaseRequest::default()).unwrap();
            let before = hash(dir.path());
            let bump = write(dir.path(), new).release_bump;
            assert_eq!(bump == VersionBump::None, old_means == new_means, "{old} to {new}: {bump:?}");
            assert_eq!(hash(dir.path()) == before, old_means == new_means, "{old} to {new}");
        }
    }
}

/// A built version of `from`, released, then `to`: its bump and line.
fn step(from: (&str, &str), to: (&str, &str)) -> (VersionBump, String, PackageFacts, PackageFacts) {
    let dir = package(from.1);
    handshake_config(dir.path(), from.0);
    build(dir.path()).unwrap();
    release(dir.path(), &ReleaseRequest::default()).unwrap();
    let before = facts(dir.path());
    handshake_config(dir.path(), to.0);
    schema(dir.path(), to.1);
    let built = build(dir.path()).unwrap();
    let after = facts(dir.path());
    assert_reproducible(dir.path());
    (built.release_bump, line(&after, "P"), before, after)
}

#[test]
fn changing_exchange_is_a_wire_break_and_moves_the_line() {
    let (bump, line, before, after) =
        step(("\"comline.handshake@2\"", UNMARKED), ("{ name = \"comline.handshake@2\" exchange = \"symmetric\" }", UNMARKED));
    assert_eq!(bump, VersionBump::Major);
    assert_eq!(line, "0.2.0");
    assert_ne!(shape(&before, "P"), shape(&after, "P"));
}

#[test]
fn a_stricter_or_neutral_policy_is_a_patch_and_moves_no_line() {
    for (from, to) in [
        ("\"comline.handshake@2\"", "{ name = \"comline.handshake@2\" scope = \"package\" }"),
        ("\"comline.handshake@2\"", "{ name = \"comline.handshake@2\" newer_consumer = \"refuse\" }"),
        ("{ name = \"comline.handshake@2\" newer_consumer = \"refuse\" }", "\"comline.handshake@2\""),
    ] {
        let (bump, line, before, after) = step((from, UNMARKED), (to, UNMARKED));
        assert_eq!(bump, VersionBump::Patch, "{from} -> {to}");
        assert_eq!(line, "0.1.0", "{from} -> {to}");
        assert_eq!(shape(&before, "P"), shape(&after, "P"), "{from} -> {to}");
    }
    // Back from `warn`: the guarantee returns, and that's a patch too.
    let warn = "{ name = \"comline.handshake@2\" same_version_differs = \"warn\" }";
    let (bump, line, ..) = step((warn, MARKED), ("\"comline.handshake@2\"", MARKED));
    assert_eq!(bump, VersionBump::Patch);
    assert_eq!(line, "0.1.0");
}

/// `warn` needs `@unverified` to build at all; marked, it's major, as giving up
/// any guarantee is, but no wire change, so peers on the line stay.
#[test]
fn giving_up_version_honesty_is_major_and_moves_no_line() {
    let warn = "{ name = \"comline.handshake@2\" same_version_differs = \"warn\" }";
    let (bump, line, before, after) = step(("\"comline.handshake@2\"", MARKED), (warn, MARKED));
    assert_eq!(bump, VersionBump::Major);
    assert_eq!(line, "0.1.0");
    assert_eq!(shape(&before, "P"), shape(&after, "P"));
}

#[test]
fn writing_a_default_out_changes_nothing() {
    let (bump, line, before, after) =
        step(("\"comline.handshake@2\"", UNMARKED), ("{ name = \"comline.handshake@2\" exchange = \"offer\" scope = \"protocol\" }", UNMARKED));
    assert_eq!(bump, VersionBump::None);
    assert_eq!(line, "0.1.0");
    assert_eq!(shape(&before, "P"), shape(&after, "P"));
}

/// What the step that flips core's defaults reads old versions from: what
/// was in effect is stored, whoever chose it.
#[test]
fn the_stored_history_records_the_effective_wire() {
    use comline_core::schema::idl::annotations::{DEFAULT_FORMAT, DEFAULT_ENVELOPE, DEFAULT_HANDSHAKE};

    let stored = |dir: &Path, protocol: &str| {
        let store = ObjectStore::new(dir);
        let commit = Commit::from_bytes(&store.read(&read_ref(dir, REF_HEAD_MAIN_FILENAME).unwrap()).unwrap()).unwrap();
        let tree = Tree::from_bytes(&store.read(&commit.tree).unwrap()).unwrap();
        let history = compat::read_history(&store, &tree).unwrap().unwrap();
        let protocol = history.protocols.iter().find(|p| p.path.ends_with(protocol)).unwrap();
        protocol.wire_entries.iter().map(|e| (e.kind.clone(), e.name.clone())).collect::<Vec<_>>()
    };
    let named = |format: &str, envelope: &str, handshake: &str| {
        vec![
            ("format".to_string(), format.to_string()),
            ("envelope".to_string(), envelope.to_string()),
            ("handshake".to_string(), handshake.to_string()),
        ]
    };

    // The implicit default: nothing in the IR says which, the facts do.
    let dir = package(V1);
    build(dir.path()).unwrap();
    assert_eq!(stored(dir.path(), "Users"), named(DEFAULT_FORMAT, DEFAULT_ENVELOPE, DEFAULT_HANDSHAKE));

    // And kept at a release, whatever the defaults are later.
    release(dir.path(), &ReleaseRequest::default()).unwrap();
    assert_eq!(stored(dir.path(), "Users"), named(DEFAULT_FORMAT, DEFAULT_ENVELOPE, DEFAULT_HANDSHAKE));

    // A package's choice and a protocol's own, per protocol.
    let dir = package("@handshake = \"comline.handshake@1\"\nprotocol Own {\n    function f();\n}\n\nprotocol P {\n    function f();\n}\n");
    config(dir.path(), "wire = { envelope = \"jsonrpc\" handshake = \"comline.handshake@2\" }\n");
    build(dir.path()).unwrap();
    assert_eq!(stored(dir.path(), "Own"), named("json@1", "jsonrpc@1", "comline.handshake@1"));
    assert_eq!(stored(dir.path(), "P"), named("json@1", "jsonrpc@1", "comline.handshake@2"));

    // Writing the default envelope out changes nothing; any other envelope
    // keeps `comline.handshake@1`, which needs no connection.
    let dir = package(V1);
    config(dir.path(), "wire = { envelope = \"comline.call@3\" }\n");
    build(dir.path()).unwrap();
    assert_eq!(stored(dir.path(), "Users"), named(DEFAULT_FORMAT, "comline.call@3", DEFAULT_HANDSHAKE));
    let dir = package(V1);
    config(dir.path(), "wire = { envelope = \"comline.call@2\" }\n");
    build(dir.path()).unwrap();
    assert_eq!(stored(dir.path(), "Users"), named(DEFAULT_FORMAT, "comline.call@2", "comline.handshake@1"));
}

/// What's read back is what's recorded, not what today's defaults would say.
#[test]
fn the_facts_read_the_recorded_wire() {
    use comline_core::package::build::cas::objects::{Blob, EntryMode};
    use comline_core::package::build::cas::storage::to_cbor;
    use comline_core::package::build::cas::update_ref;

    let dir = package(V1);
    build(dir.path()).unwrap();
    let store = ObjectStore::new(dir.path());
    let hash = read_ref(dir.path(), REF_HEAD_MAIN_FILENAME).unwrap();
    let mut commit = Commit::from_bytes(&store.read(&hash).unwrap()).unwrap();
    let tree = Tree::from_bytes(&store.read(&commit.tree).unwrap()).unwrap();
    let mut history = compat::read_history(&store, &tree).unwrap().unwrap();
    for p in &mut history.protocols {
        for e in &mut p.wire_entries {
            if e.kind == "handshake" {
                *e = compat::wire_facts("handshake", "an-older-default", Default::default());
            }
        }
    }
    let blob = store.write(&Blob::new(to_cbor(&history).unwrap()).to_bytes().unwrap()).unwrap();
    let mut changed = compat::without_facts(&tree);
    changed.add_entry(EntryMode::Blob, compat::FACTS_ENTRY.to_string(), blob);
    commit.tree = store.write(&changed.to_bytes().unwrap()).unwrap();
    let new_hash = store.write(&commit.to_bytes().unwrap()).unwrap();
    update_ref(dir.path(), REF_HEAD_MAIN_FILENAME, &new_hash).unwrap();

    let read = facts(dir.path());
    assert!(read.wire_entries.iter().any(|e| e.kind == "handshake" && e.name == "an-older-default"), "{:?}", read.wire_entries);
}

// ---------- core's defaults moving to `comline.call@3` and `comline.handshake@2` ----------

const OLD_DEFAULTS: &str = "wire = { envelope = \"comline.call@2\" handshake = \"comline.handshake@1\" }\n";

/// A package built and released before core's defaults moved, taking them:
/// built here stating them, then its head rewritten as an older core stored
/// it, with no `wire` or `handshake` in its config and no wire entries in its
/// facts. Its schema IR is the same either way, since neither is frozen in.
fn released_before_the_flip() -> TempDir {
    use comline_core::package::build::cas::objects::{Blob, EntryMode};
    use comline_core::package::build::cas::storage::to_cbor;
    use comline_core::package::build::cas::update_ref;
    use comline_core::package::config::ir::frozen::cas::blob::{read_config, write_config};
    use comline_core::package::config::ir::frozen::FrozenUnit as ConfigUnit;

    let dir = package(V1);
    config(dir.path(), OLD_DEFAULTS);
    build(dir.path()).unwrap();
    release(dir.path(), &ReleaseRequest::default()).unwrap();

    let store = ObjectStore::new(dir.path());
    let hash = read_ref(dir.path(), REF_HEAD_MAIN_FILENAME).unwrap();
    let mut commit = Commit::from_bytes(&store.read(&hash).unwrap()).unwrap();
    let tree = Tree::from_bytes(&store.read(&commit.tree).unwrap()).unwrap();
    let mut history = compat::read_history(&store, &tree).unwrap().unwrap();
    for p in &mut history.protocols {
        p.wire_entries.clear();
    }
    let config_entry = tree.entries.iter().find(|e| e.name == "config").unwrap();
    let stored_config: Vec<ConfigUnit> = read_config(&store, &config_entry.hash)
        .unwrap()
        .into_iter()
        .filter(|u| !matches!(u, ConfigUnit::Wire { .. } | ConfigUnit::Handshake(_)))
        .collect();
    let mut old = compat::without_facts(&tree);
    old.entries.retain(|e| e.name != "config");
    old.add_entry(EntryMode::Blob, "config".to_string(), write_config(&stored_config, &store).unwrap());
    let facts_blob = store.write(&Blob::new(to_cbor(&history).unwrap()).to_bytes().unwrap()).unwrap();
    old.add_entry(EntryMode::Blob, compat::FACTS_ENTRY.to_string(), facts_blob);
    commit.tree = store.write(&old.to_bytes().unwrap()).unwrap();
    update_ref(dir.path(), REF_HEAD_MAIN_FILENAME, &store.write(&commit.to_bytes().unwrap()).unwrap()).unwrap();
    // And its config.idp as it was: stating neither.
    config(dir.path(), "");
    dir
}

fn wire_of(facts: &PackageFacts) -> Vec<(String, String)> {
    facts.wire_entries.iter().map(|e| (e.kind.clone(), e.name.clone())).collect()
}

/// A version that recorded no wire entries reads under the defaults it was
/// built with, and the package's next release takes a breaking bump (a
/// minor one in 0.x), the wire change reported per protocol.
#[test]
fn a_release_before_the_flip_reads_as_built_and_the_next_one_breaks() {
    use comline_core::schema::ir::diff::BreakingChange;

    let dir = released_before_the_flip();
    let old = facts(dir.path());
    assert_eq!(old.version, "0.1.0");
    assert_eq!(
        wire_of(&old),
        [("format", "comline.packed@1"), ("envelope", "comline.call@2"), ("handshake", "comline.handshake@1")]
            .map(|(k, n)| (k.to_string(), n.to_string()))
    );

    // Rebuilt under today's defaults, as written.
    let built = build(dir.path()).unwrap();
    assert_eq!(built.release_bump, VersionBump::Major);
    let changes = built.schema_changes.expect("the wire changed");
    for (protocol, key) in [("Users", "envelope"), ("Users", "handshake"), ("Health", "envelope"), ("Health", "handshake")] {
        assert!(
            changes.breaking_changes.iter().any(|c| matches!(c,
                BreakingChange::ChangedWireAnnotation { target, key: k, .. } if target.contains(protocol) && k == key)),
            "{protocol} {key}: {changes:?}"
        );
    }
    let new = facts(dir.path());
    assert_eq!(new.version, "0.2.0-dev.1");
    assert_eq!(
        wire_of(&new),
        [("format", "comline.packed@1"), ("envelope", "comline.call@3"), ("handshake", "comline.handshake@2")]
            .map(|(k, n)| (k.to_string(), n.to_string()))
    );
    for protocol in ["Users", "Health"] {
        assert_eq!(line(&new, protocol), "0.2.0");
        assert_ne!(shape(&old, protocol), shape(&new, protocol));
        // Numbers were assigned before; they don't move.
        assert_eq!(number(&old, protocol), number(&new, protocol));
    }
    let released = release(dir.path(), &ReleaseRequest::default()).unwrap();
    assert_eq!(released.version, "0.2.0");
}

/// Stating the old defaults keeps the old wire: no wire change, no line
/// moves, the same shape.
#[test]
fn stating_the_old_defaults_keeps_the_wire() {
    let dir = released_before_the_flip();
    let old = facts(dir.path());
    config(dir.path(), OLD_DEFAULTS);
    let built = build(dir.path()).unwrap();
    assert!(built.release_bump <= VersionBump::Patch, "{:?}", built.release_bump);
    assert!(built.schema_changes.is_none(), "{:?}", built.schema_changes);
    let new = facts(dir.path());
    assert_eq!(wire_of(&new), wire_of(&old));
    for protocol in ["Users", "Health"] {
        assert_eq!(line(&new, protocol), "0.1.0");
        assert_eq!(shape(&old, protocol), shape(&new, protocol));
    }
}

/// A package stating its wire sees nothing of the flip: its IR and
/// its facts are what they were.
#[test]
fn a_package_stating_its_wire_sees_no_change() {
    let dir = package(V1);
    config(dir.path(), OLD_DEFAULTS);
    build(dir.path()).unwrap();
    let f = facts(dir.path());
    assert_eq!(
        wire_of(&f),
        [("format", "comline.packed@1"), ("envelope", "comline.call@2"), ("handshake", "comline.handshake@1")]
            .map(|(k, n)| (k.to_string(), n.to_string()))
    );
    // Its schema IR has neither frozen in: what a package taking the old
    // defaults had.
    let context = comline_core::package::build::compile_package(dir.path()).unwrap();
    for schema in &context.schema_contexts {
        let schema = schema.borrow();
        let frozen = schema.frozen_schema.borrow();
        for unit in frozen.as_ref().unwrap() {
            if let comline_core::schema::ir::frozen::unit::FrozenUnit::Protocol(unit_items::Protocol { parameters, .. }) = unit {
                assert!(parameters.is_empty(), "{parameters:?}");
            }
        }
    }
}

// ---------- what a name leads to ----------

/// Two schemas with the same names, for different things.
const ONE: &str = "struct User {\n    id: u64\n}\n\nerror Failed {\n    message = \"failed\"\n    code: u32\n}\n";
const OTHER: &str = "struct User {\n    id: char[max 8]\n}\n\nerror Failed {\n    message = \"failed\"\n    code: u64\n}\n";

/// A package with the schemas `sources`, by name.
fn package_of(sources: &[(&str, &str)]) -> TempDir {
    let dir = package("");
    fs::remove_file(dir.path().join("src/ping.ids")).unwrap();
    schemas(dir.path(), sources);
    dir
}

fn schemas(dir: &Path, sources: &[(&str, &str)]) {
    for (name, source) in sources {
        fs::write(dir.join("src").join(name).with_extension("ids"), source).unwrap();
    }
}

/// A schema with the `use`s `uses`, whose protocol `Users` answers with `user`.
fn users(uses: &str, user: &str) -> String {
    format!("{uses}\n\nprotocol Users {{\n    function get(id: u64) -> {user};\n}}\n")
}

#[test]
fn a_line_moves_when_a_name_leads_elsewhere_and_not_when_it_is_written_another_way() {
    // The line when `api` is released as `before` and then built as `after`.
    let line_after = |before: &str, after: &str| {
        let dir = package_of(&[("one", ONE), ("other", OTHER), ("api", before)]);
        build(dir.path()).unwrap();
        release(dir.path(), &ReleaseRequest::default()).unwrap();
        schemas(dir.path(), &[("api", after)]);
        build(dir.path()).unwrap();
        assert_reproducible(dir.path());
        line(&facts(dir.path()), "Users")
    };
    // What the protocol writes stays, and is something else.
    for (uses, user) in [
        ("use package::one::User", "User"),
        ("use package::one::User as Person", "Person"),
        ("use package::one as people", "people::User"),
        ("use package::one::*", "User"),
        ("use package::one::Failed", "u64 ! Failed"),
        ("use package::one::Failed as Late", "u64 ! Late"),
    ] {
        let before = users(uses, user);
        let after = before.replace("package::one", "package::other");
        assert_eq!(line_after(&before, &after), "0.2.0", "{uses}");
    }

    // And the other way around.
    let bare = users("use package::one::User", "User");
    for (uses, user) in [
        ("", "package::one::User"),
        ("use package::one", "one::User"),
        ("use package::one::User as Person", "Person"),
    ] {
        assert_eq!(line_after(&bare, &users(uses, user)), "0.1.0", "{uses}");
    }
}

#[test]
fn the_shape_hash_is_of_what_the_names_lead_to() {
    let shape_of = |uses: &str, user: &str| {
        let dir = package_of(&[("one", ONE), ("other", OTHER), ("api", &users(uses, user))]);
        build(dir.path()).unwrap();
        shape(&facts(dir.path()), "Users")
    };
    let one = shape_of("use package::one::User", "User");
    let other = shape_of("use package::other::User", "User");
    assert_ne!(one, other);
    // A `use` before it that has a `User` too doesn't bring that one in.
    for uses in [
        "use package::one\nuse package::other::User",
        "use package::one::*\nuse package::other::User",
        "use package::other::User\nuse package::one",
    ] {
        assert_eq!(shape_of(uses, "User"), other, "{uses}");
    }
}

// ---------- the working tree's facts, for `comline generation` ----------

fn working(dir: &Path) -> PackageFacts {
    let context = comline_core::package::build::compile_package(dir).unwrap();
    compat::facts_of_working_tree(dir, &context).unwrap()
}

/// What files the store holds, to see nothing was written.
fn stored_files(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut found = vec![];
    let mut stack = vec![dir.join(".comline")];
    while let Some(d) = stack.pop() {
        let Ok(entries) = fs::read_dir(&d) else { continue };
        for e in entries.flatten() {
            if e.path().is_dir() {
                stack.push(e.path());
            } else {
                found.push(e.path());
            }
        }
    }
    found.sort();
    found
}

#[test]
fn a_package_never_built_has_a_first_builds_facts() {
    let dir = package(V1);
    let f = working(dir.path());
    assert!(!dir.path().join(".comline").exists(), "nothing written");
    build(dir.path()).unwrap();
    assert_eq!(f, facts(dir.path()));
}

#[test]
fn an_unchanged_tree_has_its_builds_facts() {
    let dir = package(V1);
    build(dir.path()).unwrap();
    release(dir.path(), &ReleaseRequest::default()).unwrap();
    assert_eq!(working(dir.path()), facts(dir.path()));
}

/// Numbered as the next build would number it: against the last release
/// and every number retired, without writing anything.
#[test]
fn a_changed_tree_is_numbered_as_its_next_build_would_be() {
    let dir = package(V1);
    build(dir.path()).unwrap();
    release(dir.path(), &ReleaseRequest::default()).unwrap();
    // Health retired (number 1), then Admin added: it can't get 1.
    schema(dir.path(), "struct User {\n    id: u64\n}\n\nprotocol Users {\n    function get(id: u64) -> User;\n}\n");
    build(dir.path()).unwrap();
    schema(dir.path(), "struct User {\n    id: u64\n}\n\nprotocol Users {\n    function get(id: u64) -> User;\n    function list() -> u32;\n}\n\nprotocol Admin {\n    function reset();\n}\n");

    let head = read_ref(dir.path(), REF_HEAD_MAIN_FILENAME).unwrap();
    let before = stored_files(dir.path());
    let f = working(dir.path());
    assert_eq!(stored_files(dir.path()), before, "nothing written");
    assert_eq!(read_ref(dir.path(), REF_HEAD_MAIN_FILENAME).unwrap(), head);

    build(dir.path()).unwrap();
    let built = facts(dir.path());
    assert_eq!(f, built);
    assert_eq!(number(&f, "Admin"), 2);
    assert_eq!(fnumber(&f, "Users", "list"), 1);
}

// ---------- connection sets (core#300) ----------

/// A package whose own wire has this `format`, with these `connections`.
fn sets(dir: &Path, format: &str, connections: &str) {
    let wire = format!("wire = {{ format = \"{format}\" envelope = \"comline.call@3\" handshake = \"comline.handshake@2\" }}\n");
    config(dir, &format!("{wire}{connections}"));
}

/// `source` with every protocol in the sets `names`.
fn in_sets(source: &str, names: &str) -> String {
    source.replace("protocol ", &format!("@connection = [{names}]\nprotocol "))
}

fn set<'a>(facts: &'a PackageFacts, name: &str) -> &'a compat::ConnectionSetFacts {
    facts.connection_sets.iter().find(|s| s.name == name).unwrap()
}

/// The facts of a set as if they were a package's.
fn as_package(facts: &PackageFacts, name: &str) -> PackageFacts {
    let set = set(facts, name).clone();
    PackageFacts { protocols: set.protocols, wire_entries: set.wire_entries, connection_sets: vec![], ..facts.clone() }
}

/// A package on the wire `format`, released with the source `released` and then
/// changed to `now`: the facts of the release, and of the working tree.
fn released_then(format: &str, connections: &str, released: &str, now: &str) -> (PackageFacts, PackageFacts) {
    let dir = package(released);
    sets(dir.path(), format, connections);
    build(dir.path()).unwrap();
    release(dir.path(), &ReleaseRequest::default()).unwrap();
    let first = working(dir.path());
    schema(dir.path(), now);
    (first, working(dir.path()))
}

const JSON: &str = "json@1";
const PACKED: &str = "comline.packed@1";
const OWN_PACKED: &str = "connections = { admin = { wire = { format = \"comline.packed@1\" } } }\n";
const OWN_JSON: &str = "connections = { admin = { wire = { format = \"json@1\" } } }\n";

#[test]
fn a_set_without_a_wire_of_its_own_has_the_packages_facts() {
    let source = V1.replace("protocol Users", "@connection = [public, admin]\nprotocol Users");
    let source = source.replace("protocol Health", "@connection = public\nprotocol Health");
    let (_, f) = released_then(PACKED, "", &source, &source.replace("ping()", "ping(at: u64)"));
    let names: Vec<_> = f.connection_sets.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["admin", "public"]);
    assert_eq!(set(&f, "public").protocols, f.protocols);
    assert_eq!(set(&f, "admin").protocols, f.protocols[..1], "only `Users` is in it");
    assert_eq!(set(&f, "public").wire_entries, f.wire_entries);
    assert_eq!(set(&f, "admin").wire_entries, f.wire_entries);
}

#[test]
fn a_package_without_sets_says_nothing_of_them() {
    let dir = package(V1);
    let f = working(dir.path());
    assert!(f.connection_sets.is_empty());
    assert!(!serde_json::to_string(&f).unwrap().contains("connection_sets"));
}

/// A build doesn't store its sets, so they're the working tree's, also where it
/// is what was built.
#[test]
fn only_a_compiled_package_says_its_sets() {
    let dir = package(&in_sets(V1, "admin"));
    sets(dir.path(), JSON, OWN_PACKED);
    let first = working(dir.path());
    build(dir.path()).unwrap();
    assert!(facts(dir.path()).connection_sets.is_empty());
    assert_eq!(working(dir.path()), first);
    assert_eq!(PackageFacts { connection_sets: vec![], ..first.clone() }, facts(dir.path()));

    let context = comline_core::package::build::compile_package(dir.path()).unwrap();
    let without_history = compat::facts_of_context(&context, "0.1.0");
    assert_eq!(without_history.connection_sets, first.connection_sets);
}

/// The hashes on a set's wire are those a package on that wire has: a peer
/// that has the same calls under it agrees.
#[test]
fn a_sets_own_wire_gives_the_hashes_of_a_package_on_it() {
    let more = walls("Red Green Blue", "Wet", &PAINT.replace("Color);", "Color) ! Closed;"));
    for (released, now) in [(V1.to_string(), V1.to_string()), (walls("Red Green", "Wet", PAINT), more)] {
        let (released, now) = (in_sets(&released, "admin"), in_sets(&now, "admin"));
        let (first, then) = released_then(PACKED, OWN_JSON, &released, &now);
        let (first_alone, then_alone) = released_then(JSON, "", &released, &now);
        for (own, alone) in [(first, first_alone), (then, then_alone)] {
            assert_eq!(as_package(&own, "admin"), PackageFacts { connection_sets: vec![], ..alone });
            let (package, admin) = (&own.protocols[0], &set(&own, "admin").protocols[0]);
            assert_ne!(package.shape_hash, admin.shape_hash);
            assert_eq!((&package.line, package.number, &package.identity), (&admin.line, admin.number, &admin.identity));
        }
    }
}

/// Variants go by name in JSON, so one more is listed on the package's wire
/// only, and the function is still the released one on both.
#[test]
fn a_set_lists_what_its_own_format_numbers() {
    let with = |colors: &str| in_sets(&walls(colors, "Wet", PAINT), "admin");
    let (first, then) = released_then(PACKED, OWN_JSON, &with("Red Green"), &with("Red Green Blue"));
    assert_eq!(additions(&then), ["ping::Color (paint): 2 Blue"]);
    let (first, then) = (as_package(&first, "admin"), as_package(&then, "admin"));
    assert_eq!(additions(&then), [""; 0]);
    assert_eq!(line(&then, "Walls"), "0.1.0");
    assert_eq!(fidentity(&then, "Walls", "paint"), fidentity(&first, "Walls", "paint"));
}

/// What JSON tolerates and packed doesn't leaves the line where it was, so on
/// the set's wire the line can't say that a function is the released one.
#[test]
fn a_change_that_breaks_only_a_sets_wire_makes_its_functions_others() {
    let field = V1.replace("    id: u64\n", "    id: u64\n    optional name: string\n");
    let reordered = walls("Green Red", "Wet", PAINT);
    for (released, now, protocol, changed, same) in [
        (V1.to_string(), field, "Users", "get", None),
        (walls("Red Green", "Wet", PAINT), reordered, "Walls", "paint", Some("strip")),
    ] {
        let (released, now) = (in_sets(&released, "admin"), in_sets(&now, "admin"));
        let (first, then) = released_then(JSON, OWN_PACKED, &released, &now);
        assert_eq!(line(&then, protocol), "0.1.0", "JSON tolerates it");
        assert_eq!(fidentity(&then, protocol, changed), fidentity(&first, protocol, changed));

        let (first, then) = (as_package(&first, "admin"), as_package(&then, "admin"));
        assert_eq!(line(&then, protocol), "0.1.0");
        assert_ne!(fidentity(&then, protocol, changed), fidentity(&first, protocol, changed), "misread in packed");
        if let Some(same) = same {
            assert_eq!(fidentity(&then, protocol, same), fidentity(&first, protocol, same));
        }
        // On packed as the package's wire, it's a break.
        let (_, alone) = released_then(PACKED, "", &released, &now);
        assert_eq!(line(&alone, protocol), "0.2.0");
    }
}

#[test]
fn a_renamed_protocol_is_the_released_one_in_a_set() {
    let source = in_sets(V1, "admin");
    for (format, connections) in [(PACKED, OWN_JSON), (JSON, OWN_PACKED)] {
        let (first, then) =
            released_then(format, connections, &source, &source.replace("protocol Health", "protocol Status"));
        let (first, then) = (as_package(&first, "admin"), as_package(&then, "admin"));
        assert_eq!(identity(&then, "Status"), identity(&first, "Health"));
        assert_eq!(fidentity(&then, "Status", "ping"), fidentity(&first, "Health", "ping"));
    }
}

/// A policy is each end's own: it's in no hash. The set's own envelope and
/// handshake are its wire entries whatever the package's are.
#[test]
fn a_sets_wire_entries_are_its_own() {
    let dir = package(&in_sets(V1, "admin"));
    let own = "connections = { admin = { wire = { envelope = \"comline.call@3\" handshake = \"comline.handshake@2\" } } }\n";
    config(dir.path(), &format!("wire = {{ envelope = \"comline.call@2\" handshake = \"comline.handshake@1\" }}\n{own}"));
    let f = working(dir.path());
    let names = |entries: &[compat::WireEntryFacts]| {
        entries.iter().map(|e| (e.kind.clone(), e.name.clone())).collect::<Vec<_>>()
    };
    assert_ne!(names(&f.wire_entries), names(&set(&f, "admin").wire_entries));
    for (kind, name) in [("envelope", "comline.call@3"), ("handshake", "comline.handshake@2")] {
        assert!(names(&set(&f, "admin").wire_entries).contains(&(kind.to_string(), name.to_string())));
    }
    assert_eq!(set(&f, "admin").wire_entries.len(), 3);
}
