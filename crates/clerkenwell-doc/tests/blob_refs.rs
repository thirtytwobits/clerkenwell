//! A field of the `blobRef` codec holds a reference to a blob, which the
//! replica checks when it writes the field and when it reads it.

mod support;

use clerkenwell_doc::CollaborationReplica;
use serde_json::json;
use support::{export_all, raw, read, reread, seed, wire_document, NOTE, REVISION};

/// A reference to a blob of the kind `picture`, named by a made-up digest.
fn picture(digit: &str) -> serde_json::Value {
    json!(format!("picture/{}", digit.repeat(64)))
}

// A blob reference written to a note reads back as written, from the replica
// and from its history loaded into another replica.
#[test]
fn a_blob_reference_reads_back_as_written() {
    let mut note = wire_document(NOTE);
    note["cover"] = picture("a");

    let replica = seed(NOTE, &note);

    assert_eq!(read(&replica)["cover"], picture("a"));
    assert_eq!(reread(NOTE, &replica)["cover"], picture("a"));
}

// A replica refuses to write a value that names no blob into a `blobRef`
// field, and holds the reference it held before.
#[test]
fn a_value_that_names_no_blob_is_refused() {
    let mut note = wire_document(NOTE);
    note["cover"] = picture("a");
    let mut replica = seed(NOTE, &note);

    for refused in [
        json!("picture"),
        json!("Picture/".to_owned() + &"a".repeat(64)),
        json!(7),
    ] {
        let mut changed = note.clone();
        changed["cover"] = refused.clone();

        assert!(
            replica.replace_document(&changed).is_err(),
            "{refused} is written"
        );
        assert_eq!(read(&replica)["cover"], picture("a"));
    }
}

// A history whose `blobRef` field holds a value that names no blob is reported
// as corrupt when a replica reads it, never read as a document. The test writes
// the value straight into the history's storage, as no replica would.
#[test]
fn a_stored_value_that_names_no_blob_is_reported() {
    let mut note = wire_document(NOTE);
    note["cover"] = picture("a");
    let doc = raw(&seed(NOTE, &note));
    doc.get_map("note")
        .insert("cover", "not a blob")
        .expect("write the stored value");
    doc.commit();

    let read = CollaborationReplica::from_versioned_update_base64(
        NOTE,
        NOTE.schema_version,
        &export_all(&doc),
    )
    .and_then(|replica| replica.materialized_document(REVISION));

    assert!(read.is_err(), "{read:?}");
}
