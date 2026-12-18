//! Workspace crate dependency contracts.

/// A library under `crates/` and the Clerkenwell and Clapham crates it may build on. A library
/// builds on a crate below it in the stack, never on one beside or above it.
type Policy = (&'static str, &'static [&'static str]);

/// The dependency policy of every library under `crates/`.
const LIBRARIES: &[Policy] = &[
    ("clerkenwell-events", &[]),
    ("clerkenwell-schema", &["clerkenwell-events"]),
    (
        "clerkenwell-doc",
        &["clerkenwell-events", "clerkenwell-schema"],
    ),
    (
        "clerkenwell-store",
        &[
            "clerkenwell-doc",
            "clerkenwell-events",
            "clerkenwell-schema",
        ],
    ),
    (
        "clerkenwell-sqlite",
        &["clerkenwell-events", "clerkenwell-store"],
    ),
    (
        "clerkenwell-session",
        &[
            "clerkenwell-events",
            "clerkenwell-schema",
            "clerkenwell-store",
        ],
    ),
    (
        "clerkenwell-rpc",
        &[
            "clerkenwell-events",
            "clerkenwell-session",
            "clerkenwell-store",
        ],
    ),
    (
        "clerkenwell-axum",
        &[
            "clerkenwell-events",
            "clerkenwell-rpc",
            "clerkenwell-session",
        ],
    ),
    (
        "clerkenwell-tauri",
        &[
            "clerkenwell-events",
            "clerkenwell-rpc",
            "clerkenwell-session",
        ],
    ),
    (
        "clerkenwell-operations",
        &[
            "clerkenwell-events",
            "clerkenwell-rpc",
            "clerkenwell-schema",
            "clerkenwell-session",
            "clerkenwell-store",
        ],
    ),
    (
        "clerkenwell-clapham",
        &[
            "clapham",
            "clerkenwell-operations",
            "clerkenwell-rpc",
            "clerkenwell-session",
        ],
    ),
    ("clerkenwell-codegen", &["clerkenwell-schema"]),
    ("clerkenwell-notebook", &["clerkenwell-schema"]),
    (
        "clerkenwell-conformance",
        &["clerkenwell-doc", "clerkenwell-schema"],
    ),
];

/// Crate families a library never builds on: the products and frameworks above it.
const FORBIDDEN_PREFIXES: &[&str] = &["primrose-", "battersea-"];

/// `cargo metadata` for the workspace, without its dependencies.
fn metadata() -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    let output = std::process::Command::new("cargo")
        .args(["metadata", "--no-deps", "--format-version", "1", "--locked"])
        .current_dir(clerkenwell_release::workspace())
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

/// Whether `package` is a library under `crates/`.
fn is_library(package: &serde_json::Value) -> bool {
    package["manifest_path"].as_str().is_some_and(|path| {
        std::path::Path::new(path)
            .parent()
            .and_then(std::path::Path::parent)
            .and_then(std::path::Path::file_name)
            == Some(std::ffi::OsStr::new("crates"))
    })
}

/// Each library builds, as a normal dependency, only on the Clerkenwell and Clapham crates its
/// policy names, and every library has a policy.
#[test]
fn libraries_build_only_on_the_crates_their_policies_name() -> Result<(), Box<dyn std::error::Error>>
{
    let metadata = metadata()?;
    let packages = metadata["packages"].as_array().ok_or("No packages")?;
    let mut errors = Vec::new();
    for package in packages.iter().filter(|package| is_library(package)) {
        let name = package["name"].as_str().ok_or("Missing package name")?;
        let Some((_, allowed)) = LIBRARIES.iter().find(|(known, _)| *known == name) else {
            errors.push(format!("{name} has no dependency policy"));
            continue;
        };
        for dependency in package["dependencies"]
            .as_array()
            .ok_or("No dependencies")?
        {
            // A dependency without a kind is a normal one, which a consumer builds.
            if !dependency["kind"].is_null() {
                continue;
            }
            let other = dependency["name"]
                .as_str()
                .ok_or("Missing dependency name")?;
            if FORBIDDEN_PREFIXES
                .iter()
                .any(|prefix| other.starts_with(prefix))
            {
                errors.push(format!("{name} must not build on {other}"));
            } else if (other.starts_with("clerkenwell-") || other.starts_with("clapham"))
                && !allowed.contains(&other)
            {
                errors.push(format!("{name} may not build on {other}"));
            }
        }
    }
    for (name, _) in LIBRARIES {
        if !packages
            .iter()
            .any(|package| package["name"] == *name && is_library(package))
        {
            errors.push(format!(
                "{name} has a policy and is not a library under crates/"
            ));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("\n").into())
    }
}
