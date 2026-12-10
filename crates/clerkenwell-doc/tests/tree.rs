//! A tree's items: each names its parent, a move takes the items beneath an
//! item with it, and concurrent moves converge on one tree.

mod support;

use clerkenwell_doc::CollaborationReplicaError;
use serde_json::{json, Value};
use support::*;

/// `places` as `outline_places` reports them.
fn places(places: &[(&str, Option<&str>)]) -> Vec<(String, Option<String>)> {
    places
        .iter()
        .map(|(item, parent)| (item.to_string(), parent.map(str::to_string)))
        .collect()
}

/// `document` with the item `item_id` beneath `parent`, or a root item.
fn moved(document: &Value, item_id: &str, parent: Option<&str>) -> Value {
    let mut moved = document.clone();
    let item = items_mut(&mut moved, "/items")
        .iter_mut()
        .find(|item| item["item_id"] == item_id)
        .unwrap_or_else(|| panic!("an item {item_id}"));
    match parent {
        Some(parent) => item["parent_id"] = json!(parent),
        None => remove_member(item, "parent_id"),
    }
    moved
}

fn remove_member(item: &mut Value, member: &str) {
    item.as_object_mut().expect("an item").remove(member);
}

/// `document` without the items `removed` names.
fn without(document: &Value, removed: &[&str]) -> Value {
    let mut edited = document.clone();
    items_mut(&mut edited, "/items")
        .retain(|item| !removed.contains(&item["item_id"].as_str().expect("an identity")));
    edited
}

/// The item `item_id` of `document`.
fn item<'a>(document: &'a Value, item_id: &str) -> &'a Value {
    items(document, "/items")
        .iter()
        .find(|item| item["item_id"] == item_id)
        .unwrap_or_else(|| panic!("an item {item_id} in {document}"))
}

/// Requires every item of `document` to follow the item it names as its
/// parent, which is the form a tree reads back in and holds no cycle.
fn assert_parents_first(document: &Value) {
    let mut seen = Vec::new();
    for (item, parent) in outline_places(document) {
        if let Some(parent) = &parent {
            assert!(
                seen.contains(parent),
                "{item} precedes {parent}: {document}"
            );
        }
        assert!(!seen.contains(&item), "{item} repeats: {document}");
        seen.push(item);
    }
}

// A tree is written as a list of items in any order, each naming its parent,
// and the items of one parent take the order the list gives them. It reads
// back with each item before the items beneath it, both from the replica that
// wrote it and from a replica hydrated with the writer's history.
#[test]
fn a_tree_reads_back_each_item_before_the_items_beneath_it() {
    let written = outline(&[
        ("b1", Some("b")),
        ("a1", Some("a")),
        ("a", None),
        ("a1x", Some("a1")),
        ("a2", Some("a")),
        ("b", None),
    ]);

    let replica = seed(OUTLINE, &written);

    let expected = places(&[
        ("a", None),
        ("a1", Some("a")),
        ("a1x", Some("a1")),
        ("a2", Some("a")),
        ("b", None),
        ("b1", Some("b")),
    ]);
    assert_eq!(outline_places(&read(&replica)), expected);
    assert_eq!(outline_places(&reread(OUTLINE, &replica)), expected);
    for written in items(&written, "/items") {
        let item_id = written["item_id"].as_str().expect("an identity");
        assert_eq!(item(&read(&replica), item_id), written, "{item_id}");
    }
}

