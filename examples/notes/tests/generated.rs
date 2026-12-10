//! The committed bindings are what the generator makes of the definition.
//! They carry the definition's descriptions, and convert the import
//! mutation's parameters and result.

use std::path::Path;

use clerkenwell_codegen::{generate, Config, Mode};
use clerkenwell_example_notes::model;
use clerkenwell_schema::{
    CollaborationExchangeMode, CollaborationImportAcknowledgement, CollaborationImportUpdate,
};
use serde_json::Value;

#[test]
fn the_committed_bindings_pass_check() {
    let config =
        Config::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("clerkenwell-codegen.json"))
            .expect("the example's generator configuration loads");
    let stale = generate(&config, Mode::Check).expect("the committed bindings are current");
    assert!(stale.is_empty(), "{stale:?}");
}

/// The definition as written, before the generator adds its own declarations.
fn definition() -> Value {
    let text = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("notes.projections.json"),
    )
    .expect("the definition is readable");
    serde_json::from_str(&text).expect("the definition is JSON")
}

/// The schema `schemars` derives for each type the definition declares.
fn derived() -> Vec<(&'static str, Value)> {
    macro_rules! schemas {
        ($($name:ident),* $(,)?) => {
            vec![$((
                stringify!($name),
                serde_json::to_value(schemars::schema_for!(model::$name)).expect("a schema"),
            )),*]
        };
    }
    schemas![
        NoteDocument,
        NoteCreateParams,
        NoteMutationResult,
        NoteDocumentStatus,
        NoteSummary,
        NotesListParams,
        NotesListSnapshot,
        NotesListPatch,
        NoteDeleteParams,
        NoteDeleteResult,
    ]
}

/// The definition describes every type and property, so each comparison is of
/// two descriptions and none is of two absences.
#[test]
fn a_derived_schema_carries_the_descriptions_of_its_type_and_properties() {
    let definition = definition();
    let derived = derived();
    assert_eq!(
        derived.len(),
        definition["$defs"].as_object().expect("the types").len(),
        "every declared type is compared"
    );
    for (name, schema) in derived {
        let declared = &definition["$defs"][name];
        assert!(declared["description"].is_string(), "{name} is described");
        assert_eq!(schema["description"], declared["description"], "{name}");
        for (property, declared) in declared["properties"].as_object().into_iter().flatten() {
            assert!(
                declared["description"].is_string(),
                "{name}.{property} is described"
            );
            assert_eq!(
                schema["properties"][property]["description"], declared["description"],
                "{name}.{property}"
            );
        }
    }
}

/// The generator declares the import mutation's parameters, its result and
/// the fence an import names.
#[test]
fn the_types_the_generator_declares_describe_themselves_and_their_members() {
    for schema in [
        schemars::schema_for!(model::ReplicaUpdateParams),
        schemars::schema_for!(model::ReplicaUpdateResult),
        schemars::schema_for!(model::NoteAuthoringParams),
    ] {
        let schema = serde_json::to_value(schema).expect("a schema");
        assert!(schema["description"].is_string(), "{schema}");
        for (name, property) in schema["properties"].as_object().expect("its members") {
            assert!(property["description"].is_string(), "{name}: {property}");
        }
    }
    let fence = serde_json::to_value(schemars::schema_for!(model::CollaborationImportFence))
        .expect("a schema");
    assert!(fence["description"].is_string(), "{fence}");
    for variant in fence["oneOf"].as_array().expect("the fence's variants") {
        assert!(variant["description"].is_string(), "{variant}");
    }
}

/// The update is every parameter but the note's id. An etag fence gives the
/// update the etag it expects, and a frontier fence gives it none.
#[test]
fn the_import_mutations_parameters_convert_to_the_update_they_carry() {
    let params = |fence| model::ReplicaUpdateParams {
        note_id: "note-1".to_owned(),
        operation_id: "edit-1".to_owned(),
        collaboration_schema_version: 1,
        fence,
        exchange_mode: CollaborationExchangeMode::Incremental,
        base_frontier_base64: Some("frontier".to_owned()),
        update_base64: "update".to_owned(),
        peer_nonces: vec!["nonce".to_owned()],
        intent: Some("Tidy the title.".to_owned()),
    };
    let update = |expected_etag| CollaborationImportUpdate {
        operation_id: "edit-1".to_owned(),
        collaboration_schema_version: 1,
        expected_etag,
        exchange_mode: CollaborationExchangeMode::Incremental,
        base_frontier_base64: Some("frontier".to_owned()),
        update_base64: "update".to_owned(),
        peer_nonces: vec!["nonce".to_owned()],
        intent: Some("Tidy the title.".to_owned()),
    };
    assert_eq!(
        CollaborationImportUpdate::from(params(model::CollaborationImportFence::Frontier {})),
        update(None)
    );
    assert_eq!(
        CollaborationImportUpdate::from(params(model::CollaborationImportFence::Etag {
            expected_etag: "etag-1".to_owned()
        })),
        update(Some("etag-1".to_owned()))
    );
}

/// The result is the acknowledgement's members and the id of the note the
/// import was made into.
#[test]
fn the_import_mutations_result_names_the_note_and_carries_the_acknowledgement() {
    let change = model::ChangeCursor {
        store: "notes".to_owned(),
        entity: "Note".to_owned(),
        resource_id: "note-1".to_owned(),
        incarnation: "incarnation".to_owned(),
        generation: 4,
    };
    let result = model::ReplicaUpdateResult::acknowledging(
        "note-1".to_owned(),
        CollaborationImportAcknowledgement {
            operation_id: "edit-1".to_owned(),
            duplicate: true,
            collaboration_schema_version: 3,
            etag: "etag-2".to_owned(),
            accepted_frontier_base64: "accepted".to_owned(),
            missing_update_base64: "missing".to_owned(),
            change: Some(change.clone()),
        },
    );
    assert_eq!(
        result,
        model::ReplicaUpdateResult {
            note_id: "note-1".to_owned(),
            operation_id: "edit-1".to_owned(),
            duplicate: true,
            collaboration_schema_version: 3,
            etag: "etag-2".to_owned(),
            accepted_frontier_base64: "accepted".to_owned(),
            missing_update_base64: "missing".to_owned(),
            change: Some(change),
        }
    );
}
