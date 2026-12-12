//! A rich text field holds ranges over its text, values of its lines and
//! values embedded in it, and merges each with the text it is in.

use clerkenwell_doc::CollaborationReplica;
use clerkenwell_schema::{
    GeneratedCollaborationConflict, GeneratedCollaborationEntitySpec,
    GeneratedCollaborationFieldSpec, GeneratedCollaborationStorageKind,
    GeneratedCollaborationValueCodec, GeneratedRangeExpand, GeneratedRangeSpec,
    GeneratedRichTextSpec,
};
use serde_json::{json, Value};

static BODY: GeneratedRichTextSpec = GeneratedRichTextSpec {
    ranges: &[
        GeneratedRangeSpec {
            name: "class",
            expand: GeneratedRangeExpand::End,
        },
        GeneratedRangeSpec {
            name: "link",
            expand: GeneratedRangeExpand::None,
        },
    ],
    lines: &["kind"],
    embeds: &["figure"],
};

const fn field(
    path: &'static str,
    storage_kind: GeneratedCollaborationStorageKind,
    container: &'static str,
    key: Option<&'static str>,
    codec: GeneratedCollaborationValueCodec,
    rich_text: Option<&'static GeneratedRichTextSpec>,
) -> GeneratedCollaborationFieldSpec {
    GeneratedCollaborationFieldSpec {
        path,
        storage_kind,
        container: Some(container),
        container_template: None,
        key,
        identity_path: None,
        identity_variable: None,
        order_container: None,
        item_container_template: None,
        metadata_container: None,
        metadata_container_template: None,
        metadata_key: None,
        codec,
        value_schema: None,
        rich_text,
        required: true,
        required_in_parent: true,
        conflict: GeneratedCollaborationConflict::Merge,
        writers: &[],
    }
}

static NOTE_FIELDS: &[GeneratedCollaborationFieldSpec] = &[
    field(
        "note_id",
        GeneratedCollaborationStorageKind::Scalar,
        "note",
        Some("note_id"),
        GeneratedCollaborationValueCodec::String,
        None,
    ),
    field(
        "body",
        GeneratedCollaborationStorageKind::Text,
        "body",
        None,
        GeneratedCollaborationValueCodec::RichText,
        Some(&BODY),
    ),
];

static NOTE_PLAN: GeneratedCollaborationEntitySpec = GeneratedCollaborationEntitySpec {
    name: "Note",
    id_field: "note_id",
    schema_version: 1,
    authoring_projection: "notes.authoringState",
    authoring_document: None,
    authoring_store_params: &[],
    import_mutation: "note.importUpdate",
    root_container: "note",
    fields: NOTE_FIELDS,
};

fn note(body: Value) -> Value {
    json!({ "note_id": "note-1", "body": body })
}

fn replica(body: Value) -> CollaborationReplica {
    CollaborationReplica::from_document(&NOTE_PLAN, &note(body), 1).expect("seed the replica")
}

fn body(replica: &CollaborationReplica) -> Value {
    replica.materialized_document("rev").expect("materialise")["body"].clone()
}

/// Replicas `first` and `second` hold one document and each make an edit;
/// each takes the other's edit.
fn exchange(first: &mut CollaborationReplica, second: &mut CollaborationReplica, base: &str) {
    let from_first = first
        .export_incremental_update_base64(base)
        .expect("export the first edit");
    let from_second = second
        .export_incremental_update_base64(base)
        .expect("export the second edit");
    first
        .adopt_versioned_update_base64(1, &from_second)
        .expect("take the second edit");
    second
        .adopt_versioned_update_base64(1, &from_first)
        .expect("take the first edit");
}

/// Two replicas branched from one holding `body`, writing under peers 2 and 3.
fn pair(body: Value) -> (CollaborationReplica, CollaborationReplica, String) {
    let seed = replica(body);
    let base = seed.accepted_frontier_base64();
    let first = seed.branch(&base, 2).expect("branch the first");
    let second = seed.branch(&base, 3).expect("branch the second");
    (first, second, base)
}

