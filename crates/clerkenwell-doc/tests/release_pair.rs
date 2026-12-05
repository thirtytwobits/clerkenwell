//! The Rust and npm Loro releases the workspace builds against are the pair
//! `loro-release.json` approves, and a crate that builds with Loro resolves that release
//! without the workspace lockfile.

use std::path::{Path, PathBuf};

use serde_json::Value;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read(path: &str) -> String {
    std::fs::read_to_string(root().join(path)).unwrap_or_else(|error| panic!("{path}: {error}"))
}

fn json(path: &str) -> Value {
    serde_json::from_str(&read(path)).unwrap_or_else(|error| panic!("{path}: {error}"))
}

fn toml(path: &str) -> toml::Table {
    read(path)
        .parse()
        .unwrap_or_else(|error| panic!("{path}: {error}"))
}

const CRATES_IO: &str = "registry+https://github.com/rust-lang/crates.io-index";

fn release() -> Value {
    let release = json("loro-release.json");
    assert_eq!(
        release["source"]["kind"], "registry",
        "this pair comes from crates.io and npm"
    );
    release
}

fn pinned_version(dependency: &toml::Value) -> Option<&str> {
    match dependency {
        toml::Value::String(version) => Some(version),
        toml::Value::Table(table) => table.get("version")?.as_str(),
        _ => None,
    }
}

fn member_manifests() -> Vec<String> {
    let mut manifests = Vec::new();
    for group in ["crates", "examples", "tools"] {
        for entry in std::fs::read_dir(root().join(group)).expect(group) {
            let manifest = format!(
                "{group}/{}/Cargo.toml",
                entry.expect(group).file_name().to_string_lossy()
            );
            if root().join(&manifest).is_file() {
                manifests.push(manifest);
            }
        }
    }
    manifests
}

#[test]
fn the_manifest_pins_each_approved_crate_without_a_patch() {
    let release = release();
    let crates = release["rust"]["crates"]
        .as_object()
        .expect("approved crates");
    let manifest = toml("Cargo.toml");
    let dependencies = manifest["workspace"]["dependencies"]
        .as_table()
        .expect("workspace dependencies");
    for (name, approved) in crates {
        let version = approved["version"].as_str().expect("approved version");
        assert_eq!(
            dependencies.get(name).and_then(pinned_version),
            Some(format!("={version}").as_str()),
            "{name}"
        );
    }
    for name in dependencies.keys() {
        if name.starts_with("loro") {
            assert!(
                crates.contains_key(name),
                "{name} is not an approved Loro crate"
            );
        }
    }
    assert!(
        !manifest.contains_key("patch"),
        "a dependent workspace needs no patch to build these crates"
    );
}

#[test]
fn each_crate_that_builds_with_loro_pins_every_approved_crate() {
    let release = release();
    let crates = release["rust"]["crates"]
        .as_object()
        .expect("approved crates");
    for path in member_manifests() {
        let manifest = toml(&path);
        let Some(dependencies) = manifest.get("dependencies").and_then(|d| d.as_table()) else {
            continue;
        };
        if !dependencies.contains_key("loro") {
            continue;
        }
        for name in crates.keys() {
            assert_eq!(
                dependencies
                    .get(name)
                    .and_then(|dependency| dependency.get("workspace"))
                    .and_then(toml::Value::as_bool),
                Some(true),
                "{path} takes {name} from the workspace pin"
            );
        }
    }
}

#[test]
fn the_lockfile_resolves_exactly_the_approved_crates_from_crates_io() {
    let release = release();
    let lock = toml("Cargo.lock");
    let packages = lock["package"].as_array().expect("lock packages");
    let crates = release["rust"]["crates"]
        .as_object()
        .expect("approved crates");
    for (name, approved) in crates {
        let matching = packages
            .iter()
            .filter(|package| package["name"].as_str() == Some(name))
            .collect::<Vec<_>>();
        assert_eq!(matching.len(), 1, "one {name} in Cargo.lock");
        let package = matching[0];
        assert_eq!(
            package["version"].as_str(),
            approved["version"].as_str(),
            "{name}"
        );
        assert_eq!(package["source"].as_str(), Some(CRATES_IO), "{name}");
        assert_eq!(
            package["checksum"].as_str(),
            approved["checksum"].as_str(),
            "{name}"
        );
    }
    for package in packages {
        let name = package["name"].as_str().expect("package name");
        if name.starts_with("loro") {
            assert!(
                crates.contains_key(name),
                "{name} is not an approved Loro crate"
            );
        }
    }
}

#[test]
fn the_typescript_client_installs_the_approved_npm_package() {
    let release = release();
    let npm = &release["npm"];
    let version = npm["version"].as_str().expect("npm version");
    let manifest = json("clients/typescript/client/package.json");
    assert_eq!(manifest["dependencies"]["loro-crdt"], npm["version"]);
    let lock = json("package-lock.json");
    let installed = lock["packages"]
        .as_object()
        .expect("lock packages")
        .iter()
        .filter(|(path, _)| path.ends_with("node_modules/loro-crdt"))
        .collect::<Vec<_>>();
    assert_eq!(installed.len(), 1, "one loro-crdt in package-lock.json");
    let (_, package) = installed[0];
    assert_eq!(package["version"], npm["version"]);
    assert_eq!(
        package["resolved"].as_str(),
        Some(format!("https://registry.npmjs.org/loro-crdt/-/loro-crdt-{version}.tgz").as_str())
    );
    assert_eq!(package["integrity"], npm["integrity"]);
}
