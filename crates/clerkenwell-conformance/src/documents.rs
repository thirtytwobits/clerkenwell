//! Wire documents: plan paths expanded to JSON Pointers, the document a
//! replica holds of each, and the text fields a document holds.

use std::collections::HashMap;

use clerkenwell_schema::{
    GeneratedCollaborationEntitySpec, GeneratedCollaborationStorageKind,
    GeneratedCollaborationValueCodec,
};
use serde_json::{Map, Value};

/// The JSON Pointer for a dotted path without `*` segments.
pub fn pointer(path: &str) -> String {
    path.split('.')
        .map(|segment| format!("/{segment}"))
        .collect()
}

/// The JSON Pointers a dotted plan path names in `document`: each `*` stands
/// for every item of the array at that point.
pub fn pointers(document: &Value, path: &str) -> Vec<String> {
    let mut pointers = vec![String::new()];
    for segment in path.split('.') {
        pointers = pointers
            .into_iter()
            .flat_map(|prefix| {
                if segment != "*" {
                    return vec![format!("{prefix}/{segment}")];
                }
                let count = document
                    .pointer(&prefix)
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len);
                (0..count)
                    .map(|index| format!("{prefix}/{index}"))
                    .collect()
            })
            .collect();
    }
    pointers
}

/// Sets the value at `pointer`, whose parent must exist.
pub fn set(document: &mut Value, pointer: &str, value: Value) {
    let (parent, key) = pointer.rsplit_once('/').expect("a pointer below the root");
    match document
        .pointer_mut(parent)
        .unwrap_or_else(|| panic!("{parent} exists"))
    {
        Value::Object(object) => {
            object.insert(key.to_string(), value);
        }
        Value::Array(items) => {
            items[key.parse::<usize>().expect("an array index")] = value;
        }
        other => panic!("{pointer} has no container parent: {other}"),
    }
}

/// Removes the object member at `pointer`.
pub fn remove(document: &mut Value, pointer: &str) {
    let (parent, key) = pointer.rsplit_once('/').expect("a pointer below the root");
    document
        .pointer_mut(parent)
        .and_then(Value::as_object_mut)
        .unwrap_or_else(|| panic!("{parent} is an object"))
        .remove(key);
}

/// A tree an entity declares outside any keyed item.
pub struct RootTree {
    /// The JSON Pointer of the tree's items in a document.
    pub items: String,
    /// The JSON Pointer, within an item, of the item's identity.
    pub identity: String,
    /// The JSON Pointer, within an item, of the member that names the item's
    /// parent.
    pub parent: String,
}

impl RootTree {
    /// The identity of each item `document` holds of the tree and of the
    /// item's parent, in the order `document` lists them.
    pub fn places(&self, document: &Value) -> Vec<(String, Option<String>)> {
        let items = document
            .pointer(&self.items)
            .and_then(Value::as_array)
            .unwrap_or_else(|| panic!("{} is an array", self.items));
        items
            .iter()
            .map(|item| {
                let member = |pointer: &str| {
                    item.pointer(pointer)
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                };
                (
                    member(&self.identity).unwrap_or_else(|| panic!("{item} holds an identity")),
                    member(&self.parent),
                )
            })
            .collect()
    }

    /// `document` with the item `identity` names beneath the item `parent`
    /// names.
    pub fn beneath(&self, document: &Value, identity: &str, parent: &str) -> Value {
        let index = self
            .places(document)
            .iter()
            .position(|(held, _)| held == identity)
            .unwrap_or_else(|| panic!("{} holds {identity}", self.items));
        let mut moved = document.clone();
        set(
            &mut moved,
            &format!("{}/{index}{}", self.items, self.parent),
            parent.into(),
        );
        moved
    }

    /// `document` with one more root item: its first item under `identity`.
    pub fn with_item(&self, document: &Value, identity: &str) -> Value {
        let mut grown = document.clone();
        let items = grown
            .pointer_mut(&self.items)
            .and_then(Value::as_array_mut)
            .unwrap_or_else(|| panic!("{} is an array", self.items));
        let mut item = items.first().expect("a first item").clone();
        set(&mut item, &self.identity, identity.into());
        items.push(item);
        grown
    }
}

