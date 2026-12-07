//! Workspace crate dependency contracts.

/// A crate, the filesystem crates it may build on, and the Clapham crates it may build on.
type Policy = (
    &'static str,
    &'static [&'static str],
    &'static [&'static str],
);

/// Dependency policies for the filesystem crates.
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

/// Every direct dependency of each released crate, by name and kind.
#[test]
fn workspace_crates_respect_their_dependency_boundaries() -> Result<(), Box<dyn std::error::Error>>
{
    let output = std::process::Command::new("cargo")
        .args(["metadata", "--no-deps", "--format-version", "1", "--locked"])
        .current_dir(clerkenwell_release::workspace())
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let metadata: serde_json::Value = serde_json::from_slice(&output.stdout)?;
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
        if !name.starts_with("clerkenwell-fs-")
            && package["manifest_path"].as_str().is_some_and(|path| {
                std::path::Path::new(path)
                    .parent()
                    .and_then(std::path::Path::parent)
                    .and_then(std::path::Path::file_name)
                    == Some(std::ffi::OsStr::new("crates"))
            })
        {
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
        if name.starts_with("clerkenwell-fs-")
            && !policies.clone().any(|(known, ..)| *known == name)
        {
            errors.push(format!("{name} has no dependency policy in the workspace"));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("\n").into())
    }
}
