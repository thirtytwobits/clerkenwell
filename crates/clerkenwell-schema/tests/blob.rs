//! A blob reference names a blob by its kind and the SHA-256 of its bytes.

use clerkenwell_schema::{BlobRef, BLOB_REF_PATTERN};
use serde_json::json;

// A blob reference reads back from its text and from JSON, and gives its kind
// and digest.
#[test]
fn a_blob_is_named_by_its_kind_and_a_lowercase_sha_256_digest() {
    let blob = BlobRef::new("capture", "a".repeat(64)).unwrap();

    assert_eq!(
        (blob.kind(), blob.sha256()),
        ("capture", "a".repeat(64).as_str())
    );
    assert_eq!(blob.to_string(), format!("capture/{}", "a".repeat(64)));
    assert_eq!(blob.to_string().parse::<BlobRef>().unwrap(), blob);
    assert_eq!(
        serde_json::from_value::<BlobRef>(serde_json::to_value(&blob).unwrap()).unwrap(),
        blob
    );
}

// A digest that is not 64 lowercase hex digits, a kind that is not lowercase
// ASCII letters, digits, `-` or `_`, and text without the `/` between them are
// refused, from parts, from text and from JSON.
#[test]
fn a_blob_reference_refuses_what_names_no_blob() {
    for digest in ["A".repeat(64), "a".repeat(63), "g".repeat(64)] {
        assert!(BlobRef::new("capture", digest).is_err());
    }
    for kind in ["", "Capture", "a/b", ".hidden", "a b"] {
        assert!(BlobRef::new(kind, "a".repeat(64)).is_err(), "{kind:?}");
    }
    for text in ["x", "a".repeat(64).as_str(), "capture/"] {
        assert!(text.parse::<BlobRef>().is_err(), "{text:?}");
        assert!(
            serde_json::from_value::<BlobRef>(json!(text)).is_err(),
            "{text:?}"
        );
    }
}

// The schema `schemars` derives for a blob reference is a string of the
// pattern every blob reference's text matches.
#[test]
fn a_blob_reference_s_schema_is_a_string_of_its_pattern() {
    let schema = schemars::schema_for!(BlobRef);

    assert_eq!(schema.get("type"), Some(&json!("string")));
    assert_eq!(schema.get("pattern"), Some(&json!(BLOB_REF_PATTERN)));
}
