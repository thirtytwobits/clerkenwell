"""Check a tagged or local consumer against a released workspace and a fresh workspace."""

import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import tarfile
import tempfile
import tomllib

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
CLERKENWELL = "https://github.com/thirtytwobits/clerkenwell"
PACKAGES = {
    "clerkenwell-example-notes": "examples/notes",
    "clerkenwell-store": "crates/clerkenwell-store",
    "clerkenwell-fs-kernel": "crates/clerkenwell-fs-kernel",
    "clerkenwell-fs-logs": "crates/clerkenwell-fs-logs",
    "clerkenwell-fs-ops": "crates/clerkenwell-fs-ops",
    "clerkenwell-fs-upgrades": "crates/clerkenwell-fs-upgrades",
}


def build(directory, target, *, tag=None):
    directory.mkdir()
    (directory / "src").mkdir()
    shutil.copy(HERE / "main.rs", directory / "src")
    manifest = ['[package]', 'name = "filesystem-consumer"', 'version = "0.1.0"',
                'edition = "2021"', 'rust-version = "1.95"', '[workspace]', 'resolver = "2"',
                '[dependencies]', 'serde_json = "1"']
    for name, path in PACKAGES.items():
        if tag:
            source = f'git = "{CLERKENWELL}", tag = {json.dumps(tag)}'
        else:
            source = f'path = {json.dumps(str(ROOT / path))}'
        manifest.append(f"{name} = {{ {source} }}")
    (directory / "Cargo.toml").write_text("\n".join(manifest) + "\n", encoding="utf-8")
    # Resolve as a consumer at the project's minimum supported Rust version.
    env = {**os.environ, "CARGO_RESOLVER_INCOMPATIBLE_RUST_VERSIONS": "fallback"}
    subprocess.run(["cargo", "build", "--target-dir", target], cwd=directory, env=env, check=True)
    if tag:
        lock = tomllib.loads((directory / "Cargo.lock").read_text(encoding="utf-8"))
        sources = {p.get("source", "") for p in lock["package"]
                   if p["name"].startswith("clerkenwell-")}
        if len(sources) != 1 or not sources.pop().startswith(f"git+{CLERKENWELL}?tag={tag}#"):
            raise ValueError(f"The consumer must resolve all workspace crates from {tag}.")
    return target / "debug" / ("filesystem-consumer.exe" if os.name == "nt" else "filesystem-consumer")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--tag", help="Clerkenwell release to check (default: this checkout)")
    tag = parser.parse_args().tag
    with tempfile.TemporaryDirectory() as temporary:
        work = Path(temporary)
        target = Path(os.environ.get("CARGO_TARGET_DIR", work / "target")).resolve()
        # Seeded by main.rs with the released storage (50aaf93c) and store (731ca332).
        with tarfile.open(HERE / "workspace-v0.15.0.tar.gz") as fixture:
            fixture.extractall(work / "previous", filter="data")
        current = build(work / "consumer", target, tag=tag)
        subprocess.run([current, "seed", work / "fresh"], check=True)
        for workspace in (work / "previous", work / "fresh"):
            for stage in ("recover", "verify"):
                subprocess.run([current, stage, workspace], check=True)


if __name__ == "__main__":
    main()