// A rich text written whole reads back as written: its text, its ranges, the
// values of its lines, the first line's among them, and its embedded values.
#[test]
fn a_rich_text_reads_back_as_written() {
    let written = json!({
        "text": "It rained.\nAll night \u{FFFC}.",
        "ranges": [
            { "name": "class", "value": "emphasis", "from": 3, "to": 9 },
            { "name": "link", "value": "weather", "from": 11, "to": 14 },
        ],
        "lines": [
            { "name": "kind", "line": 0, "value": "opening" },
            { "name": "kind", "line": 1, "value": "quotation" },
        ],
        "embeds": [{ "name": "figure", "at": 21, "value": { "asset": "rain.png" } }],
    });

    assert_eq!(body(&replica(written.clone())), written);
}

// A rich text survives being sent as an update: a replica built from another
// replica's operations reads the same ranges, line values and embedded values.
#[test]
fn a_rich_text_reads_back_from_its_operations() {
    let written = json!({
        "text": "It rained.\n\u{FFFC}",
        "ranges": [{ "name": "class", "value": "emphasis", "from": 0, "to": 2 }],
        "lines": [{ "name": "kind", "line": 0, "value": "opening" }],
        "embeds": [{ "name": "figure", "at": 11, "value": "rain.png" }],
    });
    let update = replica(written.clone())
        .export_update_base64()
        .expect("export");

    let rebuilt = CollaborationReplica::from_versioned_update_base64(&NOTE_PLAN, 1, &update)
        .expect("rebuild from the update");

    assert_eq!(body(&rebuilt), written);
}

// Ranges of one name and different values overlap, and each keeps its own
// extent. Ranges of one name and one value that overlap or touch read as one.
#[test]
fn ranges_of_one_name_overlap_by_value_and_join_by_value() {
    let written = json!({
        "text": "It rained all night.",
        "ranges": [
            { "name": "class", "value": "emphasis", "from": 3, "to": 9 },
            { "name": "class", "value": "quotation", "from": 0, "to": 12 },
            { "name": "class", "value": "emphasis", "from": 9, "to": 12 },
            { "name": "class", "value": "emphasis", "from": 10, "to": 16 },
        ],
    });

    assert_eq!(
        body(&replica(written))["ranges"],
        json!([
            { "name": "class", "value": "quotation", "from": 0, "to": 12 },
            { "name": "class", "value": "emphasis", "from": 3, "to": 16 },
        ])
    );
}

// A range set over a word covers the word after text is inserted before the
// word and inside it. A text edit changes the characters alone, and the range
// expands at its end, so text inserted before its start stays outside it.
#[test]
fn a_range_stays_with_its_word_as_text_is_inserted_around_it() {
    let mut replica = replica(json!({
        "text": "It rained.",
        "ranges": [{ "name": "class", "value": "emphasis", "from": 3, "to": 9 }],
    }));
    let frontier = replica.accepted_frontier_base64();
    let edit = replica
        .prepare_text_replacement_at_frontier(
            "body",
            &Default::default(),
            &frontier,
            "It rained.",
            "So It rai-ained.",
            4,
        )
        .expect("prepare the text edit");

    replica
        .adopt_versioned_update_base64(1, &edit)
        .expect("take the text edit");

    assert_eq!(
        body(&replica),
        json!({
            "text": "So It rai-ained.",
            "ranges": [{ "name": "class", "value": "emphasis", "from": 6, "to": 15 }],
        })
    );
}

// Two replicas that set ranges and edit the text concurrently converge on one
// text and one set of ranges, and the range covers the text typed inside it.
#[test]
fn concurrent_ranges_and_text_edits_converge() {
    let (mut first, mut second, base) = pair(json!({ "text": "It rained all night." }));
    first
        .replace_document(&note(json!({
            "text": "It rained all night.",
            "ranges": [{ "name": "class", "value": "emphasis", "from": 3, "to": 9 }],
        })))
        .expect("mark");
    second
        .replace_document(&note(json!({ "text": "So It rai-ained all night." })))
        .expect("type");

    exchange(&mut first, &mut second, &base);

    assert_eq!(body(&first), body(&second));
    assert_eq!(
        body(&first),
        json!({
            "text": "So It rai-ained all night.",
            "ranges": [{ "name": "class", "value": "emphasis", "from": 6, "to": 15 }],
        })
    );
}

