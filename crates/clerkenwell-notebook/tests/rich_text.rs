//! The generated type of a rich text's value holds the marks its field
//! declares, each with a value its schema accepts.

use clerkenwell_notebook::NoteExcerpt;
use serde_json::{json, Value};

fn excerpt(member: &str, entry: Value) -> Value {
    let mut excerpt = json!({ "text": "Rain\u{FFFC} fell." });
    excerpt[member] = json!([entry]);
    excerpt
}

fn attachment() -> Value {
    json!({
        "file_name": "rain.png", "size_bytes": 1, "uploadedBy": "writer",
        "preview": { "mime_type": "image/png" }
    })
}

// A value reads into the type when each range, line value and embedded value
// names a mark the field declares with a value its schema accepts. A range or
// line value of a name the field does not declare, a range whose value is no
// string, and an embedded value that is no attachment do not.
#[test]
fn a_rich_texts_type_refuses_an_undeclared_name_and_a_value_its_schema_refuses() {
    for accepted in [
        excerpt(
            "ranges",
            json!({ "name": "class", "value": "emphasis", "from": 0, "to": 4 }),
        ),
        excerpt(
            "lines",
            json!({ "name": "kind", "line": 0, "value": "quotation" }),
        ),
        excerpt(
            "embeds",
            json!({ "name": "attachment", "at": 4, "value": attachment() }),
        ),
    ] {
        assert!(
            serde_json::from_value::<NoteExcerpt>(accepted.clone()).is_ok(),
            "{accepted}"
        );
    }
    for refused in [
        excerpt(
            "ranges",
            json!({ "name": "colour", "value": "red", "from": 0, "to": 4 }),
        ),
        excerpt(
            "ranges",
            json!({ "name": "class", "value": 5, "from": 0, "to": 4 }),
        ),
        excerpt(
            "lines",
            json!({ "name": "indent", "line": 0, "value": "quotation" }),
        ),
        excerpt(
            "embeds",
            json!({ "name": "attachment", "at": 4, "value": "rain.png" }),
        ),
    ] {
        assert!(
            serde_json::from_value::<NoteExcerpt>(refused.clone()).is_err(),
            "{refused}"
        );
    }
}
