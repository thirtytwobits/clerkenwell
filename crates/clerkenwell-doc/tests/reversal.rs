//! The reversal of an edit, prepared against the document a replica holds: a
//! member the edit left alone keeps its value, and a member changed since the
//! edit is judged by its conflict policy.

mod support;

use clerkenwell_doc::{CollaborationReplica, CollaborationReplicaError};
use clerkenwell_notebook::{ActorKind, GeneratedCollaborationEntitySpec};
use serde_json::{json, Value};
use support::*;

/// Rewrites `replica`'s document as `document` and returns the frontier the
/// rewrite leaves.
fn rewrite(replica: &mut CollaborationReplica, document: &Value) -> String {
    replica.replace_document(document).expect("rewrite");
    replica.accepted_frontier_base64()
}

/// What `replica` holds once it adopts the reversal a person prepares of the
/// changes between `before` and `after`. The reversal must conflict with no
/// policy.
fn reversed(
    plan: &'static GeneratedCollaborationEntitySpec,
    replica: &CollaborationReplica,
    before: &str,
    after: &str,
) -> Value {
    let prepared = replica
        .prepare_reversal(before, after, ActorKind::Human, peer())
        .expect("prepare the reversal");
    assert_eq!(prepared.conflicts, Vec::<String>::new());
    let mut adopted = hydrate(plan, &replica.export_update_base64().expect("export"));
    adopted
        .adopt_versioned_update_base64(
            plan.schema_version,
            &prepared
                .update_base64
                .expect("a reversal that changes the document"),
        )
        .expect("adopt the reversal");
    read(&adopted)
}

/// A note's body holding `text`.
fn body(text: &str) -> Value {
    json!({ "$mime": "text/markdown", "value": text })
}

// An edit changes a note's title, its body and its pinned flag, and nothing is
// written after it. Adopting the prepared reversal leaves the document as it
// read before the edit.
#[test]
fn a_reversal_leaves_the_document_as_it_stood_before_the_edit() {
    let mut replica = seed(NOTE, &wire_document(NOTE));
    let (before, earlier) = (replica.accepted_frontier_base64(), read(&replica));
    let mut edited = wire_document(NOTE);
    set(&mut edited, "/title", json!("Retitled"));
    set(&mut edited, "/body", body("Rewritten."));
    set(&mut edited, "/pinned", json!(false));
    let after = rewrite(&mut replica, &edited);

    assert_eq!(reversed(NOTE, &replica, &before, &after), earlier);
}

// An edit changes a note's title. A later edit changes its weight and its
// priority, which the first edit left alone. The reversal of the first edit
// restores the title and keeps the later weight and priority.
#[test]
fn a_reversal_keeps_what_a_later_edit_wrote_to_other_members() {
    let mut replica = seed(NOTE, &wire_document(NOTE));
    let before = replica.accepted_frontier_base64();
    let retitled = with(&wire_document(NOTE), "/title", json!("Retitled"));
    let after = rewrite(&mut replica, &retitled);
    let mut later = retitled.clone();
    set(&mut later, "/weight", json!(9.5));
    set(&mut later, "/priority", json!(7));
    rewrite(&mut replica, &later);

    let document = reversed(NOTE, &replica, &before, &after);

    assert_eq!(document["title"], wire_document(NOTE)["title"]);
    assert_eq!(document["weight"], json!(9.5));
    assert_eq!(document["priority"], json!(7));
}

// A note's body is a `merge` member. An edit appends a sentence to the body
// and a later edit appends another after it. The reversal of the first edit
// removes the first sentence and keeps the second.
#[test]
fn a_reversal_of_text_keeps_the_text_written_since() {
    let seeded = with(&wire_document(NOTE), "/body", body("Seeded."));
    let mut replica = seed(NOTE, &seeded);
    let before = replica.accepted_frontier_base64();
    let after = rewrite(
        &mut replica,
        &with(&seeded, "/body", body("Seeded. First.")),
    );
    rewrite(
        &mut replica,
        &with(&seeded, "/body", body("Seeded. First. Second.")),
    );

    let document = reversed(NOTE, &replica, &before, &after);

    assert_eq!(document["body"], body("Seeded. Second."));
}