// A move names the item's new parent. The item keeps its identity and every
// member it held, and each item beneath it stays beneath it. The members are
// set to values no other item holds so that a swapped or recreated item shows.
#[test]
fn a_moved_item_keeps_its_identity_its_fields_and_the_items_beneath_it() {
    let mut base = outline(&[
        ("a", None),
        ("a1", Some("a")),
        ("a1x", Some("a1")),
        ("a2", Some("a")),
        ("b", None),
        ("b1", Some("b")),
    ]);
    for item in items_mut(&mut base, "/items") {
        if item["item_id"] == "a" {
            item["done"] = json!(true);
            item["note"] = json!("Kept through the move");
        }
    }
    let mut replica = seed(OUTLINE, &base);

    let edited = moved(&base, "a", Some("b1"));
    replica.replace_document(&edited).expect("move");

    let after = read(&replica);
    assert_eq!(
        outline_places(&after),
        places(&[
            ("b", None),
            ("b1", Some("b")),
            ("a", Some("b1")),
            ("a1", Some("a")),
            ("a1x", Some("a1")),
            ("a2", Some("a")),
        ])
    );
    assert_eq!(
        outline_places(&reread(OUTLINE, &replica)),
        outline_places(&after)
    );
    for expected in items(&edited, "/items") {
        let item_id = expected["item_id"].as_str().expect("an identity");
        assert_eq!(item(&after, item_id), expected, "{item_id}");
    }
}

// One writer moves an item while another, from the same base, edits the text
// of that item and of an item beneath it. The merged document holds the move
// and both edits: a move rewrites neither the item nor the items beneath it.
#[test]
fn a_concurrent_edit_to_a_moved_item_and_to_an_item_beneath_it_survives_the_move() {
    let base = outline(&[("a", None), ("a1", Some("a")), ("b", None)]);
    let one = moved(&base, "a", Some("b"));
    let mut two = base.clone();
    two["items"][0]["text"] = json!("Text of a, edited");
    two["items"][1]["text"] = json!("Text of a1, edited");

    let merged = converge(OUTLINE, &base, &one, &two);

    assert_eq!(
        outline_places(&merged),
        places(&[("b", None), ("a", Some("b")), ("a1", Some("a"))])
    );
    assert_eq!(item(&merged, "a")["text"], "Text of a, edited");
    assert_eq!(item(&merged, "a1")["text"], "Text of a1, edited");
}

// Two writers move one item beneath different parents from the same base.
// Both import orders give one document, in which the item is beneath exactly
// one of the two parents and the item beneath it is still beneath it.
#[test]
fn concurrent_moves_of_one_item_beneath_different_parents_converge_on_one_parent() {
    let base = outline(&[("a", None), ("b", None), ("c", None), ("c1", Some("c"))]);
    let one = moved(&base, "c", Some("a"));
    let two = moved(&base, "c", Some("b"));

    let merged = converge(OUTLINE, &base, &one, &two);

    assert_parents_first(&merged);
    let merged = outline_places(&merged);
    assert_eq!(merged.len(), 4, "{merged:?}");
    let parent = merged
        .iter()
        .find(|(item, _)| item == "c")
        .and_then(|(_, parent)| parent.clone())
        .expect("c is beneath a parent");
    assert!(parent == "a" || parent == "b", "{merged:?}");
    assert!(merged.contains(&("c1".to_string(), Some("c".to_string()))));
}

// Two writers each move an item beneath the other's from the same base, which
// together would make each item the other's ancestor. Both import orders give
// one document that holds every item once, each after its parent, so that one
// of the two moves took effect and no item is its own ancestor.
#[test]
fn concurrent_moves_of_two_items_beneath_each_other_converge_without_a_cycle() {
    let base = outline(&[
        ("a", None),
        ("a1", Some("a")),
        ("b", None),
        ("b1", Some("b")),
    ]);
    let one = moved(&base, "a", Some("b1"));
    let two = moved(&base, "b", Some("a1"));

    let merged = converge(OUTLINE, &base, &one, &two);

    assert_parents_first(&merged);
    let sorted = |document: &Value| {
        let mut places = outline_places(document);
        places.sort();
        places
    };
    assert!(
        sorted(&merged) == sorted(&one) || sorted(&merged) == sorted(&two),
        "{merged}"
    );
    // The merged tree is one a writer can write back.
    seed(OUTLINE, &merged);
}

