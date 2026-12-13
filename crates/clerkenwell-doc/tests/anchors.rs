//! Anchors in a text field: an anchor names a place in one text and resolves
//! to the offset the place has after edits before it.
//!
//! Each test seeds a note and edits its `summary` text by replacing the whole
//! document, which writes the edits between the two texts. Offsets count
//! UTF-16 code units.

mod support;

use std::collections::HashMap;

use clerkenwell_doc::{CollaborationReplica, CollaborationReplicaError, TextAffinity, TextPlace};
use serde_json::{json, Value};
use support::*;

const FIELD: &str = "summary";

fn no_identities() -> HashMap<String, String> {
    HashMap::new()
}

fn note_with_summary(summary: &str) -> CollaborationReplica {
    seed(
        NOTE,
        &with(&wire_document(NOTE), "/summary", json!(summary)),
    )
}

/// Replaces `replica`'s summary with `summary`.
fn write(replica: &mut CollaborationReplica, summary: &str) {
    let document = with(&read(replica), "/summary", json!(summary));
    replica
        .replace_document(&document)
        .expect("the summary is written");
}

fn anchor(replica: &CollaborationReplica, offset: usize, affinity: TextAffinity) -> String {
    replica
        .text_anchor(FIELD, &no_identities(), offset, affinity)
        .expect("an anchor")
}

fn resolve(replica: &CollaborationReplica, anchor: &str) -> Option<TextPlace> {
    replica
        .resolve_text_anchor(FIELD, &no_identities(), anchor)
        .expect("the anchor resolves")
}

fn utf16(text: &str) -> usize {
    text.encode_utf16().count()
}

fn kept(offset: usize) -> Option<TextPlace> {
    Some(TextPlace {
        offset,
        deleted: false,
    })
}

// An anchor follows the character it holds to as text is inserted and deleted
// before it. The text holds characters of two UTF-16 code units and a
// combining mark before the place, and the edits insert and delete such
// characters; the anchor of each affinity at the place before "after" resolves
// to the place before "after" in the edited text.
#[test]
fn an_anchor_follows_its_character_through_edits_before_it() {
    let original = "before 🦊 e\u{301} after";
    let edited = "new 🐈 e\u{301} after";
    for affinity in [TextAffinity::Before, TextAffinity::After] {
        let mut replica = note_with_summary(original);
        let made = anchor(&replica, utf16("before 🦊 e\u{301} "), affinity);

        write(&mut replica, edited);

        assert_eq!(
            resolve(&replica, &made),
            kept(utf16("new 🐈 e\u{301} ")),
            "{affinity:?}"
        );
    }
}

// Text inserted at an anchor's place goes on the side of the anchor away from
// the character the anchor holds to. Anchors of each affinity are made at the
// place between "Rain" and " fell.", and "y" is inserted there.
#[test]
fn text_inserted_at_an_anchor_goes_on_the_side_away_from_its_character() {
    let mut replica = note_with_summary("Rain fell.");
    let before = anchor(&replica, 4, TextAffinity::Before);
    let after = anchor(&replica, 4, TextAffinity::After);

    write(&mut replica, "Rainy fell.");

    assert_eq!(resolve(&replica, &before), kept(4));
    assert_eq!(resolve(&replica, &after), kept(5));
}

// An anchor whose character is deleted resolves to where the character was,
// and reports the deletion. "fell" is deleted from "Rain fell." after anchors
// are made holding to its first character from before and to its last from
// after.
#[test]
fn an_anchor_whose_character_is_deleted_resolves_to_where_it_was() {
    let mut replica = note_with_summary("Rain fell.");
    let at_start = anchor(&replica, 5, TextAffinity::After);
    let at_end = anchor(&replica, 9, TextAffinity::Before);

    write(&mut replica, "Rain .");

    let deleted = Some(TextPlace {
        offset: 5,
        deleted: true,
    });
    assert_eq!(resolve(&replica, &at_start), deleted);
    assert_eq!(resolve(&replica, &at_end), deleted);
}