// A note's tags are a `merge` member holding an ordered list. An edit adds a
// tag and a later edit adds another. The reversal of the first edit removes
// the first tag and keeps the second.
#[test]
fn a_reversal_of_a_list_keeps_the_values_added_since() {
    let seeded = with(&wire_document(NOTE), "/tags", json!(["seeded"]));
    let mut replica = seed(NOTE, &seeded);
    let before = replica.accepted_frontier_base64();
    let after = rewrite(
        &mut replica,
        &with(&seeded, "/tags", json!(["seeded", "first"])),
    );
    rewrite(
        &mut replica,
        &with(&seeded, "/tags", json!(["seeded", "first", "second"])),
    );

    let document = reversed(NOTE, &replica, &before, &after);

    assert_eq!(document["tags"], json!(["seeded", "second"]));
}

// A note's weight is a `lastWriterWins` member. An edit changes the weight
// and a later edit changes it again. The reversal of the first edit leaves
// the weight the note held before the first edit.
#[test]
fn a_reversal_of_a_last_writer_wins_member_changed_since_takes_its_earlier_value() {
    let seeded = with(&wire_document(NOTE), "/weight", json!(1.0));
    let mut replica = seed(NOTE, &seeded);
    let before = replica.accepted_frontier_base64();
    let after = rewrite(&mut replica, &with(&seeded, "/weight", json!(2.0)));
    rewrite(&mut replica, &with(&seeded, "/weight", json!(3.0)));

    let document = reversed(NOTE, &replica, &before, &after);

    assert_eq!(document["weight"], json!(1.0));
}

// A note's title is an `explicit` member. An edit changes the title and a
// later edit changes it again. The reversal of the first edit is refused: it
// names the title as the conflict and prepares no update.
#[test]
fn a_reversal_of_an_explicit_member_changed_since_is_refused() {
    let mut replica = seed(NOTE, &wire_document(NOTE));
    let before = replica.accepted_frontier_base64();
    let after = rewrite(
        &mut replica,
        &with(&wire_document(NOTE), "/title", json!("First")),
    );
    rewrite(
        &mut replica,
        &with(&wire_document(NOTE), "/title", json!("Second")),
    );

    let prepared = replica
        .prepare_reversal(&before, &after, ActorKind::Human, peer())
        .expect("prepare the reversal");

    assert_eq!(prepared.conflicts, vec!["title".to_string()]);
    assert_eq!(prepared.update_base64, None);
}

// A note's status is `explicit`, and `immutable` to an agent. A person's edit
// changes the status. The reversal an agent prepares is refused and names the
// status; the reversal a person prepares is not.
#[test]
fn a_reversal_is_judged_by_the_policy_for_the_kind_of_writer_that_prepares_it() {
    let mut replica = seed(NOTE, &wire_document(NOTE));
    let before = replica.accepted_frontier_base64();
    let after = rewrite(
        &mut replica,
        &with(&wire_document(NOTE), "/status", json!("published")),
    );

    let by_agent = replica
        .prepare_reversal(&before, &after, ActorKind::Agent, peer())
        .expect("prepare the agent's reversal");
    let by_person = replica
        .prepare_reversal(&before, &after, ActorKind::Human, peer())
        .expect("prepare the person's reversal");

    assert_eq!(by_agent.conflicts, vec!["status".to_string()]);
    assert_eq!(by_agent.update_base64, None);
    assert_eq!(by_person.conflicts, Vec::<String>::new());
    assert!(by_person.update_base64.is_some());
}

// An edit changes a note's weight and a later edit sets the weight back.
// The reversal of the first edit has nothing to change: it conflicts with no
// policy and prepares no update.
#[test]
fn a_reversal_that_changes_nothing_prepares_no_update() {
    let seeded = with(&wire_document(NOTE), "/weight", json!(1.0));
    let mut replica = seed(NOTE, &seeded);
    let before = replica.accepted_frontier_base64();
    let after = rewrite(&mut replica, &with(&seeded, "/weight", json!(2.0)));
    rewrite(&mut replica, &seeded);

    let prepared = replica
        .prepare_reversal(&before, &after, ActorKind::Human, peer())
        .expect("prepare the reversal");

    assert_eq!(prepared.conflicts, Vec::<String>::new());
    assert_eq!(prepared.update_base64, None);
}