// The items of one parent hold the order the document lists them in, and a
// reordering reads back from the writer and from its history.
#[test]
fn the_items_of_one_parent_read_back_in_the_order_written() {
    let base = outline(&[
        ("a", None),
        ("x1", Some("a")),
        ("x2", Some("a")),
        ("x3", Some("a")),
        ("b", None),
    ]);
    let mut replica = seed(OUTLINE, &base);
    let reordered = outline(&[
        ("b", None),
        ("a", None),
        ("x3", Some("a")),
        ("x1", Some("a")),
        ("x2", Some("a")),
    ]);

    replica.replace_document(&reordered).expect("reorder");

    assert_eq!(outline_places(&read(&replica)), outline_places(&reordered));
    assert_eq!(
        outline_places(&reread(OUTLINE, &replica)),
        outline_places(&reordered)
    );
}

// Two writers reorder different items of one parent from the same base: one
// takes an item from one end of the order to the other, the other swaps two
// items in the middle. The merged order holds both changes in each direction,
// so a reordering moves the items that change place and leaves the others
// where a concurrent writer put them.
#[test]
fn concurrent_reorderings_of_different_items_of_one_parent_both_survive() {
    let order = |children: [&str; 5]| {
        let mut items = vec![("a", None)];
        items.extend(children.into_iter().map(|child| (child, Some("a"))));
        outline(&items)
    };
    let base = order(["x1", "x2", "x3", "x4", "x5"]);
    let swapped = order(["x1", "x2", "x4", "x3", "x5"]);
    for (one, both) in [
        (
            order(["x5", "x1", "x2", "x3", "x4"]),
            order(["x5", "x1", "x2", "x4", "x3"]),
        ),
        (
            order(["x2", "x3", "x4", "x5", "x1"]),
            order(["x2", "x4", "x3", "x5", "x1"]),
        ),
    ] {
        let merged = converge(OUTLINE, &base, &one, &swapped);

        assert_eq!(outline_places(&merged), outline_places(&both));
    }
}

// Concurrent additions beneath one parent both survive, each once, and an
// item added beneath a new item arrives beneath it.
#[test]
fn concurrent_additions_beneath_one_parent_both_survive_once() {
    let base = outline(&[("a", None), ("a1", Some("a"))]);
    let mut one = base.clone();
    items_mut(&mut one, "/items").push(outline_item("one", Some("a")));
    items_mut(&mut one, "/items").push(outline_item("one-child", Some("one")));
    let mut two = base.clone();
    items_mut(&mut two, "/items").push(outline_item("two", Some("a")));

    let merged = converge(OUTLINE, &base, &one, &two);

    assert_parents_first(&merged);
    let merged = outline_places(&merged);
    assert_eq!(merged.len(), 5, "{merged:?}");
    for expected in places(&[
        ("a1", Some("a")),
        ("one", Some("a")),
        ("one-child", Some("one")),
        ("two", Some("a")),
    ]) {
        assert!(merged.contains(&expected), "{expected:?} in {merged:?}");
    }
}

// A document that leaves out an item and the items beneath it removes them
// all, and an item the same edit moves out from beneath a removed item
// remains.
#[test]
fn removing_an_item_removes_the_items_beneath_it_that_the_edit_does_not_move_out() {
    let base = outline(&[
        ("a", None),
        ("a1", Some("a")),
        ("a1x", Some("a1")),
        ("a2", Some("a")),
        ("b", None),
    ]);
    let mut replica = seed(OUTLINE, &base);

    let edited = moved(&without(&base, &["a", "a1"]), "a1x", Some("b"));
    let edited = without(&edited, &["a2"]);
    replica.replace_document(&edited).expect("remove");

    let expected = places(&[("b", None), ("a1x", Some("b"))]);
    assert_eq!(outline_places(&read(&replica)), expected);
    assert_eq!(outline_places(&reread(OUTLINE, &replica)), expected);
}

