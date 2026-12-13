//! A `blobRef` property names a blob, and a collaborative entity holds one in
//! a field of the `blobRef` codec.

mod common;

use clerkenwell_codegen::build_outputs;
use clerkenwell_codegen::testing::Json;
use clerkenwell_schema::BLOB_REF_PATTERN;
use common::{json, notebook_config, notebook_document, refusal, set, validate};

/// The notebook with a `cover` blob reference in the summary `notes.list`
/// lists.
fn summary_with_cover() -> Json {
    let mut document = notebook_document();
    set(
        &mut document,
        "/$defs/NoteSummary/properties/cover",
        json(r#"{ "type": "blobRef", "description": "The note's cover picture." }"#),
    );
    document
}

// The generator types a `blobRef` property as the `BlobRef` of the schema
// crate in the Rust model and of the client in the TypeScript model.
#[test]
fn the_generator_types_a_blob_reference_in_both_models() {
    let definition = validate(summary_with_cover()).expect("valid");

    let outputs = build_outputs(&definition, &notebook_config()).expect("generate");

    let rust: String = outputs.rust_model.split_whitespace().collect();
    assert!(rust.contains("pubcover:Option<BlobRef>,"), "{rust}");
    assert!(outputs.rust_model.contains("BlobRef,"));
    assert!(
        outputs.typescript_model.contains("\"cover\"?: BlobRef;"),
        "{}",
        outputs.typescript_model
    );
    assert!(outputs.typescript_model.contains("  BlobRef,"));
}

// A spec's JSON Schema writes a `blobRef` property as a string of the pattern
// every blob reference matches.
#[test]
fn a_spec_schema_writes_a_blob_reference_as_a_string_of_its_pattern() {
    let definition = validate(summary_with_cover()).expect("valid");

    let outputs = build_outputs(&definition, &notebook_config()).expect("generate");

    let expected = Json::parse(&format!(
        r#"{{"type":"string","pattern":{},"description":"The note's cover picture."}}"#,
        Json::from(BLOB_REF_PATTERN).stringify()
    ))
    .expect("JSON");
    assert!(
        outputs.rust_model.contains(&expected.stringify()),
        "the notes.list snapshot schema holds {}",
        expected.stringify()
    );
}

// The generator refuses a `blobRef` field whose schema is another type, a
// field of another codec whose schema is the `blobRef` type, a `blobRef` field
// that is not a scalar, a union that names the `blobRef` type, and a
// structured JSON field whose schema reaches the `blobRef` type.
#[test]
fn a_blob_reference_outside_the_rules_is_refused() {
    let mut coded_string = notebook_document();
    set(
        &mut coded_string,
        "/collaboration/entities/Note/fields/archived_at/value",
        json(r#"{ "codec": "blobRef" }"#),
    );

    let mut typed_string = notebook_document();
    set(
        &mut typed_string,
        "/collaboration/entities/Note/fields/cover/value",
        json(r#"{ "codec": "optionalString" }"#),
    );

    let mut text = notebook_document();
    set(
        &mut text,
        "/collaboration/entities/Note/fields/cover/storage",
        json(r#"{ "kind": "text", "container": "cover" }"#),
    );

    let mut union = summary_with_cover();
    set(
        &mut union,
        "/$defs/NoteSummary/properties/cover",
        json(r#"{ "type": ["blobRef", "null"] }"#),
    );

    let mut nested = notebook_document();
    set(
        &mut nested,
        "/$defs/Attachment/properties/blob",
        json(r#"{ "type": "blobRef" }"#),
    );

    for (document, expected) in [
        (
            coded_string,
            "exactly when its codec is blobRef and its schema the blobRef type",
        ),
        (
            typed_string,
            "exactly when its codec is blobRef and its schema the blobRef type",
        ),
        (text, "storage.kind is scalar for blobRef"),
        (union, "Type unions may only combine"),
        (nested, "whose schema reaches no blobRef type"),
    ] {
        let message = refusal(document);
        assert!(message.contains(expected), "{expected:?} in {message}");
    }
}