// Concurrent ranges of one name and different values both survive: two
// writers who give overlapping text different classes keep both.
#[test]
fn concurrent_ranges_of_different_values_both_survive() {
    let (mut first, mut second, base) = pair(json!({ "text": "It rained all night." }));
    first
        .replace_document(&note(json!({
            "text": "It rained all night.",
            "ranges": [{ "name": "class", "value": "emphasis", "from": 3, "to": 13 }],
        })))
        .expect("emphasise");
    second
        .replace_document(&note(json!({
            "text": "It rained all night.",
            "ranges": [{ "name": "class", "value": "quotation", "from": 0, "to": 9 }],
        })))
        .expect("quote");

    exchange(&mut first, &mut second, &base);

    assert_eq!(body(&first), body(&second));
    assert_eq!(
        body(&first)["ranges"],
        json!([
            { "name": "class", "value": "quotation", "from": 0, "to": 9 },
            { "name": "class", "value": "emphasis", "from": 3, "to": 13 },
        ])
    );
}

// A line's value stays with its line: when another writer inserts a line
// before it, the value moves down with the line.
#[test]
fn a_line_value_moves_with_its_line() {
    let (mut first, mut second, base) = pair(json!({ "text": "It rained.\nAll night." }));
    first
        .replace_document(&note(json!({
            "text": "It rained.\nAll night.",
            "lines": [{ "name": "kind", "line": 1, "value": "quotation" }],
        })))
        .expect("quote the second line");
    second
        .replace_document(&note(json!({ "text": "Then.\nIt rained.\nAll night." })))
        .expect("add a line");

    exchange(&mut first, &mut second, &base);

    assert_eq!(body(&first), body(&second));
    assert_eq!(
        body(&first)["lines"],
        json!([{ "name": "kind", "line": 2, "value": "quotation" }])
    );
}

// Joining two lines keeps the values of the first and drops the second's.
#[test]
fn joining_lines_keeps_the_first_lines_values() {
    let mut replica = replica(json!({
        "text": "It rained.\nAll night.",
        "lines": [
            { "name": "kind", "line": 0, "value": "opening" },
            { "name": "kind", "line": 1, "value": "quotation" },
        ],
    }));
    let mut joined = replica.materialized_document("rev").expect("materialise");
    joined["body"]["text"] = json!("It rained. All night.");
    joined["body"]["lines"] = json!([{ "name": "kind", "line": 0, "value": "opening" }]);

    replica.replace_document(&joined).expect("join");

    assert_eq!(body(&replica), joined["body"]);
}

// An embedded value one writer inserts and the text another writer edits
// around it converge with the value between the same two characters.
#[test]
fn an_embedded_value_stays_between_its_characters() {
    let (mut first, mut second, base) = pair(json!({ "text": "Rain, then sun." }));
    first
        .replace_document(&note(json!({
            "text": "Rain\u{FFFC}, then sun.",
            "embeds": [{ "name": "figure", "at": 4, "value": "rain.png" }],
        })))
        .expect("embed");
    second
        .replace_document(&note(json!({ "text": "Heavy Rain, then hot sun." })))
        .expect("edit around");

    exchange(&mut first, &mut second, &base);

    assert_eq!(body(&first), body(&second));
    assert_eq!(
        body(&first),
        json!({
            "text": "Heavy Rain\u{FFFC}, then hot sun.",
            "embeds": [{ "name": "figure", "at": 10, "value": "rain.png" }],
        })
    );
}

// A deletion that covers an embedded value removes it.
#[test]
fn a_deletion_over_an_embedded_value_removes_it() {
    let mut replica = replica(json!({
        "text": "Rain\u{FFFC}, then sun.",
        "embeds": [{ "name": "figure", "at": 4, "value": "rain.png" }],
    }));

    replica
        .replace_document(&note(json!({ "text": "Rain then sun." })))
        .expect("delete");

    assert_eq!(body(&replica), json!({ "text": "Rain then sun." }));
}

// Replacing an embedded value's value keeps its place.
#[test]
fn an_embedded_value_is_replaced_in_its_place() {
    let mut replica = replica(json!({
        "text": "Rain\u{FFFC}.",
        "embeds": [{ "name": "figure", "at": 4, "value": "rain.png" }],
    }));
    let replaced = json!({
        "text": "Rain\u{FFFC}.",
        "embeds": [{ "name": "figure", "at": 4, "value": "storm.png" }],
    });

    replica
        .replace_document(&note(replaced.clone()))
        .expect("replace");

    assert_eq!(body(&replica), replaced);
}