// Two successive edits each change a note's body, its weight and its title.
// The reversal of the second edit is adopted, and then the reversal of the
// first is prepared against the replica that holds the first reversal. The
// document then reads as it did before the first edit.
#[test]
fn reversals_of_successive_edits_of_one_member_leave_it_as_it_first_stood() {
    let seeded = with(&wire_document(NOTE), "/body", body("Seeded."));
    let mut replica = seed(NOTE, &seeded);
    let (start, earlier) = (replica.accepted_frontier_base64(), read(&replica));
    let mut first = seeded.clone();
    set(&mut first, "/body", body("Seeded. First."));
    set(&mut first, "/weight", json!(2.0));
    set(&mut first, "/title", json!("First"));
    let middle = rewrite(&mut replica, &first);
    let mut second = first.clone();
    set(&mut second, "/body", body("Seeded. First. Second."));
    set(&mut second, "/weight", json!(3.0));
    set(&mut second, "/title", json!("Second"));
    let end = rewrite(&mut replica, &second);

    let newer = replica
        .prepare_reversal(&middle, &end, ActorKind::Human, peer())
        .expect("prepare the newer reversal");
    replica
        .adopt_versioned_update_base64(
            NOTE.schema_version,
            &newer.update_base64.expect("the newer reversal"),
        )
        .expect("adopt the newer reversal");

    assert_eq!(reversed(NOTE, &replica, &start, &middle), earlier);
}

// An edit moves a card to the front of its column, and a later edit adds a
// card to the column's end. The reversal of the move puts the moved card
// back where it stood and keeps the added card.
#[test]
fn a_reversal_of_a_keyed_items_move_keeps_an_item_added_since() {
    let mut replica = seed(BOARD, &board());
    let before = replica.accepted_frontier_base64();
    let mut moved = board();
    items_mut(&mut moved, "/columns/0/cards").swap(0, 1);
    let after = rewrite(&mut replica, &moved);
    let mut grown = moved.clone();
    items_mut(&mut grown, "/columns/0/cards").push(card("ship", "Ship"));
    rewrite(&mut replica, &grown);

    let document = reversed(BOARD, &replica, &before, &after);

    assert_eq!(
        identities(&document, "/columns/0/cards", "card_id"),
        ["draft", "review", "ship"]
    );
}

// An edit removes a card, and a later edit changes the name of the board.
// The reversal of the removal restores the card with the members it held and
// keeps the board's later name.
#[test]
fn a_reversal_of_a_keyed_items_removal_restores_the_item() {
    let mut replica = seed(BOARD, &board());
    let (before, earlier) = (replica.accepted_frontier_base64(), read(&replica));
    let mut removed = board();
    items_mut(&mut removed, "/columns/0/cards").remove(0);
    let after = rewrite(&mut replica, &removed);
    rewrite(&mut replica, &with(&removed, "/name", json!("Renamed")));

    let document = reversed(BOARD, &replica, &before, &after);

    assert_eq!(document["columns"], earlier["columns"]);
    assert_eq!(document["name"], json!("Renamed"));
}

// An edit adds a card, and a later edit adds another card to the same
// column. The reversal of the first edit removes the card the first edit
// added and keeps the card added since.
#[test]
fn a_reversal_of_a_keyed_items_addition_removes_the_item() {
    let mut replica = seed(BOARD, &board());
    let before = replica.accepted_frontier_base64();
    let mut grown = board();
    items_mut(&mut grown, "/columns/0/cards").push(card("ship", "Ship"));
    let after = rewrite(&mut replica, &grown);
    items_mut(&mut grown, "/columns/0/cards").push(card("announce", "Announce"));
    rewrite(&mut replica, &grown);

    let document = reversed(BOARD, &replica, &before, &after);

    assert_eq!(
        identities(&document, "/columns/0/cards", "card_id"),
        ["draft", "review", "announce"]
    );
}