/// The trees `plan` declares outside any keyed item.
pub fn root_trees(plan: &GeneratedCollaborationEntitySpec) -> Vec<RootTree> {
    plan.fields
        .iter()
        .filter(|field| {
            field.storage_kind == GeneratedCollaborationStorageKind::Tree
                && !field.path.contains('*')
        })
        .map(|tree| {
            let prefix = format!("{}.*.", tree.path);
            let parent = plan
                .fields
                .iter()
                .find(|field| {
                    field.storage_kind == GeneratedCollaborationStorageKind::TreeParent
                        && field
                            .path
                            .strip_prefix(&prefix)
                            .is_some_and(|member| !member.contains('*'))
                })
                .unwrap_or_else(|| panic!("{}.{} names a parent", plan.name, tree.path));
            RootTree {
                items: pointer(tree.path),
                identity: pointer(tree.identity_path.expect("a tree's identity")),
                parent: pointer(&parent.path[prefix.len()..]),
            }
        })
        .collect()
}

/// What [`with_reserved_identities`] adds to an identity: each character a
/// container's name gives a meaning or cannot hold.
const RESERVED: &str = ".%/\u{0}{}";

/// `document`, a document of `plan`'s entity, with [`RESERVED`] added to the
/// identity of each keyed item, or `None` when it holds no keyed item.
pub fn with_reserved_identities(
    plan: &GeneratedCollaborationEntitySpec,
    document: &Value,
) -> Option<Value> {
    let mut renamed = document.clone();
    let mut items = 0;
    let sequences = plan
        .fields
        .iter()
        .filter(|field| field.storage_kind.holds_keyed_items());
    for sequence in sequences {
        let identity = pointer(sequence.identity_path.expect("a keyed sequence's identity"));
        for sequence_pointer in pointers(document, sequence.path) {
            let count = document
                .pointer(&sequence_pointer)
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            for index in 0..count {
                let at = format!("{sequence_pointer}/{index}{identity}");
                let held = document
                    .pointer(&at)
                    .and_then(Value::as_str)
                    .unwrap_or_else(|| panic!("{at} is an identity"));
                set(&mut renamed, &at, format!("{held}{RESERVED}").into());
                items += 1;
            }
        }
    }
    (items > 0).then_some(renamed)
}

/// `wire`, a document of `plan`'s entity, as a replica materialises it at
/// `revision`. Outside keyed items a replica holds no `derivedIdentity`
/// member, and gives each `derivedRevision` member `revision`; inside them it
/// holds no `derivedRevision` member. It leaves out an optional member whose
/// value is empty, unless the member stores a structured map or document, and
/// keeps a keyed sequence `wire` holds even when empty. It writes an object
/// only beneath a field it holds, and gives a present object each member that
/// object requires but `wire` leaves out or holds empty, as its codec's empty
/// form.
pub fn held_document(
    plan: &GeneratedCollaborationEntitySpec,
    wire: &Value,
    revision: &str,
) -> Value {
    let mut held = held_node(plan, "", wire, true);
    for field in plan.fields.iter().filter(|field| {
        field.storage_kind == GeneratedCollaborationStorageKind::DerivedRevision
            && !field.path.contains('*')
    }) {
        let mut cursor = &mut held;
        let segments = field.path.split('.').collect::<Vec<_>>();
        let (last, parents) = segments.split_last().expect("a field path");
        for segment in parents {
            cursor = cursor
                .as_object_mut()
                .expect("an object")
                .entry(*segment)
                .or_insert_with(|| Value::Object(Map::new()));
        }
        cursor
            .as_object_mut()
            .expect("an object")
            .insert((*last).to_string(), Value::String(revision.to_string()));
    }
    held
}

