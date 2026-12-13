//! A definition gives the JSON Schema document of each of its `$defs`
//! entries, as the generated schema constants write a reference to the entry.

mod common;

use clerkenwell_codegen::build_outputs;
use clerkenwell_schema::BLOB_REF_PATTERN;
use common::{expanded_notebook, notebook_config, notebook_document, validate};
use serde_json::{json, Value};

/// The JSON a generated schema constant holds: the raw string that follows
/// the constant's documentation line `doc` in `rust`.
fn constant_after(rust: &str, doc: &str) -> Value {
    let after = &rust[rust
        .find(doc)
        .unwrap_or_else(|| panic!("{doc} is generated"))..];
    let start = after.find("r#").expect("the constant is a raw string");
    let hashes = after[start + 1..]
        .bytes()
        .take_while(|byte| *byte == b'#')
        .count();
    let open = start + 1 + hashes + 1;
    let close = format!("\"{}", "#".repeat(hashes));
    let end = open + after[open..].find(&close).expect("the raw string closes");
    serde_json::from_str(&after[open..end]).expect("the constant holds JSON")
}

/// Whether `value` or a value nested in it is an object holding `key`, or the
/// type `kind`.
fn holds(value: &Value, key: &str) -> bool {
    match value {
        Value::Object(members) => {
            members.contains_key(key) || members.values().any(|member| holds(member, key))
        }
        Value::Array(items) => items.iter().any(|item| holds(item, key)),
        _ => false,
    }
}

fn holds_type(value: &Value, kind: &str) -> bool {
    match value {
        Value::Object(members) => {
            members.get("type") == Some(&json!(kind))
                || members.values().any(|member| holds_type(member, kind))
        }
        Value::Array(items) => items.iter().any(|item| holds_type(item, kind)),
        _ => false,
    }
}

// The document of a `$defs` entry is the one the generated schema constant of
// each projection, mutation and command carries for its reference to the
// entry. The test compares, as JSON values, every constant the notebook
// generates, the import mutations the generator declares included, with the
// document of the entry its reference names.
#[test]
fn a_types_document_is_the_one_the_generated_constants_carry() {
    let definition = validate(notebook_document()).expect("valid");
    let outputs = build_outputs(&definition, &notebook_config()).expect("generate");
    let expanded = expanded_notebook().to_serde();

    let roles = [
        (
            "projections",
            "projection",
            &[("params", "parameters"), ("snapshot", "snapshot")],
        ),
        (
            "mutations",
            "mutation",
            &[("params", "parameters"), ("result", "result")],
        ),
        (
            "commands",
            "command",
            &[("params", "parameters"), ("result", "result")],
        ),
    ];
    let mut compared = 0;
    for (section, kind, members) in roles {
        let declared = expanded[section]
            .as_object()
            .expect("a section of operations");
        for (operation, declaration) in declared {
            for (member, role) in members {
                let reference = declaration[member]["$ref"].as_str().expect("a reference");
                let name = reference
                    .strip_prefix("#/$defs/")
                    .expect("a local reference");
                let doc = format!("/// The JSON Schema of the `{operation}` {kind}'s {role}.");
                assert_eq!(
                    definition.json_schema(name),
                    Some(constant_after(&outputs.rust_model, &doc)),
                    "{operation} {role}"
                );
                compared += 1;
            }
        }
    }
    assert!(compared > 0);
}

// The document writes each form of the definition's subset that JSON Schema
// lacks as JSON Schema, and a standard validator accepts it. The notebook's
// `NoteDocument` holds a blob reference, `TaskState` an internally tagged
// union and `json` values, `SyncFailure` an externally tagged union, a
// described enum and `json` values, and `SyncPhase` a described enum.
#[test]
fn a_types_document_is_json_schema() {
    let definition = validate(notebook_document()).expect("valid");

    for name in ["NoteDocument", "TaskState", "SyncFailure", "SyncPhase"] {
        let document = definition.json_schema(name).expect("the type is declared");
        jsonschema::validator_for(&document).unwrap_or_else(|error| panic!("{name}: {error}"));
        for key in ["discriminator", "enumDescriptions"] {
            assert!(!holds(&document, key), "{name} holds {key}");
        }
        for kind in ["json", "blobRef"] {
            assert!(!holds_type(&document, kind), "{name} holds the type {kind}");
        }
    }
}

// A blob reference's JSON Schema accepts a value that names a blob and
// refuses one that does not. The test checks the `cover` of a note, the
// blob reference `NoteDocument` holds, against the pattern every blob
// reference matches.
#[test]
fn a_blob_references_json_schema_accepts_only_a_blob() {
    let definition = validate(notebook_document()).expect("valid");
    let document = definition.json_schema("NoteDocument").expect("declared");
    let cover = document
        .pointer("/properties/cover")
        .expect("a note has a cover");

    assert_eq!(cover.get("pattern"), Some(&json!(BLOB_REF_PATTERN)));
    let validator = jsonschema::validator_for(cover).expect("JSON Schema");
    assert!(validator.is_valid(&json!(format!("image/{}", "a".repeat(64)))));
    assert!(!validator.is_valid(&json!("image/not-a-digest")));
}

// A name the definition declares no `$defs` entry for gives no document.
#[test]
fn an_undeclared_type_gives_no_document() {
    let definition = validate(notebook_document()).expect("valid");

    assert_eq!(definition.json_schema("NoSuchType"), None);
}
