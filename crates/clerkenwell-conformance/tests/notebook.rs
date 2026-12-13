//! Rust and TypeScript replicas of every notebook entity converge.

use std::path::{Path, PathBuf};

use clerkenwell_conformance::{Bindings, Conformance};
use clerkenwell_notebook::GENERATED_COLLABORATION_SPECS;

fn notebook() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../clerkenwell-notebook")
}

fn bindings() -> Bindings {
    Bindings {
        plans: GENERATED_COLLABORATION_SPECS,
        typescript_plans: notebook().join("generated/typescript/index.ts"),
        collaboration_fixtures: notebook().join("generated/notebook.collaboration.fixtures.json"),
    }
}

#[test]
fn shallow_offline_writers_keep_unsent_edits_on_resync_in_either_reconnect_order() {
    Conformance::start(&bindings()).offline_reconnect();
}

#[test]
fn each_language_hydrates_what_the_other_seeded() {
    Conformance::start(&bindings()).seeding();
}

#[test]
fn fixture_operations_written_in_either_language_read_back_in_the_other() {
    Conformance::start(&bindings()).fixture_operations();
}

#[test]
fn keyed_items_whose_identities_hold_reserved_characters_read_back_in_the_other_language() {
    Conformance::start(&bindings()).identities();
}

#[test]
fn concurrent_fixture_operations_from_both_languages_converge() {
    Conformance::start(&bindings()).concurrent_edits();
}

#[test]
fn concurrent_moves_of_tree_items_from_both_languages_converge_on_one_tree() {
    Conformance::start(&bindings()).tree_moves();
}

#[test]
fn concurrent_typing_in_both_languages_keeps_both_insertions() {
    Conformance::start(&bindings()).concurrent_typing();
}

#[test]
fn typing_survives_the_consumption_of_captured_text() {
    Conformance::start(&bindings()).text_consumption();
}

#[test]
fn both_languages_judge_concurrent_edits_alike_against_conflict_policy() {
    Conformance::start(&bindings()).conflict_policy();
}

#[test]
fn every_document_typescript_materialises_is_a_value_of_its_generated_document_type() {
    Conformance::start(&bindings()).document_types();
}

#[test]
fn an_anchor_either_language_makes_resolves_in_both() {
    Conformance::start(&bindings()).text_anchors();
}

#[test]
fn each_language_reads_the_marks_of_a_rich_text_the_other_wrote() {
    Conformance::start(&bindings()).rich_text();
}
