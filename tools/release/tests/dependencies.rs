//! Workspace crate dependency contracts.

/// A crate, the filesystem crates it may build on, and the Clapham crates it may build on.
type Policy = (
    &'static str,
    &'static [&'static str],
    &'static [&'static str],
);

/// Dependency policies for the filesystem crates, and for the crates that build on their ports.
const CRATES: &[Policy] = &[
    ("clerkenwell-fs-kernel", &[], &[]),
    ("clerkenwell-fs-logs", &["clerkenwell-fs-kernel"], &[]),
    ("clerkenwell-fs-workspace", &["clerkenwell-fs-kernel"], &[]),
    ("clerkenwell-fs-upgrades", &["clerkenwell-fs-kernel"], &[]),
    (
        "clerkenwell-fs-ops",
        &[
            "clerkenwell-fs-kernel",
            "clerkenwell-fs-workspace",
            "clerkenwell-fs-upgrades",
        ],
        &["clapham"],
    ),
    (
        "clerkenwell-portable",
        &["clerkenwell-fs-kernel", "clerkenwell-fs-logs"],
        &[],
    ),
    (
        "clerkenwell-sqlite",
        &["clerkenwell-fs-kernel", "clerkenwell-fs-logs"],
        &[],
    ),
];

/// Dependency policies for the filesystem examples.
const EXAMPLES: &[Policy] = &[(
    "clerkenwell-example-fs-ops",
    &["clerkenwell-fs-kernel", "clerkenwell-fs-ops"],
    &[
        "clapham",
        "clapham-cli",
        "clapham-conformance",
        "clapham-mcp-server",
    ],
)];

/// Crate families a filesystem crate never builds on: the products and frameworks above it.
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

/// Every direct dependency of each released crate, by name and kind.
#[test]
fn workspace_crates_respect_their_dependency_boundaries() -> Result<(), Box<dyn std::error::Error>>
{
    let metadata = metadata()?;
    let packages = metadata["packages"].as_array().ok_or("No packages")?;
    let mut errors = Vec::new();
    let policies = CRATES.iter().chain(EXAMPLES);
    for (name, allowed, clapham) in policies.clone() {
        let package = packages
            .iter()
            .find(|package| package["name"] == *name)
            .ok_or_else(|| format!("{name} is not a workspace package"))?;
        for dependency in package["dependencies"].as_array().into_iter().flatten() {
            let dependency = dependency["name"].as_str().unwrap_or_default();
            if FORBIDDEN_PREFIXES
                .iter()
                .any(|prefix| dependency.starts_with(prefix))
            {
                errors.push(format!("{name} must not build on {dependency}"));
            } else if (dependency.starts_with("clerkenwell-fs-") && !allowed.contains(&dependency))
                || (dependency.starts_with("clapham") && !clapham.contains(&dependency))
            {
                errors.push(format!("{name} may not build on {dependency}"));
            }
        }
    }
    for package in packages {
        let name = package["name"].as_str().unwrap_or_default();
        let governed = policies.clone().any(|(known, ..)| *known == name);
        if !governed && is_library(package) {
            if !name.starts_with("clerkenwell-") {
                errors.push(format!("{name} must use the clerkenwell- crate prefix"));
            }
            for dependency in package["dependencies"]
                .as_array()
                .ok_or("No dependencies")?
            {
                let other = dependency["name"]
                    .as_str()
                    .ok_or("Missing dependency name")?;
                if other.starts_with("clerkenwell-fs-") {
                    errors.push(format!("{name} may not build on {other}"));
                }
            }
        }
        if name.starts_with("clerkenwell-fs-") && !governed {
            errors.push(format!("{name} has no dependency policy in the workspace"));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("\n").into())
    }
}

/// A library takes `clerkenwell-axum` without the WebSocket server. Cargo gives a build every
/// feature any of its crates asks for, so a library that asked for the server would build it into
/// each of its consumers. A library's tests may ask for the server: no consumer builds them.
#[test]
fn libraries_leave_the_websocket_server_to_their_consumers(
) -> Result<(), Box<dyn std::error::Error>> {
    let metadata = metadata()?;
    let packages = metadata["packages"].as_array().ok_or("No packages")?;
    let mut errors = Vec::new();
    for package in packages.iter().filter(|package| is_library(package)) {
        let name = package["name"].as_str().ok_or("Missing package name")?;
        for dependency in package["dependencies"]
            .as_array()
            .ok_or("No dependencies")?
        {
            // A dependency without a kind is a normal one, which a consumer builds.
            if dependency["name"] != "clerkenwell-axum" || !dependency["kind"].is_null() {
                continue;
            }
            let features = dependency["features"].as_array().ok_or("No features")?;
            if dependency["uses_default_features"] != false
                || features.iter().any(|feature| feature == "websocket")
            {
                errors.push(format!(
                    "{name} must take clerkenwell-axum without its WebSocket server"
                ));
            }
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("\n").into())
    }
}
