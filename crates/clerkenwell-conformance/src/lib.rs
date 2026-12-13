//! Cross-language conformance for one definition's collaborative entities.
//!
//! A [`Conformance`] run takes a definition's generated Rust plans, its
//! generated TypeScript plans and its collaboration fixture corpus. It drives
//! `clerkenwell-doc` replicas in this process and `@clerkenwell/client/replica`
//! replicas in a Node bridge, and requires every exchange to leave both
//! languages holding the same history and materialising the same document,
//! which is the wire document a replica holds of what was written.
//!
//! The bridge runs in an npm project in which Node resolves `tsx` and
//! `@clerkenwell/client` at this crate's version, and drives that installed
//! client.

mod bridge;
mod corpus;
mod documents;

use std::path::{Path, PathBuf};

use clerkenwell_doc::{
    conflicting_field_paths, CollaborationReplica, CollaborationReplicaError, TextAffinity,
    TextPlace,
};
use clerkenwell_schema::{ActorKind, GeneratedCollaborationEntitySpec};
use serde_json::{json, Value};

use bridge::{Bridge, TypeScriptReplica};
use corpus::{Corpus, EntityFixture};
use documents::{held_document, root_trees, text_targets, with_reserved_identities};

/// The revision every materialisation is read at.
const REVISION: &str = "replica:conformance";

/// The peer a Rust replica seeded from a fixture writes under.
const RUST_PEER: u64 = 1;

/// The peer Rust prepares text consumption under.
const RUST_PREPARING_PEER: u64 = 2;

const WRITER_KINDS: [ActorKind; 4] = [
    ActorKind::Human,
    ActorKind::Agent,
    ActorKind::Service,
    ActorKind::System,
];

/// One definition's generated bindings.
#[derive(Debug, Clone)]
pub struct Bindings {
    /// The generated Rust collaboration plans.
    pub plans: &'static [GeneratedCollaborationEntitySpec],
    /// The generated TypeScript model module, which exports `COLLABORATION_PLANS`.
    pub typescript_plans: PathBuf,
    /// The generated collaboration fixture corpus.
    pub collaboration_fixtures: PathBuf,
}

/// This Clerkenwell checkout, whose npm workspace runs the bridge in
/// Clerkenwell's own tests.
#[cfg(feature = "testing")]
pub fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("the Clerkenwell workspace")
}

/// A Rust replica and a TypeScript replica holding the same seeded history.
struct Pair<'a> {
    rust: CollaborationReplica,
    typescript: TypeScriptReplica<'a>,
    /// The frontier both replicas were seeded at.
    frontier: String,
    /// The seeded history.
    seeded: String,
}

/// A conformance run over one definition's bindings.
pub struct Conformance {
    plans: &'static [GeneratedCollaborationEntitySpec],
    corpus: Corpus,
    bridge: Bridge,
}

fn plan(
    plans: &'static [GeneratedCollaborationEntitySpec],
    entity: &str,
) -> &'static GeneratedCollaborationEntitySpec {
    plans
        .iter()
        .find(|plan| plan.name == entity)
        .unwrap_or_else(|| panic!("the plans declare the corpus entity {entity}"))
}

impl Conformance {
    /// Starts a bridge in this checkout's npm workspace over `bindings`,
    /// driving the client's TypeScript source.
    #[cfg(feature = "testing")]
    pub fn start(bindings: &Bindings) -> Self {
        Self::launch(bindings, &workspace(), &["@clerkenwell/source"])
    }

    /// Starts a bridge in `project` over `bindings`: an npm project in which
    /// Node resolves `tsx` and `@clerkenwell/client` at this crate's version,
    /// from its own `node_modules` or a workspace's above it. The bridge
    /// drives the client as the project installed it. Relative paths are
    /// taken against this process's working directory.
    pub fn start_in(bindings: &Bindings, project: &Path) -> Self {
        Self::launch(bindings, project, &[])
    }

    fn launch(bindings: &Bindings, project: &Path, conditions: &[&str]) -> Self {
        let corpus = Corpus::load(&bindings.collaboration_fixtures);
        assert!(
            !corpus.entities().is_empty(),
            "the fixture corpus has entities"
        );
        Self {
            plans: bindings.plans,
            corpus,
            bridge: Bridge::start(bindings, project, conditions),
        }
    }

    fn fixtures(
        &self,
    ) -> impl Iterator<Item = (&'static GeneratedCollaborationEntitySpec, &EntityFixture)> {
        self.corpus
            .entities()
            .iter()
            .map(|fixture| (plan(self.plans, &fixture.entity), fixture))
    }