// An edit moves an outline's item beneath another parent, and a later edit
// moves a different item. The reversal of the first move puts its item back
// beneath the parent it had and keeps the later move.
#[test]
fn a_reversal_of_a_trees_move_keeps_a_move_made_since() {
    let seeded = outline(&[
        ("a", None),
        ("a1", Some("a")),
        ("b", None),
        ("b1", Some("b")),
    ]);
    let mut replica = seed(OUTLINE, &seeded);
    let before = replica.accepted_frontier_base64();
    let first = outline(&[
        ("a", None),
        ("b", None),
        ("b1", Some("b")),
        ("a1", Some("b")),
    ]);
    let after = rewrite(&mut replica, &first);
    let second = outline(&[
        ("a", None),
        ("b1", Some("a")),
        ("b", None),
        ("a1", Some("b")),
    ]);
    rewrite(&mut replica, &second);

    let document = reversed(OUTLINE, &replica, &before, &after);

    let mut places = outline_places(&document);
    places.sort();
    assert_eq!(
        places,
        [
            ("a".to_string(), None),
            ("a1".to_string(), Some("a".to_string())),
            ("b".to_string(), None),
            ("b1".to_string(), Some("a".to_string())),
        ]
    );
}

// An item's parent is a `lastWriterWins` member. Two successive edits each
// move the same item of an outline. The reversal of the second move is
// adopted, and the reversal of the first is prepared against the replica
// that holds the first reversal. The outline then reads as it first did.
#[test]
fn reversals_of_successive_moves_of_one_item_leave_it_where_it_first_stood() {
    let seeded = outline(&[("a", None), ("b", None), ("c", None), ("x", Some("a"))]);
    let mut replica = seed(OUTLINE, &seeded);
    let (start, earlier) = (replica.accepted_frontier_base64(), read(&replica));
    let middle = rewrite(
        &mut replica,
        &outline(&[("a", None), ("b", None), ("x", Some("b")), ("c", None)]),
    );
    let end = rewrite(
        &mut replica,
        &outline(&[("a", None), ("b", None), ("c", None), ("x", Some("c"))]),
    );

    let newer = replica
        .prepare_reversal(&middle, &end, ActorKind::Human, peer())
        .expect("prepare the newer reversal");
    replica
        .adopt_versioned_update_base64(
            OUTLINE.schema_version,
            &newer.update_base64.expect("the newer reversal"),
        )
        .expect("adopt the newer reversal");

    assert_eq!(reversed(OUTLINE, &replica, &start, &middle), earlier);
}

// The reversal's update holds only operations made from the replica's
// accepted frontier, under the peer the preparation is given: a replica at
// that frontier adopts it, and the peer is the update's only writer.
#[test]
fn a_reversal_is_written_at_the_accepted_frontier_under_its_peer() {
    let mut replica = seed(NOTE, &wire_document(NOTE));
    let before = replica.accepted_frontier_base64();
    let after = rewrite(
        &mut replica,
        &with(&wire_document(NOTE), "/weight", json!(4.0)),
    );
    rewrite(
        &mut replica,
        &with(&wire_document(NOTE), "/weight", json!(5.0)),
    );
    let writer = peer();

    let prepared = replica
        .prepare_reversal(&before, &after, ActorKind::Human, writer)
        .expect("prepare the reversal");

    let update = prepared.update_base64.expect("a reversal");
    assert_eq!(
        CollaborationReplica::peers_in_update(&update).expect("the update's peers"),
        [writer]
    );
    let mut adopted = hydrate(NOTE, &replica.export_update_base64().expect("export"));
    adopted
        .adopt_versioned_update_base64(NOTE.schema_version, &update)
        .expect("adopt the reversal");
    assert_eq!(read(&adopted)["weight"], wire_document(NOTE)["weight"]);
}

// A frontier the replica's history does not hold names no change to reverse.
#[test]
fn a_reversal_between_frontiers_the_history_does_not_hold_is_refused() {
    let mut replica = seed(NOTE, &wire_document(NOTE));
    let before = replica.accepted_frontier_base64();
    rewrite(
        &mut replica,
        &with(&wire_document(NOTE), "/weight", json!(4.0)),
    );
    let mut stranger = seed(NOTE, &wire_document(NOTE));
    let unknown = rewrite(
        &mut stranger,
        &with(&wire_document(NOTE), "/weight", json!(6.0)),
    );

    let refused = replica.prepare_reversal(&before, &unknown, ActorKind::Human, peer());

    assert!(matches!(
        refused,
        Err(CollaborationReplicaError::UnknownFrontier)
    ));
}
