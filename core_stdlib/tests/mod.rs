use std::path::{Path, PathBuf};

use comline_core_stdlib::{OFFICIAL, STD};

/// `STD` lists every schema of `packages/std/src` and of `packages/std/config` — a new
/// file can't be left out of the embedded std by forgetting to list it.
#[test]
fn every_std_schema_is_embedded() {
    let std = Path::new(env!("CARGO_MANIFEST_DIR")).join("packages/std");
    let paths = |(namespace, _): (Vec<String>, _)| namespace[1..].join("/");
    let folders: [(_, Vec<String>); 2] =
        [("src", STD.schemas().map(paths).collect()), ("config", STD.config_schemas().map(paths).collect())];

    for (folder, mut embedded) in folders {
        let root = std.join(folder);
        let mut on_disk = Vec::new();
        collect(&root, &root, &mut on_disk);
        on_disk.sort();

        embedded.sort();
        assert_eq!(embedded, on_disk, "{folder}");
    }
}

#[test]
fn a_schema_is_named_from_its_package() {
    let named: Vec<String> = STD.schemas().chain(STD.config_schemas()).map(|(name, _)| name.join("::")).collect();
    assert_eq!(named, ["std::http", "std::validators", "std::config", "std::publish"]);
}

fn collect(root: &Path, dir: &Path, found: &mut Vec<String>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path: PathBuf = entry.unwrap().path();
        if path.is_dir() {
            collect(root, &path, found);
        } else if path.extension().is_some_and(|e| e == "ids") {
            let relative = path.strip_prefix(root).unwrap().with_extension("");
            found.push(relative.to_string_lossy().replace('\\', "/"));
        }
    }
}

/// `OFFICIAL` lists every profile of `packages/comline/profiles`.
#[test]
fn every_official_profile_is_embedded() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("packages/comline/profiles");
    let mut on_disk: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| format!("profiles/{}", e.unwrap().file_name().to_string_lossy()))
        .collect();
    on_disk.sort();

    let mut embedded: Vec<String> =
        OFFICIAL.profiles.iter().map(|(path, _)| path.to_string()).collect();
    embedded.sort();
    assert_eq!(embedded, on_disk);
}