    /// Requires both replicas to hold the same history and materialise the
    /// same document.
    fn assert_converged(
        &self,
        context: &str,
        rust: &CollaborationReplica,
        typescript: &TypeScriptReplica<'_>,
    ) {
        let rust_frontier = rust.accepted_frontier_base64();
        let typescript_frontier = typescript.frontier();
        let includes = |capture: &str, required: &str| {
            rust.frontier_includes(capture, required)
                .unwrap_or_else(|error| panic!("{context}: {error}"))
        };
        assert!(
            includes(&rust_frontier, &typescript_frontier)
                && includes(&typescript_frontier, &rust_frontier),
            "{context}: the replicas hold different histories"
        );
        let rust_document = rust
            .materialized_document(REVISION)
            .unwrap_or_else(|error| panic!("{context}: Rust materialises: {error}"));
        assert_eq!(
            typescript.materialize(REVISION),
            rust_document,
            "{context}: TypeScript and Rust materialise different documents"
        );
    }

    /// A Rust replica seeded with the fixture's wire document and a
    /// TypeScript replica hydrated from its history.
    fn pair(
        &self,
        plan: &'static GeneratedCollaborationEntitySpec,
        fixture: &EntityFixture,
    ) -> Pair<'_> {
        let rust = CollaborationReplica::from_document(plan, &fixture.wire_document, RUST_PEER)
            .unwrap_or_else(|error| panic!("{}: Rust seeds: {error}", plan.name));
        let seeded = rust.export_update_base64().expect("Rust exports");
        let typescript = self
            .bridge
            .hydrate(plan.name, fixture.schema_version, &seeded)
            .unwrap_or_else(|error| panic!("{}: TypeScript hydrates: {error}", plan.name));
        Pair {
            frontier: rust.accepted_frontier_base64(),
            rust,
            typescript,
            seeded,
        }
    }

    /// Each language seeds a replica from the fixture document and
    /// materialises the wire document a replica holds of it, and hydrates the
    /// history the other seeded. Both refuse the fixture's unsupported schema
    /// versions.
    pub fn seeding(&self) {
        for (plan, fixture) in self.fixtures() {
            let expected = held_document(plan, &fixture.wire_document, REVISION);
            let seeded =
                CollaborationReplica::from_document(plan, &fixture.wire_document, RUST_PEER)
                    .and_then(|seeded| seeded.materialized_document(REVISION))
                    .unwrap_or_else(|error| panic!("{}: Rust seeds: {error}", plan.name));
            assert_eq!(seeded, expected, "{} seeded in Rust", plan.name);

            let typescript = self.bridge.seed_fixture(plan.name);
            assert_eq!(
                typescript.materialize(REVISION),
                expected,
                "{} seeded in TypeScript",
                plan.name
            );
            let update = typescript.export();
            let rust = CollaborationReplica::from_versioned_update_base64(
                plan,
                fixture.schema_version,
                &update,
            )
            .unwrap_or_else(|error| panic!("{}: Rust hydrates: {error}", plan.name));
            let context = format!("{} seeded in TypeScript", plan.name);
            assert_eq!(
                rust.materialized_document(REVISION).expect("materialise"),
                expected,
                "{context}"
            );
            self.assert_converged(&context, &rust, &typescript);

            let Pair {
                rust, typescript, ..
            } = self.pair(plan, fixture);
            self.assert_converged(&format!("{} seeded in Rust", plan.name), &rust, &typescript);

            for version in fixture.unsupported_schema_versions() {
                assert!(
                    self.bridge.hydrate(plan.name, version, &update).is_err(),
                    "{}: TypeScript refuses schema version {version}",
                    plan.name
                );
                assert!(
                    typescript.import(version, &update).is_err(),
                    "{}: TypeScript refuses an update at schema version {version}",
                    plan.name
                );
                assert!(
                    CollaborationReplica::from_versioned_update_base64(plan, version, &update)
                        .is_err(),
                    "{}: Rust refuses schema version {version}",
                    plan.name
                );
            }
        }
    }

    /// Applies the fixture's edits one after another, alternating which
    /// language writes each, and requires both to materialise the wire
    /// document a replica holds of each edited document after an incremental
    /// exchange. Runs once starting in each language.
    pub fn fixture_operations(&self) {
        for (plan, fixture) in self.fixtures() {
            for rust_first in [true, false] {
                let Pair {
                    mut rust,
                    typescript,
                    ..
                } = self.pair(plan, fixture);
                let mut document = fixture.wire_document.clone();
                for (index, edit) in fixture.edits().iter().enumerate() {
                    let edited = edit.apply(&document);
                    let frontier = rust.accepted_frontier_base64();
                    let context = if (index % 2 == 0) == rust_first {
                        rust.replace_document(&edited).unwrap_or_else(|error| {
                            panic!("{}: Rust writes {}: {error}", plan.name, edit.name)
                        });
                        let update = rust
                            .export_incremental_update_base64(&frontier)
                            .expect("Rust exports");
                        typescript
                            .import(fixture.schema_version, &update)
                            .unwrap_or_else(|error| {
                                panic!("{}: TypeScript imports {}: {error}", plan.name, edit.name)
                            });
                        format!("{} {} written in Rust", plan.name, edit.name)
                    } else {
                        typescript.replace(&edited);
                        let update = typescript.export_incremental(&frontier);
                        rust.adopt_versioned_update_base64(fixture.schema_version, &update)
                            .unwrap_or_else(|error| {
                                panic!("{}: Rust imports {}: {error}", plan.name, edit.name)
                            });
                        format!("{} {} written in TypeScript", plan.name, edit.name)
                    };
                    self.assert_converged(&context, &rust, &typescript);
                    assert_eq!(
                        typescript.materialize(REVISION),
                        held_document(plan, &edited, REVISION),
                        "{context}: TypeScript materialises the edited document"
                    );
                    document = edited;
                }
            }
        }
    }

    /// Gives every keyed item of the fixture document an identity that holds
    /// each character a container's name gives a meaning or cannot hold: the
    /// `.` that separates its segments, the `%` of an escape, `/`, NUL, and
    /// the braces of a placeholder. One language writes the renamed document
    /// over the seeded one and the other receives the incremental update;
    /// both must then materialise the wire document a replica holds of the
    /// renamed document. Runs once writing in each language. An entity whose
    /// fixture document holds no keyed item is passed over.
    pub fn identities(&self) {
        for (plan, fixture) in self.fixtures() {
            let Some(renamed) = with_reserved_identities(plan, &fixture.wire_document) else {
                continue;
            };
            let expected = held_document(plan, &renamed, REVISION);
            for rust_writes in [true, false] {
                let Pair {
                    mut rust,
                    typescript,
                    frontier,
                    ..
                } = self.pair(plan, fixture);
                let context = if rust_writes {
                    rust.replace_document(&renamed).unwrap_or_else(|error| {
                        panic!("{}: Rust writes the identities: {error}", plan.name)
                    });
                    let update = rust
                        .export_incremental_update_base64(&frontier)
                        .expect("Rust exports");
                    typescript
                        .import(fixture.schema_version, &update)
                        .unwrap_or_else(|error| {
                            panic!("{}: TypeScript imports the identities: {error}", plan.name)
                        });
                    format!("{} identities written in Rust", plan.name)
                } else {
                    typescript.replace(&renamed);
                    let update = typescript.export_incremental(&frontier);
                    rust.adopt_versioned_update_base64(fixture.schema_version, &update)
                        .unwrap_or_else(|error| {
                            panic!("{}: Rust imports the identities: {error}", plan.name)
                        });
                    format!("{} identities written in TypeScript", plan.name)
                };
                self.assert_converged(&context, &rust, &typescript);
                assert_eq!(
                    typescript.materialize(REVISION),
                    expected,
                    "{context}: TypeScript materialises the renamed document"
                );
            }
        }
    }

    /// Exercises every tree an entity declares outside any keyed item whose
    /// fixture document holds at least two items, with a third item added.
    /// One language moves the second item beneath the first and the other
    /// receives the move, once writing in each language; both must
    /// materialise the second item beneath the first. The languages then move
    /// concurrently from one base: each moves one of the first two items
    /// beneath the other, and each moves the third item beneath a different
    /// one of them. Both replicas, and a replica receiving the updates in the
    /// opposite order, must converge on one tree that holds every item once,
    /// each after its parent.
    pub fn tree_moves(&self) {
        for (plan, fixture) in self.fixtures() {
            for tree in root_trees(plan) {
                let held = tree.places(&fixture.wire_document);
                let [(first, _), (second, _), ..] = held.as_slice() else {
                    continue;
                };
                let third = format!("{first}-third");
                let mut grown = fixture.clone();
                grown.wire_document = tree.with_item(&fixture.wire_document, &third);
                let base = &grown.wire_document;
                let parent_of = |document: &Value, item: &str| {
                    tree.places(document)
                        .into_iter()
                        .find(|(held, _)| held == item)
                        .unwrap_or_else(|| panic!("{}: {document} holds {item}", plan.name))
                        .1
                };

                for rust_writes in [true, false] {
                    let Pair {
                        mut rust,
                        typescript,
                        frontier,
                        ..
                    } = self.pair(plan, &grown);
                    let moved = tree.beneath(base, second, first);
                    let context = if rust_writes {
                        rust.replace_document(&moved)
                            .unwrap_or_else(|error| panic!("{}: Rust moves: {error}", plan.name));
                        let update = rust
                            .export_incremental_update_base64(&frontier)
                            .expect("Rust exports");
                        typescript
                            .import(fixture.schema_version, &update)
                            .unwrap_or_else(|error| {
                                panic!("{}: TypeScript imports the move: {error}", plan.name)
                            });
                        format!("{} item moved in Rust", plan.name)
                    } else {
                        typescript.replace(&moved);
                        let update = typescript.export_incremental(&frontier);
                        rust.adopt_versioned_update_base64(fixture.schema_version, &update)
                            .unwrap_or_else(|error| {
                                panic!("{}: Rust imports the move: {error}", plan.name)
                            });
                        format!("{} item moved in TypeScript", plan.name)
                    };
                    self.assert_converged(&context, &rust, &typescript);
                    let read = typescript.materialize(REVISION);
                    assert_eq!(
                        tree.places(&read),
                        [
                            (first.clone(), None),
                            (second.clone(), Some(first.clone())),
                            (third.clone(), None),
                        ],
                        "{context}"
                    );
                }

                for (rust_move, typescript_move) in [
                    ((first, second), (second, first)),
                    ((second, first), (first, second)),
                    ((&third, first), (&third, second)),
                    ((&third, second), (&third, first)),
                ] {
                    let context = format!(
                        "{}: Rust moves {} beneath {} with TypeScript moving {} beneath {}",
                        plan.name, rust_move.0, rust_move.1, typescript_move.0, typescript_move.1
                    );
                    let mut pair = self.pair(plan, &grown);
                    pair.rust
                        .replace_document(&tree.beneath(base, rust_move.0, rust_move.1))
                        .unwrap_or_else(|error| panic!("{context}: Rust moves: {error}"));
                    pair.typescript.replace(&tree.beneath(
                        base,
                        typescript_move.0,
                        typescript_move.1,
                    ));
                    self.exchange(plan, &grown, &context, &mut pair);

                    let merged = pair.typescript.materialize(REVISION);
                    let mut seen = Vec::new();
                    for (item, parent) in tree.places(&merged) {
                        assert!(
                            parent.as_ref().is_none_or(|parent| seen.contains(parent)),
                            "{context}: {item} follows its parent in {merged}"
                        );
                        assert!(!seen.contains(&item), "{context}: {item} repeats");
                        seen.push(item);
                    }
                    assert_eq!(seen.len(), 3, "{context}: {merged}");
                    let moved = [
                        parent_of(&merged, rust_move.0) == Some(rust_move.1.clone()),
                        parent_of(&merged, typescript_move.0) == Some(typescript_move.1.clone()),
                    ];
                    assert!(
                        moved.contains(&true),
                        "{context}: one of the moves took effect in {merged}"
                    );
                }
            }
        }
    }

    /// For every rich text field a fixture document holds, each language
    /// writes the field's ranges, line values and embedded values, and the
    /// other reads them back as written. Then Rust sets a range while
    /// TypeScript types inside it, and the two converge with the range
    /// covering the typed text. The range's value holds the `%` and `:` a mark
    /// key escapes.
    pub fn rich_text(&self) {
        for (plan, fixture) in self.fixtures() {
            for target in text_targets(plan, &fixture.wire_document) {
                let field = plan
                    .fields
                    .iter()
                    .find(|field| field.path == target.field)
                    .expect("a declared field");
                let Some(spec) = field.rich_text else {
                    continue;
                };
                let at = target
                    .pointer
                    .strip_suffix("/text")
                    .expect("a rich text's text");
                let marked = marked_rich_text(spec);
                let mut document = fixture.wire_document.clone();
                documents::set(&mut document, at, marked.clone());

                for rust_writes in [true, false] {
                    let context = format!(
                        "{}.{} marked in {}",
                        plan.name,
                        field.path,
                        if rust_writes { "Rust" } else { "TypeScript" }
                    );
                    let Pair {
                        mut rust,
                        typescript,
                        frontier,
                        ..
                    } = self.pair(plan, fixture);
                    if rust_writes {
                        rust.replace_document(&document)
                            .unwrap_or_else(|error| panic!("{context}: Rust writes: {error}"));
                        let update = rust
                            .export_incremental_update_base64(&frontier)
                            .expect("Rust exports");
                        typescript
                            .import(fixture.schema_version, &update)
                            .unwrap_or_else(|error| {
                                panic!("{context}: TypeScript imports: {error}")
                            });
                    } else {
                        typescript.replace(&document);
                        let update = typescript.export_incremental(&frontier);
                        rust.adopt_versioned_update_base64(fixture.schema_version, &update)
                            .unwrap_or_else(|error| panic!("{context}: Rust imports: {error}"));
                    }
                    self.assert_converged(&context, &rust, &typescript);
                    assert_eq!(
                        typescript.materialize(REVISION).pointer(at),
                        Some(&marked),
                        "{context}: the other language reads the rich text as written"
                    );
                }

                let Some(range) = spec.ranges.first() else {
                    continue;
                };
                let context = format!("{}.{}: a range set while typing", plan.name, field.path);
                let mut grown = fixture.clone();
                documents::set(
                    &mut grown.wire_document,
                    at,
                    json!({ "text": "Rain fell." }),
                );
                let mut pair = self.pair(plan, &grown);
                let mut ranged = grown.wire_document.clone();
                documents::set(
                    &mut ranged,
                    at,
                    json!({
                        "text": "Rain fell.",
                        "ranges": [{ "name": range.name, "value": "a", "from": 5, "to": 9 }],
                    }),
                );
                pair.rust
                    .replace_document(&ranged)
                    .unwrap_or_else(|error| panic!("{context}: Rust writes: {error}"));
                let mut typed = grown.wire_document.clone();
                documents::set(&mut typed, at, json!({ "text": "Rain fe-ell." }));
                pair.typescript.replace(&typed);
                self.exchange(plan, &grown, &context, &mut pair);
                assert_eq!(
                    pair.typescript.materialize(REVISION).pointer(at),
                    Some(&json!({
                        "text": "Rain fe-ell.",
                        "ranges": [{ "name": range.name, "value": "a", "from": 5, "to": 11 }],
                    })),
                    "{context}"
                );
            }
        }
    }

    /// For every pair of fixture edits that change the fixture document, Rust
    /// writes one and TypeScript the other from the same base; each receives
    /// the other's incremental update, and a third replica receiving both in
    /// the opposite order agrees with them.
    pub fn concurrent_edits(&self) {
        for (plan, fixture) in self.fixtures() {
            let base = &fixture.wire_document;
            let edits = fixture
                .edits()
                .into_iter()
                .filter(|edit| edit.apply(base) != *base)
                .collect::<Vec<_>>();
            for rust_edit in &edits {
                for typescript_edit in &edits {
                    if rust_edit.name == typescript_edit.name {
                        continue;
                    }
                    let context = format!(
                        "{}: Rust {} with TypeScript {}",
                        plan.name, rust_edit.name, typescript_edit.name
                    );
                    let mut pair = self.pair(plan, fixture);
                    pair.rust
                        .replace_document(&rust_edit.apply(base))
                        .unwrap_or_else(|error| panic!("{context}: Rust writes: {error}"));
                    pair.typescript.replace(&typescript_edit.apply(base));
                    self.exchange(plan, fixture, &context, &mut pair);
                }
            }
        }
    }

    /// Exchanges the updates each replica of `pair` wrote since it was seeded
    /// and requires both, and a replica of the seeded history receiving them
    /// in the opposite order, to converge.
    fn exchange(
        &self,
        plan: &'static GeneratedCollaborationEntitySpec,
        fixture: &EntityFixture,
        context: &str,
        pair: &mut Pair<'_>,
    ) {
        let Pair {
            rust,
            typescript,
            frontier,
            seeded,
        } = pair;
        let from_rust = rust
            .export_incremental_update_base64(frontier)
            .expect("Rust exports");
        let from_typescript = typescript.export_incremental(frontier);
        typescript
            .import(fixture.schema_version, &from_rust)
            .unwrap_or_else(|error| panic!("{context}: TypeScript imports: {error}"));
        rust.adopt_versioned_update_base64(fixture.schema_version, &from_typescript)
            .unwrap_or_else(|error| panic!("{context}: Rust imports: {error}"));
        self.assert_converged(context, rust, typescript);

        let mut observer = CollaborationReplica::from_versioned_update_base64(
            plan,
            fixture.schema_version,
            seeded,
        )
        .expect("an observer hydrates");
        for update in [&from_typescript, &from_rust] {
            observer
                .adopt_versioned_update_base64(fixture.schema_version, update)
                .unwrap_or_else(|error| panic!("{context}: the observer imports: {error}"));
        }
        assert_eq!(
            observer
                .materialized_document(REVISION)
                .expect("materialise"),
            rust.materialized_document(REVISION).expect("materialise"),
            "{context}: the opposite import order converges"
        );
    }

    /// TypeScript materialises each fixture document, and the document after
    /// each fixture edit Rust writes, as a value of its entity's generated
    /// `CollaborationDocument`. The project the bridge runs in resolves
    /// `typescript`.
    pub fn document_types(&self) {
        let mut documents = Vec::new();
        for (plan, fixture) in self.fixtures() {
            let Pair {
                mut rust,
                typescript,
                ..
            } = self.pair(plan, fixture);
            let mut materialised = |typescript: &TypeScriptReplica<'_>| {
                documents.push(json!({
                    "entity": plan.name,
                    "document": typescript.materialize(REVISION),
                }));
            };
            materialised(&typescript);
            let mut document = fixture.wire_document.clone();
            for edit in fixture.edits() {
                document = edit.apply(&document);
                let frontier = rust.accepted_frontier_base64();
                rust.replace_document(&document).unwrap_or_else(|error| {
                    panic!("{}: Rust writes {}: {error}", plan.name, edit.name)
                });
                let update = rust
                    .export_incremental_update_base64(&frontier)
                    .expect("Rust exports");
                typescript
                    .import(fixture.schema_version, &update)
                    .unwrap_or_else(|error| {
                        panic!("{}: TypeScript imports {}: {error}", plan.name, edit.name)
                    });
                materialised(&typescript);
            }
        }
        let diagnostics = self.bridge.type_check(&documents);
        assert!(
            diagnostics.is_empty(),
            "a document TypeScript materialised is not a value of its CollaborationDocument:\n{}",
            diagnostics.join("\n")
        );
    }

    /// Rust appends to every text field of the fixture document while
    /// TypeScript types at the start of each through its text binding. Both
    /// insertions survive in every field.
    pub fn concurrent_typing(&self) {
        let (rust_suffix, typescript_prefix) = (" (Rust 🦀)", "(TypeScript 👩‍💻) ");
        for (plan, fixture) in self.fixtures() {
            let base = &fixture.wire_document;
            let targets = text_targets(plan, base);
            let mut pair = self.pair(plan, fixture);
            let mut appended = base.clone();
            for target in &targets {
                let text = base
                    .pointer(&target.pointer)
                    .and_then(Value::as_str)
                    .expect("text");
                documents::set(
                    &mut appended,
                    &target.pointer,
                    json!(format!("{text}{rust_suffix}")),
                );
                pair.typescript
                    .insert_text(target.field, &target.identities, 0, typescript_prefix);
            }
            pair.rust
                .replace_document(&appended)
                .unwrap_or_else(|error| panic!("{}: Rust appends: {error}", plan.name));
            let context = format!("{} concurrent typing", plan.name);
            self.exchange(plan, fixture, &context, &mut pair);

            let merged = pair
                .rust
                .materialized_document(REVISION)
                .expect("materialise");
            for target in &targets {
                let original = base
                    .pointer(&target.pointer)
                    .and_then(Value::as_str)
                    .expect("text");
                assert_eq!(
                    merged.pointer(&target.pointer).and_then(Value::as_str),
                    Some(format!("{typescript_prefix}{original}{rust_suffix}").as_str()),
                    "{context}: {} at {:?}",
                    target.field,
                    target.identities
                );
            }
        }
    }

    /// An anchor either language makes at the start of each text, holding to
    /// the character after it, resolves in both languages to the place after
    /// the text the other language types at the start.
    pub fn text_anchors(&self) {
        let typed = "(typed 👩‍💻) ";
        let place = Some(TextPlace {
            offset: typed.encode_utf16().count(),
            deleted: false,
        });
        for (plan, fixture) in self.fixtures() {
            let base = &fixture.wire_document;
            for target in text_targets(plan, base) {
                let original = base
                    .pointer(&target.pointer)
                    .and_then(Value::as_str)
                    .expect("text");
                for rust_anchors in [true, false] {
                    let context = format!(
                        "{}.{} at {:?}, anchored in {}",
                        plan.name,
                        target.field,
                        target.identities,
                        if rust_anchors { "Rust" } else { "TypeScript" }
                    );
                    let mut pair = self.pair(plan, fixture);
                    let anchor = if rust_anchors {
                        let anchor = pair
                            .rust
                            .text_anchor(target.field, &target.identities, 0, TextAffinity::After)
                            .unwrap_or_else(|error| panic!("{context}: Rust anchors: {error}"));
                        pair.typescript
                            .insert_text(target.field, &target.identities, 0, typed);
                        anchor
                    } else {
                        let anchor =
                            pair.typescript
                                .text_anchor(target.field, &target.identities, 0, 1);
                        let mut written = base.clone();
                        documents::set(
                            &mut written,
                            &target.pointer,
                            json!(format!("{typed}{original}")),
                        );
                        pair.rust
                            .replace_document(&written)
                            .unwrap_or_else(|error| panic!("{context}: Rust types: {error}"));
                        anchor
                    };
                    self.exchange(plan, fixture, &context, &mut pair);

                    assert_eq!(
                        pair.rust
                            .resolve_text_anchor(target.field, &target.identities, &anchor)
                            .unwrap_or_else(|error| panic!("{context}: Rust resolves: {error}")),
                        place,
                        "{context}: Rust resolves"
                    );
                    assert_eq!(
                        pair.typescript
                            .resolve_text_anchor(target.field, &target.identities, &anchor)
                            .map(|(offset, deleted)| TextPlace { offset, deleted }),
                        place,
                        "{context}: TypeScript resolves"
                    );
                }
            }
        }
    }

    /// Two writers disconnect at different frontiers. The later writer
    /// reconciles its unsent edit with an update based on trimmed history.
    pub fn offline_reconnect(&self) {
        for (plan, fixture) in self.fixtures() {
            let base = &fixture.wire_document;
            let Some(target) = text_targets(plan, base).into_iter().next() else {
                continue;
            };
            let original = base
                .pointer(&target.pointer)
                .and_then(Value::as_str)
                .expect("text");
            for rust_first in [true, false] {
                let mut authority =
                    CollaborationReplica::from_document(plan, base, RUST_PEER).unwrap();
                let old_snapshot = authority.export_shallow_snapshot_base64(None).unwrap();
                let old_frontier = authority.accepted_frontier_base64();
                // The later writer bootstraps after the first has gone offline.
                // Its shallow history omits the dependencies of the first writer's edit.
                let mut advanced = base.clone();
                documents::set(
                    &mut advanced,
                    &target.pointer,
                    json!(format!("{original} server")),
                );
                authority.replace_document(&advanced).unwrap();
                let new_snapshot = authority.export_shallow_snapshot_base64(None).unwrap();
                let new_frontier = authority.accepted_frontier_base64();
                let (rust_snapshot, ts_snapshot) = if rust_first {
                    (&old_snapshot, &new_snapshot)
                } else {
                    (&new_snapshot, &old_snapshot)
                };
                let mut rust = CollaborationReplica::from_versioned_update_base64(
                    plan,
                    fixture.schema_version,
                    rust_snapshot,
                )
                .unwrap();
                rust.set_peer(RUST_PREPARING_PEER).unwrap();
                let ts = self
                    .bridge
                    .hydrate(plan.name, fixture.schema_version, ts_snapshot)
                    .unwrap();
                let mut edited = rust.materialized_document(REVISION).unwrap();
                let rust_body = edited.pointer(&target.pointer).unwrap().as_str().unwrap();
                let edited_body = format!("rust {rust_body}");
                documents::set(&mut edited, &target.pointer, json!(edited_body));
                rust.replace_document(&edited).unwrap();
                let ts_body = ts.materialize(REVISION);
                let offset = ts_body
                    .pointer(&target.pointer)
                    .unwrap()
                    .as_str()
                    .unwrap()
                    .encode_utf16()
                    .count();
                ts.insert_text(target.field, &target.identities, offset, " ts");
                let first = if rust_first {
                    rust.export_incremental_update_base64(&old_frontier)
                        .unwrap()
                } else {
                    ts.export_incremental(&old_frontier)
                };
                authority
                    .adopt_versioned_update_base64(fixture.schema_version, &first)
                    .unwrap();
                let accepted = authority.accepted_frontier_base64();
                let resync = authority
                    .export_shallow_snapshot_base64(Some(&new_frontier))
                    .unwrap();
                let second = if rust_first {
                    assert!(
                        ts.import(fixture.schema_version, &first).is_err(),
                        "the late delta needs a snapshot"
                    );
                    ts.import(fixture.schema_version, &resync).unwrap();
                    ts.export_incremental(&accepted)
                } else {
                    assert!(
                        matches!(
                            rust.adopt_versioned_update_base64(fixture.schema_version, &first),
                            Err(CollaborationReplicaError::MissingDependency)
                        ),
                        "the late delta needs a snapshot"
                    );
                    rust.adopt_versioned_update_base64(fixture.schema_version, &resync)
                        .unwrap();
                    rust.export_incremental_update_base64(&accepted).unwrap()
                };
                authority
                    .adopt_versioned_update_base64(fixture.schema_version, &second)
                    .unwrap();
                let body = authority.materialized_document(REVISION).unwrap();
                let text = body.pointer(&target.pointer).unwrap().as_str().unwrap();
                for insertion in ["rust ", " server", " ts"] {
                    assert_eq!(text.matches(insertion).count(), 1, "{text}");
                }
                assert!(text.contains(original));
                let final_snapshot = authority
                    .export_shallow_snapshot_base64(Some(&new_frontier))
                    .unwrap();
                for _ in 0..2 {
                    rust.adopt_versioned_update_base64(fixture.schema_version, &final_snapshot)
                        .unwrap();
                    ts.import(fixture.schema_version, &final_snapshot).unwrap();
                }
                assert_eq!(ts.read_text(target.field, &target.identities), text);
                self.assert_converged("offline writers", &rust, &ts);
                self.assert_converged("full-history authority", &authority, &ts);
            }
        }
    }

    /// TypeScript captures a text field's binding and keeps typing while Rust
    /// consumes exactly the captured text at the captured frontier. The typing
    /// before and after the consumption survives in both languages.
    pub fn text_consumption(&self) {
        let (first, second) = ("🐈 First\n", "👩‍💻 Second\n");
        for (plan, fixture) in self.fixtures() {
            for target in text_targets(plan, &fixture.wire_document) {
                let context = format!("{} {} at {:?}", plan.name, target.field, target.identities);
                let Pair {
                    rust: mut authority,
                    typescript,
                    ..
                } = self.pair(plan, fixture);
                let (captured, captured_frontier) =
                    typescript.capture_text(target.field, &target.identities);
                typescript.insert_text(target.field, &target.identities, 0, first);
                authority
                    .adopt_versioned_update_base64(fixture.schema_version, &typescript.export())
                    .unwrap_or_else(|error| panic!("{context}: Rust accepts typing: {error}"));
                let consumption = authority
                    .prepare_text_replacement_at_frontier(
                        target.field,
                        &target.identities,
                        &captured_frontier,
                        &captured,
                        "",
                        RUST_PREPARING_PEER,
                    )
                    .unwrap_or_else(|error| panic!("{context}: Rust prepares: {error}"));
                typescript.insert_text(target.field, &target.identities, 0, second);
                for _ in 0..2 {
                    typescript
                        .import(fixture.schema_version, &consumption)
                        .unwrap_or_else(|error| panic!("{context}: TypeScript imports: {error}"));
                }
                authority
                    .adopt_versioned_update_base64(fixture.schema_version, &typescript.export())
                    .unwrap_or_else(|error| panic!("{context}: Rust accepts: {error}"));

                let expected = format!("{second}{first}");
                assert_eq!(
                    typescript.read_text(target.field, &target.identities),
                    expected,
                    "{context}: TypeScript"
                );
                assert_eq!(
                    authority
                        .text_at_frontier(
                            target.field,
                            &target.identities,
                            &authority.accepted_frontier_base64(),
                        )
                        .expect("Rust reads"),
                    expected,
                    "{context}: Rust"
                );
                self.assert_converged(&context, &authority, &typescript);
            }
        }
    }

    /// Rust and TypeScript judge every pair of the fixture's edits alike
    /// against each field's conflict policy, one edit as the client's and the
    /// other as the accepted document's. A pair writing two different values
    /// to the fixture's explicit scalar conflicts. Each pair is judged again
    /// from the document each of the fixture's deletes leaves, where an edit
    /// that keeps the deleted item adds a keyed item.
    pub fn conflict_policy(&self) {
        for (plan, fixture) in self.fixtures() {
            let base = &fixture.wire_document;
            let mut edits = fixture.edits();
            let scalar = fixture.scalar_edit(Value::Null).map(|edit| edit.name);
            edits.extend(
                fixture
                    .scalar_edit(json!("divergent-value"))
                    .map(|mut edit| {
                        edit.name = "divergent scalar".to_string();
                        edit
                    }),
            );
            let documents = edits
                .iter()
                .map(|edit| (edit.name.clone(), edit.apply(base)))
                .collect::<Vec<_>>();
            for (client_name, client) in &documents {
                for (current_name, current) in &documents {
                    for kind in WRITER_KINDS {
                        let rust = conflicting_field_paths(plan, base, client, current, kind);
                        let typescript = self.bridge.policy_conflicts(
                            &fixture.entity,
                            base,
                            client,
                            current,
                            kind,
                        );
                        assert_eq!(
                            typescript, rust,
                            "{}: {client_name} against {current_name} by {kind:?}",
                            plan.name
                        );
                    }
                    let rust =
                        conflicting_field_paths(plan, base, client, current, ActorKind::Human);
                    if Some(client_name) == scalar.as_ref() && current_name == "divergent scalar" {
                        assert!(
                            !rust.is_empty(),
                            "{}: the divergent scalars conflict",
                            plan.name
                        );
                    }
                }
            }

            let held = std::iter::once(("the fixture".to_string(), base.clone()))
                .chain(documents)
                .collect::<Vec<_>>();
            for delete in fixture.deletes() {
                let without = delete.apply(base);
                for (client_name, client) in &held {
                    for (current_name, current) in &held {
                        for kind in WRITER_KINDS {
                            assert_eq!(
                                self.bridge.policy_conflicts(
                                    &fixture.entity,
                                    &without,
                                    client,
                                    current,
                                    kind,
                                ),
                                conflicting_field_paths(plan, &without, client, current, kind),
                                "{}: {client_name} against {current_name} by {kind:?} after {}",
                                plan.name,
                                delete.name
                            );
                        }
                    }
                }
            }
        }
    }
}