// An anchor at the start of a text that holds to the character before it stays
// at the start, and one at the end that holds to the character after it stays
// at the end, as text is inserted at each.
#[test]
fn anchors_at_the_start_and_end_of_a_text_stay_there() {
    let mut replica = note_with_summary("Rain fell.");
    let start = anchor(&replica, 0, TextAffinity::Before);
    let end = anchor(&replica, utf16("Rain fell."), TextAffinity::After);

    write(&mut replica, "The Rain fell. All night.");

    assert_eq!(resolve(&replica, &start), kept(0));
    assert_eq!(
        resolve(&replica, &end),
        kept(utf16("The Rain fell. All night."))
    );
}

// In an empty text, an anchor that holds to the character before its place
// stays at the start, and one that holds to the character after it stays at
// the end, as text is written into the text.
#[test]
fn anchors_in_an_empty_text_stay_at_its_start_and_end() {
    let mut replica = note_with_summary("");
    let start = anchor(&replica, 0, TextAffinity::Before);
    let end = anchor(&replica, 0, TextAffinity::After);

    write(&mut replica, "Rain fell.");

    assert_eq!(resolve(&replica, &start), kept(0));
    assert_eq!(resolve(&replica, &end), kept(utf16("Rain fell.")));
}

// An anchor stored as a value of another document and read back resolves as
// the anchor that was made does, in a replica that loaded the document's
// history from an export.
#[test]
fn an_anchor_stored_and_read_back_resolves_in_another_replica() {
    let mut replica = note_with_summary("Rain fell.");
    let made = anchor(&replica, 5, TextAffinity::After);
    let stored = serde_json::to_string(&json!({ "anchor": made })).expect("stored");
    write(&mut replica, "The rain fell.");
    let loaded = hydrate(NOTE, &replica.export_update_base64().expect("export"));

    let read: Value = serde_json::from_str(&stored).expect("read back");
    let read = read["anchor"].as_str().expect("the anchor");

    assert_eq!(resolve(&loaded, read), resolve(&replica, &made));
    assert_eq!(resolve(&loaded, read), kept(9));
}

// An anchor made in another incarnation of a document resolves to no place:
// a note seeded apart from the first holds the same text under a history of
// its own.
#[test]
fn an_anchor_of_another_incarnation_resolves_to_no_place() {
    let first = note_with_summary("Rain fell.");
    let second = note_with_summary("Rain fell.");
    let made = anchor(&first, 5, TextAffinity::After);

    assert_eq!(resolve(&second, &made), None);
}

// A place past the end of the text, or between the two code units of one
// character, is no place for an anchor.
#[test]
fn an_anchor_is_refused_at_an_offset_that_is_no_place_in_the_text() {
    let replica = note_with_summary("a🦊");
    for offset in [2, 4] {
        let made = replica.text_anchor(FIELD, &no_identities(), offset, TextAffinity::After);

        assert!(
            matches!(made, Err(CollaborationReplicaError::InvalidOffset { .. })),
            "{offset}: {made:?}"
        );
    }
}

// An anchor of another text field, and a value that is no anchor, are refused.
#[test]
fn an_anchor_of_another_text_or_no_anchor_is_refused() {
    let replica = note_with_summary("Rain fell.");
    let made = anchor(&replica, 5, TextAffinity::After);
    let excerpt = replica
        .text_anchor("excerpt", &no_identities(), 0, TextAffinity::After)
        .expect("an anchor in the excerpt");

    for anchor in [excerpt.as_str(), "not an anchor", ""] {
        let resolved = replica.resolve_text_anchor(FIELD, &no_identities(), anchor);

        assert!(
            matches!(resolved, Err(CollaborationReplicaError::InvalidAnchor(_))),
            "{anchor}: {resolved:?}"
        );
    }
    assert_eq!(resolve(&replica, &made), kept(5));
}