// A replica refuses a rich text that holds a name its field does not declare,
// a range value that is not a string, a place outside its text, an embedded
// value not at a U+FFFC, and a U+FFFC with no embedded value.
#[test]
fn a_rich_text_outside_its_declarations_is_refused() {
    let refused = [
        json!({ "text": "Rain.", "ranges": [{ "name": "colour", "value": "red", "from": 0, "to": 4 }] }),
        json!({ "text": "Rain.", "ranges": [{ "name": "class", "value": 7, "from": 0, "to": 4 }] }),
        json!({ "text": "Rain.", "ranges": [{ "name": "class", "value": "emphasis", "from": 2, "to": 9 }] }),
        json!({ "text": "Rain.", "ranges": [{ "name": "class", "value": "emphasis", "from": 3, "to": 3 }] }),
        json!({ "text": "Rain.", "lines": [{ "name": "mood", "line": 0, "value": "grey" }] }),
        json!({ "text": "Rain.", "lines": [{ "name": "kind", "line": 1, "value": "quotation" }] }),
        json!({ "text": "Rain.", "embeds": [{ "name": "figure", "at": 1, "value": "rain.png" }] }),
        json!({ "text": "Rain\u{FFFC}.", "embeds": [{ "name": "chart", "at": 4, "value": "rain.png" }] }),
        json!({ "text": "Rain\u{FFFC}." }),
        json!({ "text": "Rain.", "colour": "red" }),
    ];

    for body in refused {
        let refusal = CollaborationReplica::from_document(&NOTE_PLAN, &note(body.clone()), 1);
        assert!(refusal.is_err(), "{body} was not refused");
    }
}

// A rich text field's conflict policy judges a change to its marks alone as a
// change to the field. One writer gives an unchanged text a range while
// another gives it a different range. A `merge` field accepts the edit; an
// `explicit` field refuses it once the other range is accepted, and accepts it
// over the base; and a field that judges agents by `propose` sends an agent's
// range for approval while it accepts a person's.
#[test]
fn the_fields_policy_judges_a_change_to_its_marks() {
    use clerkenwell_doc::conflicting_field_paths;
    use clerkenwell_schema::{ActorKind, GeneratedWriterConflict, GeneratedWriterPolicy};

    let plan = |conflict, writers: &'static [GeneratedWriterConflict]| {
        let fields: &'static [GeneratedCollaborationFieldSpec] = Box::leak(Box::new([
            NOTE_FIELDS[0],
            GeneratedCollaborationFieldSpec {
                conflict,
                writers,
                ..NOTE_FIELDS[1]
            },
        ]));
        GeneratedCollaborationEntitySpec {
            fields,
            ..NOTE_PLAN
        }
    };
    let ranged = |name: &str, value: &str, from: u32, to: u32| {
        note(json!({
            "text": "It rained.",
            "ranges": [{"name": name, "value": value, "from": from, "to": to}]
        }))
    };
    let base = note(json!({"text": "It rained."}));
    let mine = ranged("class", "emphasis", 3, 9);
    let theirs = ranged("link", "weather", 0, 2);
    let judged = |plan: &GeneratedCollaborationEntitySpec, current: &Value, kind| {
        conflicting_field_paths(plan, &base, &mine, current, kind)
    };
    let body = vec!["body".to_string()];

    let merge = plan(GeneratedCollaborationConflict::Merge, &[]);
    assert!(judged(&merge, &theirs, ActorKind::Human).is_empty());

    let explicit = plan(GeneratedCollaborationConflict::Explicit, &[]);
    assert_eq!(judged(&explicit, &theirs, ActorKind::Human), body);
    assert!(judged(&explicit, &base, ActorKind::Human).is_empty());

    let proposed = plan(
        GeneratedCollaborationConflict::Merge,
        &[GeneratedWriterConflict {
            kind: ActorKind::Agent,
            conflict: GeneratedWriterPolicy::Propose,
        }],
    );
    assert_eq!(judged(&proposed, &base, ActorKind::Agent), body);
    assert!(judged(&proposed, &base, ActorKind::Human).is_empty());
}