/// A rich text holding a range of each name `spec` declares, a value of each
/// line name for its first two lines, and a value of its first embedded name.
fn marked_rich_text(spec: &clerkenwell_schema::GeneratedRichTextSpec) -> Value {
    let embedded = !spec.embeds.is_empty();
    let mut rich = json!({
        "text": if embedded { "Rain fell.\nAll night \u{FFFC}." } else { "Rain fell.\nAll night." },
    });
    let ranges: Vec<Value> = spec
        .ranges
        .iter()
        .enumerate()
        .map(|(index, range)| {
            json!({ "name": range.name, "value": "50%: wet", "from": index, "to": index + 4 })
        })
        .collect();
    if !ranges.is_empty() {
        rich["ranges"] = Value::Array(ranges);
    }
    let mut names = spec.lines.to_vec();
    names.sort_unstable();
    let mut lines = Vec::new();
    for name in &names {
        lines.push(json!({ "name": name, "line": 0, "value": "opening" }));
    }
    for name in &names {
        lines.push(json!({ "name": name, "line": 1, "value": { "said": ["quietly"] } }));
    }
    if !lines.is_empty() {
        rich["lines"] = Value::Array(lines);
    }
    if let Some(name) = spec.embeds.first() {
        rich["embeds"] = json!([{ "name": name, "at": 21, "value": { "held": ["rain.png"] } }]);
    }
    rich
}
