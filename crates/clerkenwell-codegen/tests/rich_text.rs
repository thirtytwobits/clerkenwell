//! A rich text field declares the names of its ranges, line values and
//! embedded values, and the generator declares the field's value from them.

mod common;

use clerkenwell_codegen::build_outputs;
use clerkenwell_codegen::testing::{self, Json};
use common::{json, notebook_config, notebook_document, refusal, set, validate};

const RICH_SUMMARY: &str = r##"{
    "codec": "richText",
    "schema": { "$ref": "#/$defs/NoteSummaryText" },
    "ranges": {
        "class": { "value": { "$ref": "#/$defs/ClassName" }, "expand": "end" },
        "link": { "value": { "$ref": "#/$defs/ClassName" }, "expand": "none", "description": "A link to another note." }
    },
    "lines": { "kind": { "value": { "$ref": "#/$defs/ClassName" } } },
    "embeds": { "figure": { "value": { "$ref": "#/$defs/Attachment" } } }
}"##;

/// The notebook with the note's summary a rich text field whose value is
/// `value`, and the summary's property naming the generator's type.
fn rich_summary(value: &str) -> Json {
    let mut document = notebook_document();
    set(
        &mut document,
        "/$defs/ClassName",
        json(r#"{ "type": "string", "description": "A class of text." }"#),
    );
    set(
        &mut document,
        "/$defs/NoteDocument/properties/summary",
        json(r##"{ "$ref": "#/$defs/NoteSummaryText" }"##),
    );
    set(
        &mut document,
        "/collaboration/entities/Note/fields/summary/value",
        json(value),
    );
    document
}

fn declared(definition: &clerkenwell_codegen::Definition, name: &str) -> Json {
    testing::document(definition)
        .get("$defs")
        .and_then(|defs| defs.get(name))
        .cloned()
        .unwrap_or_else(|| panic!("$defs.{name} is declared"))
}

// The generator declares a rich text field's value under the name its
// `value.schema` gives: the text, and an array of each kind of mark the field
// declares, whose items are a union tagged by the mark's name. Each member of
// a mark is documented.
#[test]
fn the_generator_declares_a_rich_text_fields_value() {
    let definition = validate(rich_summary(RICH_SUMMARY)).expect("valid");

    let text = declared(&definition, "NoteSummaryText");
    assert_eq!(
        text.pointer("/properties/text/type").and_then(Json::as_str),
        Some("string")
    );
    for (member, union) in [
        ("ranges", "NoteSummaryTextRange"),
        ("lines", "NoteSummaryTextLine"),
        ("embeds", "NoteSummaryTextEmbed"),
    ] {
        assert_eq!(
            text.pointer(&format!("/properties/{member}/items/$ref"))
                .and_then(Json::as_str),
            Some(format!("#/$defs/{union}").as_str()),
            "{member} holds {union}"
        );
    }
    let ranges = declared(&definition, "NoteSummaryTextRange");
    assert_eq!(
        ranges.get("discriminator").and_then(Json::as_str),
        Some("name")
    );
    assert_eq!(
        ranges
            .pointer("/oneOf/link/properties/value/$ref")
            .and_then(Json::as_str),
        Some("#/$defs/ClassName")
    );
    assert_eq!(
        ranges
            .pointer("/oneOf/link/description")
            .and_then(Json::as_str),
        Some("A link to another note.")
    );
    for (union, member) in [
        ("NoteSummaryTextRange", "link"),
        ("NoteSummaryTextLine", "kind"),
        ("NoteSummaryTextEmbed", "figure"),
    ] {
        let variant = declared(&definition, union);
        let properties = variant
            .pointer(&format!("/oneOf/{member}/properties"))
            .and_then(Json::as_object)
            .unwrap_or_else(|| panic!("{union}.{member} has members"));
        for (name, property) in properties.iter() {
            assert!(
                property.get("description").and_then(Json::as_str).is_some(),
                "{union}.{member}.{name} is documented"
            );
        }
    }
}

// A rich text field that declares no line values or embedded values has no
// member for them.
#[test]
fn a_rich_text_value_holds_only_the_marks_its_field_declares() {
    let definition = validate(rich_summary(
        r##"{
            "codec": "richText",
            "schema": { "$ref": "#/$defs/NoteSummaryText" },
            "ranges": { "class": { "value": { "$ref": "#/$defs/ClassName" }, "expand": "both" } }
        }"##,
    ))
    .expect("valid");

    let text = declared(&definition, "NoteSummaryText");
    assert!(text.pointer("/properties/lines").is_none());
    assert!(text.pointer("/properties/embeds").is_none());
}

// The generated Rust plan carries each name a rich text field declares, and
// how a range of that name expands.
#[test]
fn the_rust_plan_carries_a_rich_text_fields_names() {
    let definition = validate(rich_summary(RICH_SUMMARY)).expect("valid");

    let outputs = build_outputs(&definition, &notebook_config()).expect("generate");

    let model: String = outputs.rust_model.split_whitespace().collect();
    for fragment in [
        "GeneratedRangeSpec{name:\"class\",expand:GeneratedRangeExpand::End,}",
        "GeneratedRangeSpec{name:\"link\",expand:GeneratedRangeExpand::None,}",
        "lines:&[\"kind\"]",
        "embeds:&[\"figure\"]",
    ] {
        assert!(model.contains(fragment), "the model holds {fragment}");
    }
}

// The generator refuses a rich text field whose range carries anything but a
// string, a field of another codec that declares ranges, a rich text field
// that names no type for its value or is not a text, a definition that
// declares the type the generator declares, and two rich text fields that
// name one type.
#[test]
fn a_rich_text_field_outside_the_rules_is_refused() {
    let cases = [
        (
            RICH_SUMMARY.replace(
                r##""link": { "value": { "$ref": "#/$defs/ClassName" }"##,
                r##""link": { "value": { "$ref": "#/$defs/Attachment" }"##,
            ),
            "value.ranges.link.value is a string",
        ),
        (
            r##"{ "codec": "richText" }"##.to_owned(),
            "names the type the generator declares",
        ),
    ];
    for (value, expected) in cases {
        let message = refusal(rich_summary(&value));
        assert!(message.contains(expected), "{expected:?} in {message}");
    }

    let mut plain_with_ranges = rich_summary(RICH_SUMMARY);
    set(
        &mut plain_with_ranges,
        "/$defs/NoteDocument/properties/summary",
        json(r#"{ "type": "string" }"#),
    );
    set(
        &mut plain_with_ranges,
        "/collaboration/entities/Note/fields/summary/value",
        json(
            r##"{ "codec": "optionalString", "ranges": { "class": { "value": { "$ref": "#/$defs/ClassName" }, "expand": "end" } } }"##,
        ),
    );
    let message = refusal(plain_with_ranges);
    assert!(
        message.contains("value.ranges is declared by a richText field alone"),
        "{message}"
    );

    let mut declared_twice = rich_summary(RICH_SUMMARY);
    set(
        &mut declared_twice,
        "/$defs/NoteSummaryText",
        json(r#"{ "type": "string" }"#),
    );
    let message = refusal(declared_twice);
    assert!(
        message.contains("$defs.NoteSummaryText is the value of the rich text field"),
        "{message}"
    );

    let mut shared = rich_summary(RICH_SUMMARY);
    set(
        &mut shared,
        "/$defs/NoteDocument/properties/excerpt",
        json(r##"{ "$ref": "#/$defs/NoteSummaryText" }"##),
    );
    set(
        &mut shared,
        "/collaboration/entities/Note/fields/excerpt/value",
        json(RICH_SUMMARY),
    );
    let message = refusal(shared);
    assert!(
        message.contains("names NoteSummaryText, which is the value of the rich text field at"),
        "{message}"
    );

    let mut not_text = rich_summary(RICH_SUMMARY);
    set(
        &mut not_text,
        "/collaboration/entities/Note/fields/summary/storage",
        json(r#"{ "kind": "scalar", "container": "note", "key": "summary" }"#),
    );
    let message = refusal(not_text);
    assert!(
        message.contains("storage.kind is text for richText"),
        "{message}"
    );
}
