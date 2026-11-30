# Using a Clerkenwell release

Each release is a `vX.Y.Z` tag and a GitHub release; [`CHANGELOG.md`](../CHANGELOG.md)
describes each one.

| Need | How |
|---|---|
| An npm package | the tarball attached to the release: `npm install https://github.com/thirtytwobits/clerkenwell/releases/download/vX.Y.Z/clerkenwell-client-X.Y.Z.tgz`; for the React binding, `clerkenwell-react-X.Y.Z.tgz` in the same install |
| The generator | `cargo install clerkenwell-codegen --git https://github.com/thirtytwobits/clerkenwell --tag vX.Y.Z --locked` |
| Conformance | `clerkenwell-conformance` as a crate, with `tsx` and the client installed in the npm project it runs in |
| A checkout instead of a release | a Cargo `[patch]` with a path, and `npm link` to a package built with `npm run build` |

When upgrading from Walthamstow 0.15.0, set every `walthamstow-*` dependency to the same
Clerkenwell Git URL and tag as the `clerkenwell-*` dependencies. Update and commit the consumer lockfile.

<!-- newsletter:begin consuming · maintained in thirtytwobits/london -->

## Taking a release

Clerkenwell publishes nothing to crates.io. Take its crates from a release tag:

```toml
[dependencies]
CRATE = { git = "https://github.com/thirtytwobits/clerkenwell", tag = "vX.Y.Z" }
```

Cargo treats each tag as a separate source, so take every Clerkenwell crate from the
same tag, and commit `Cargo.lock`. The libraries need Rust 1.95 or later.

`SHA256SUMS` lists the files attached to a release. Check a download with
`sha256sum --check --ignore-missing SHA256SUMS`.

[`london.toml`](https://github.com/thirtytwobits/london/blob/main/london.toml) names the release
of each piece that the London Project's examples build against.

<!-- newsletter:end consuming -->