/// `node`, at plan path `prefix`, as a replica holds it. A root or keyed item
/// is `always_present`; any other object is present only when a member is.
fn held_node(
    plan: &GeneratedCollaborationEntitySpec,
    prefix: &str,
    node: &Value,
    always_present: bool,
) -> Value {
    let Value::Object(members) = node else {
        return node.clone();
    };
    let mut held = Map::new();
    for (name, value) in members {
        let path = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}.{name}")
        };
        let field = plan.fields.iter().find(|field| field.path == path);
        let member = match (field.map(|field| field.storage_kind), value) {
            (Some(GeneratedCollaborationStorageKind::DerivedIdentity), _)
                if !path.contains('*') =>
            {
                None
            }
            (Some(GeneratedCollaborationStorageKind::DerivedRevision), _) => None,
            (
                Some(
                    GeneratedCollaborationStorageKind::KeyedSequence
                    | GeneratedCollaborationStorageKind::Tree,
                ),
                Value::Array(items),
            ) => {
                let item_prefix = format!("{path}.*");
                Some(Value::Array(
                    items
                        .iter()
                        .map(|item| held_node(plan, &item_prefix, item, true))
                        .collect(),
                ))
            }
            (Some(kind), value)
                if is_empty_optional_value(value)
                    && !field.is_some_and(|field| field.required)
                    && !is_object_storage_kind(kind) =>
            {
                None
            }
            (None, Value::Object(_))
                if plan
                    .fields
                    .iter()
                    .any(|field| field.path.starts_with(&format!("{path}."))) =>
            {
                Some(held_node(plan, &path, value, false)).filter(|object| {
                    object
                        .as_object()
                        .is_some_and(|members| !members.is_empty())
                })
            }
            _ => Some(value.clone()),
        };
        if let Some(member) = member {
            held.insert(name.clone(), member);
        }
    }
    if always_present || !held.is_empty() {
        complete_required_members(plan, prefix, &mut held);
    }
    Value::Object(held)
}

/// Gives `node`, the present object at plan path `prefix`, each member it
/// requires but does not hold, as that member's codec's empty form.
fn complete_required_members(
    plan: &GeneratedCollaborationEntitySpec,
    prefix: &str,
    node: &mut Map<String, Value>,
) {
    for field in plan
        .fields
        .iter()
        .filter(|field| field.required_in_parent && !field.required)
    {
        let (parent, name) = field.path.rsplit_once('.').unwrap_or(("", field.path));
        if parent != prefix || node.contains_key(name) {
            continue;
        }
        let empty = match field.codec {
            GeneratedCollaborationValueCodec::String
            | GeneratedCollaborationValueCodec::OptionalString => Value::String(String::new()),
            GeneratedCollaborationValueCodec::RichText => serde_json::json!({ "text": "" }),
            GeneratedCollaborationValueCodec::StringList
            | GeneratedCollaborationValueCodec::KeyedSequence => Value::Array(Vec::new()),
            GeneratedCollaborationValueCodec::StructuredJson
                if !is_object_storage_kind(field.storage_kind) =>
            {
                Value::Array(Vec::new())
            }
            _ => continue,
        };
        node.insert(name.to_owned(), empty);
    }
}

/// Whether a replica reads `value` as absent from an optional member.
fn is_empty_optional_value(value: &Value) -> bool {
    value.as_array().is_some_and(Vec::is_empty)
        || value.as_object().is_some_and(Map::is_empty)
        || value.as_str().is_some_and(str::is_empty)
        || value.is_null()
}

/// Whether a member stores its value whole as an object, which a replica
/// keeps even when empty.
fn is_object_storage_kind(kind: GeneratedCollaborationStorageKind) -> bool {
    matches!(
        kind,
        GeneratedCollaborationStorageKind::StructuredMap
            | GeneratedCollaborationStorageKind::StructuredDocument
    )
}

/// One declared text field of a document: the plan path, the identities of
/// the keyed items that enclose it, and the pointer to its string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextTarget {
    pub field: &'static str,
    pub identities: HashMap<String, String>,
    pub pointer: String,
}