// One writer removes an item and the items beneath it while another, from the
// same base, moves one of those items beneath an item that remains. The
// merged document holds the moved item where the second writer put it: a
// removal takes the items that are beneath the removed item when it merges.
#[test]
fn an_item_moved_out_concurrently_survives_the_removal_of_its_parent() {
    let base = outline(&[
        ("a", None),
        ("a1", Some("a")),
        ("a2", Some("a")),
        ("b", None),
    ]);
    let one = without(&base, &["a", "a1", "a2"]);
    let two = moved(&base, "a1", Some("b"));

    let merged = converge(OUTLINE, &base, &one, &two);

    assert_eq!(
        outline_places(&merged),
        places(&[("b", None), ("a1", Some("b"))])
    );
    assert_eq!(item(&merged, "a1")["text"], "Text of a1");
}

// An item added beneath an item that another writer removes concurrently is
// removed with it, in both import orders.
#[test]
fn an_item_added_beneath_a_concurrently_removed_item_is_removed_with_it() {
    let base = outline(&[("a", None), ("b", None)]);
    let one = without(&base, &["a"]);
    let mut two = base.clone();
    items_mut(&mut two, "/items").push(outline_item("a1", Some("a")));

    let merged = converge(OUTLINE, &base, &one, &two);

    assert_eq!(outline_places(&merged), places(&[("b", None)]));
}

// A tree whose item names a parent the tree does not hold, names itself, or
// is beneath an item that is beneath it is refused, both as a new document and
// as an edit, and a refused edit leaves the replica as it was.
#[test]
fn a_tree_with_a_missing_parent_or_a_cycle_is_refused() {
    let base = outline(&[("a", None), ("a1", Some("a")), ("b", None)]);
    for (name, invalid) in [
        ("a missing parent", moved(&base, "b", Some("absent"))),
        ("its own parent", moved(&base, "b", Some("b"))),
        ("a cycle", moved(&base, "a", Some("a1"))),
    ] {
        let mut replica = seed(OUTLINE, &base);
        let before = read(&replica);

        let refused = replica.replace_document(&invalid);

        assert!(
            matches!(refused, Err(CollaborationReplicaError::InvalidField { .. })),
            "{name}: {refused:?}"
        );
        assert_eq!(read(&replica), before, "{name}");
        assert!(
            clerkenwell_doc::CollaborationReplica::from_document(OUTLINE, &invalid, peer())
                .is_err(),
            "{name}"
        );
    }
}

// Two writers each add an item with one identity from the same base, each
// with an item of its own beneath it. Both import orders give one document
// that holds the identity once, with both of the items beneath it. A writer
// then moves the item, and it reads back beneath its new parent with both
// items still beneath it.
#[test]
fn concurrent_additions_of_one_identity_read_back_as_one_item() {
    let base = outline(&[("a", None)]);
    let added = |child: &str| {
        let mut added = base.clone();
        items_mut(&mut added, "/items").push(outline_item("x", None));
        items_mut(&mut added, "/items").push(outline_item(child, Some("x")));
        added
    };

    let (mut writer, reverse) = merged_replicas(OUTLINE, &base, &[added("x-one"), added("x-two")]);

    let merged = read(&writer);
    assert_eq!(merged, read(&reverse), "both import orders converge");
    assert_parents_first(&merged);
    let held = outline_places(&merged);
    assert_eq!(held.len(), 4, "{held:?}");
    for expected in places(&[("x", None), ("x-one", Some("x")), ("x-two", Some("x"))]) {
        assert!(held.contains(&expected), "{expected:?} in {held:?}");
    }

    writer
        .replace_document(&moved(&merged, "x", Some("a")))
        .expect("move");

    let after = outline_places(&read(&writer));
    assert_eq!(after.len(), 4, "{after:?}");
    for expected in places(&[
        ("a", None),
        ("x", Some("a")),
        ("x-one", Some("x")),
        ("x-two", Some("x")),
    ]) {
        assert!(after.contains(&expected), "{expected:?} in {after:?}");
    }
    assert_eq!(outline_places(&reread(OUTLINE, &writer)), after);
}
