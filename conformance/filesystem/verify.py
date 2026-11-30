"""Check a tagged or local consumer against files written by both releases."""

import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import tomllib

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
CLERKENWELL = "https://github.com/thirtytwobits/clerkenwell"
WALTHAMSTOW = "https://github.com/thirtytwobits/walthamstow"
PACKAGES = {
    "clerkenwell-example-notes": "examples/notes",
    "clerkenwell-store": "crates/clerkenwell-store",
    "walthamstow-kernel": "crates/walthamstow-kernel",
    "walthamstow-logs": "crates/walthamstow-logs",
    "walthamstow-ops": "crates/walthamstow-ops",
    "walthamstow-upgrades": "crates/walthamstow-upgrades",
}


def build(directory, target, *, baseline=False, tag=None):
    directory.mkdir()
    (directory / "src").mkdir()
    shutil.copy(HERE / "main.rs", directory / "src")
    manifest = ['[package]', 'name = "filesystem-consumer"', 'version = "0.1.0"',
                'edition = "2021"', 'rust-version = "1.95"', '[workspace]', 'resolver = "2"',
                '[dependencies]', 'serde_json = "1"']
    for name, path in PACKAGES.items():
        if baseline:
            repo, version = ((WALTHAMSTOW, "v0.15.0") if name.startswith("walthamstow-")
                             else (CLERKENWELL, "v0.18.0"))
            source = f'git = "{repo}", tag = "{version}"'
        elif tag:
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
                   if p["name"].startswith(("clerkenwell-", "walthamstow-"))}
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
        old = build(work / "previous", target, baseline=True)
        subprocess.run([old, "seed", work / "legacy"], check=True)
        current = build(work / "combined", target, tag=tag)
        subprocess.run([current, "seed", work / "fresh"], check=True)
        for workspace in (work / "legacy", work / "fresh"):
            for stage in ("recover", "verify"):
                subprocess.run([current, stage, workspace], check=True)


if __name__ == "__main__":
    main()