/// Every text field instance `document` holds.
pub fn text_targets(
    plan: &'static GeneratedCollaborationEntitySpec,
    document: &Value,
) -> Vec<TextTarget> {
    let mut targets = Vec::new();
    for field in plan
        .fields
        .iter()
        .filter(|field| field.storage_kind == GeneratedCollaborationStorageKind::Text)
    {
        for (at, identities) in instances(plan, document, field.path) {
            if document.pointer(&at).is_none() {
                continue;
            }
            let pointer = match field.codec {
                GeneratedCollaborationValueCodec::PropertyText => format!("{at}/value"),
                GeneratedCollaborationValueCodec::RichText => format!("{at}/text"),
                _ => at,
            };
            targets.push(TextTarget {
                field: field.path,
                identities,
                pointer,
            });
        }
    }
    targets
}

/// Every instance of `path` in `document`, with the identity of each keyed
/// item enclosing it under that sequence's identity variable.
fn instances(
    plan: &GeneratedCollaborationEntitySpec,
    document: &Value,
    path: &str,
) -> Vec<(String, HashMap<String, String>)> {
    let mut found = vec![(String::new(), HashMap::new())];
    let mut declared = Vec::new();
    for segment in path.split('.') {
        if segment == "*" {
            let sequence_path = declared.join(".");
            let sequence = plan
                .fields
                .iter()
                .find(|field| field.path == sequence_path && field.storage_kind.holds_keyed_items())
                .unwrap_or_else(|| panic!("{}.{sequence_path} is a keyed sequence", plan.name));
            let identity_path = sequence.identity_path.expect("a keyed sequence identity");
            let variable = sequence.identity_variable.unwrap_or(identity_path);
            found = found
                .into_iter()
                .flat_map(|(prefix, identities)| {
                    let items = document
                        .pointer(&prefix)
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    items
                        .into_iter()
                        .enumerate()
                        .map(|(index, item)| {
                            let mut identities = identities.clone();
                            let identity = item
                                .pointer(&pointer(identity_path))
                                .and_then(Value::as_str)
                                .expect("a keyed item identity");
                            identities.insert(variable.to_string(), identity.to_string());
                            (format!("{prefix}/{index}"), identities)
                        })
                        .collect::<Vec<_>>()
                })
                .collect();
        } else {
            found = found
                .into_iter()
                .map(|(prefix, identities)| (format!("{prefix}/{segment}"), identities))
                .collect();
        }
        declared.push(segment);
    }
    found
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use clerkenwell_doc::CollaborationReplica;
    use clerkenwell_notebook::GENERATED_COLLABORATION_SPECS;
    use serde_json::json;

    use super::*;
    use crate::corpus::Corpus;

    const REVISION: &str = "replica:held";

    /// The notebook's plan and fixture document for `entity`.
    fn notebook(entity: &str) -> (&'static GeneratedCollaborationEntitySpec, Value) {
        let corpus = Corpus::load(
            &Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../clerkenwell-notebook/generated/notebook.collaboration.fixtures.json"),
        );
        let fixture = corpus
            .entities()
            .iter()
            .find(|fixture| fixture.entity == entity)
            .expect("a fixture of the entity");
        let plan = GENERATED_COLLABORATION_SPECS
            .iter()
            .find(|plan| plan.name == entity)
            .expect("a plan of the entity");
        (plan, fixture.wire_document.clone())
    }

    /// What a Rust replica seeded with `wire` materialises at the revision.
    fn materialised(plan: &'static GeneratedCollaborationEntitySpec, wire: &Value) -> Value {
        CollaborationReplica::from_document(plan, wire, 1)
            .and_then(|replica| replica.materialized_document(REVISION))
            .expect("the replica materialises")
    }

    #[test]
    fn a_held_document_is_what_a_replica_materialises() {
        for entity in ["Note", "Board"] {
            let (plan, wire) = notebook(entity);

            assert_eq!(
                held_document(plan, &wire, REVISION),
                materialised(plan, &wire)
            );
        }
    }

    #[test]
    fn a_held_document_derives_its_root_identity_and_revision() {
        let (plan, mut wire) = notebook("Note");
        wire["note_id"] = json!("written-by-a-client");
        wire["etag"] = json!("written-by-a-client");

        let held = held_document(plan, &wire, REVISION);

        assert_eq!(held, materialised(plan, &wire));
        assert!(held.get("note_id").is_none(), "{held}");
        assert_eq!(held["etag"], REVISION);
    }

    #[test]
    fn a_held_document_leaves_out_an_object_holding_no_field() {
        let (plan, mut wire) = notebook("Note");
        wire["cover_image"] = json!({});

        let held = held_document(plan, &wire, REVISION);

        assert_eq!(held, materialised(plan, &wire));
        assert!(held.get("cover_image").is_none(), "{held}");
    }

    #[test]
    fn a_held_document_leaves_out_an_empty_optional_value() {
        let (plan, mut wire) = notebook("Note");
        wire["summary"] = json!("");
        wire["estimate"] = Value::Null;

        let held = held_document(plan, &wire, REVISION);

        assert_eq!(held, materialised(plan, &wire));
        assert!(held.get("summary").is_none(), "{held}");
        assert!(held.get("estimate").is_none(), "{held}");
    }

    #[test]
    fn a_held_document_restores_a_member_its_present_parent_requires() {
        let (plan, mut wire) = notebook("Note");
        wire["source"] = json!({ "url": "", "excerpt": "Quoted." });

        let held = held_document(plan, &wire, REVISION);

        assert_eq!(held, materialised(plan, &wire));
        assert!(held["source"].get("url").is_some(), "{held}");
    }

    #[test]
    fn a_held_document_keeps_an_empty_keyed_sequence_its_document_holds() {
        let (plan, mut wire) = notebook("Board");
        wire["archive"] = json!([]);

        let held = held_document(plan, &wire, REVISION);

        assert_eq!(held, materialised(plan, &wire));
        assert!(held.get("archive").is_some(), "{held}");
    }

    /// The members of `value` named `column_id` or `card_id`, at every depth
    /// and in document order, and `value` without them.
    fn board_identities(value: &Value) -> (Vec<Value>, Value) {
        match value {
            Value::Array(items) => {
                let (found, kept): (Vec<_>, Vec<_>) = items.iter().map(board_identities).unzip();
                (found.concat(), Value::Array(kept))
            }
            Value::Object(members) => {
                let mut found = Vec::new();
                let mut kept = Map::new();
                for (name, member) in members {
                    if name == "column_id" || name == "card_id" {
                        found.push(member.clone());
                    } else {
                        let (inner, rest) = board_identities(member);
                        found.extend(inner);
                        kept.insert(name.clone(), rest);
                    }
                }
                (found, Value::Object(kept))
            }
            other => (Vec::new(), other.clone()),
        }
    }

    /// Every column and every card of the notebook's board takes a new
    /// identity, and the renamed board differs from the board in nothing else.
    #[test]
    fn reserved_identities_rename_every_keyed_item_and_change_nothing_else() {
        let (plan, wire) = notebook("Board");

        let renamed = with_reserved_identities(plan, &wire).expect("the board holds columns");

        let (before, rest_before) = board_identities(&wire);
        let (after, rest_after) = board_identities(&renamed);
        assert!(!before.is_empty());
        assert_eq!(after.len(), before.len());
        for (before, after) in before.iter().zip(&after) {
            assert_ne!(before, after);
        }
        assert_eq!(rest_after, rest_before);
    }

    /// A note holds no keyed item, so it has no identity to rename.
    #[test]
    fn a_document_without_keyed_items_has_no_reserved_identities() {
        let (plan, wire) = notebook("Note");

        assert_eq!(with_reserved_identities(plan, &wire), None);
    }

    #[test]
    fn a_held_document_keeps_each_keyed_item_identity() {
        let (plan, wire) = notebook("Board");

        let held = held_document(plan, &wire, REVISION);

        assert_eq!(
            held["columns"][0]["column_id"],
            wire["columns"][0]["column_id"]
        );
    }
}
