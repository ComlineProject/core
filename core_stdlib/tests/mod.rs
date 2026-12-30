use std::path::{Path, PathBuf};

/// `SCHEMAS` lists every schema of `packages/std/src`, and `CONFIG_SCHEMAS` every one
/// of `packages/std/config` — a new file can't be left out of the embedded std by
/// forgetting to list it.
#[test]
fn every_std_schema_is_embedded() {
    let std = Path::new(env!("CARGO_MANIFEST_DIR")).join("packages/std");
    let folders = [("src", comline_core_stdlib::SCHEMAS), ("config", comline_core_stdlib::CONFIG_SCHEMAS)];

    for (folder, listed) in folders {
        let root = std.join(folder);
        let mut on_disk = Vec::new();
        collect(&root, &root, &mut on_disk);
        on_disk.sort();

        let mut embedded: Vec<String> = listed.iter().map(|(path, _)| path.to_string()).collect();
        embedded.sort();
        assert_eq!(embedded, on_disk, "{folder}");
    }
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

/// `OFFICIAL_PROFILES` lists every profile of `packages/comline/profiles`.
#[test]
fn every_official_profile_is_embedded() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("packages/comline/profiles");
    let mut on_disk: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| format!("profiles/{}", e.unwrap().file_name().to_string_lossy()))
        .collect();
    on_disk.sort();

    let mut embedded: Vec<String> =
        comline_core_stdlib::OFFICIAL_PROFILES.iter().map(|(path, _)| path.to_string()).collect();
    embedded.sort();
    assert_eq!(embedded, on_disk);
}
