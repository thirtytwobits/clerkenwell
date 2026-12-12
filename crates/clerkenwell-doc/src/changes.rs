//! Changes between successive accepted materialisations.
use crate::CollaborationReplicaError;
use clerkenwell_events::{ChangeDelta, ChangeOperation as Op, ChangeSegment as Segment};
use clerkenwell_schema::{
    GeneratedCollaborationEntitySpec, GeneratedCollaborationStorageKind as Kind,
    GeneratedCollaborationValueCodec as Codec,
};
use serde_json::Value;
use similar::{
    algorithms::{myers, Capture},
    DiffTag,
};
use std::collections::{BTreeMap, BTreeSet};

/// The ordered edits that take one materialisation to the next. A missing
/// endpoint denotes creation or deletion.
pub fn document_changes(
    plan: &GeneratedCollaborationEntitySpec,
    before: Option<&Value>,
    after: Option<&Value>,
) -> Result<Vec<ChangeDelta>, CollaborationReplicaError> {
    let mut changes = Vec::new();
    visit(plan, &mut Vec::new(), before, after, &mut changes)?;
    Ok(changes)
}

/// The deleted length and insertion range for each splice, in application order.
/// The new range starts at the splice position after all preceding edits.
pub(crate) fn sequence_edits<T: std::hash::Hash + Eq>(
    before: &[T],
    after: &[T],
) -> impl Iterator<Item = (usize, std::ops::Range<usize>)> {
    let mut edits = Capture::new();
    let Ok(()) = myers::diff(&mut edits, before, 0..before.len(), after, 0..after.len());
    edits.into_ops().into_iter().filter_map(|op| {
        let (tag, old, new) = op.as_tag_tuple();
        (tag != DiffTag::Equal).then_some((old.len(), new))
    })
}

fn visit(
    plan: &GeneratedCollaborationEntitySpec,
    path: &mut Vec<Segment>,
    before: Option<&Value>,
    after: Option<&Value>,
    out: &mut Vec<ChangeDelta>,
) -> Result<(), CollaborationReplicaError> {
    if before == after {
        return Ok(());
    }
    let field_at = |path: &[Segment]| {
        plan.fields.iter().find(|f| {
            f.path.split('.').eq(path.iter().map(|s| match s {
                Segment::Field(name) => name.as_str(),
                _ => "*",
            }))
        })
    };
    let field = field_at(path);
    let text = field.is_some_and(|f| f.storage_kind == Kind::Text)
        || path.split_last().is_some_and(|(last, parent)| {
            let member = |codec, member: &str| {
                matches!(last, Segment::Field(name) if name == member)
                    && field_at(parent).is_some_and(|f| f.codec == codec)
            };
            member(Codec::PropertyText, "value") || member(Codec::RichText, "text")
        });
    let op = match (before, after) {
        (Some(Value::Object(a)), Some(Value::Object(b))) => {
            for key in a.keys().chain(b.keys()).collect::<BTreeSet<_>>() {
                path.push(Segment::Field(key.clone()));
                visit(plan, path, a.get(key), b.get(key), out)?;
                path.pop();
            }
            return Ok(());
        }
        (Some(Value::String(a)), Some(Value::String(b))) if text => {
            let a: Vec<_> = a.chars().collect();
            let b: Vec<_> = b.chars().collect();
            for (delete, range) in sequence_edits(&a, &b) {
                out.push(ChangeDelta {
                    path: path.clone(),
                    operation: Op::Text {
                        start: range.start,
                        delete,
                        insert: b[range].iter().collect(),
                    },
                });
            }
            return Ok(());
        }
        (Some(Value::Array(a)), Some(Value::Array(b))) => {
            if let Some((field, key)) = field
                .filter(|f| f.storage_kind.holds_keyed_items())
                .and_then(|f| Some((f, f.identity_path?)))
            {
                return match crate::substrate::tree_parent_path(plan, field) {
                    Some(parent) => tree(plan, path, a, b, key, parent, out),
                    None => keyed(plan, path, a, b, key, out),
                };
            }
            let mut length = a.len();
            for (delete, range) in sequence_edits(a, b) {
                length = length - delete + range.len();
                out.push(ChangeDelta {
                    path: path.clone(),
                    operation: Op::Splice {
                        length,
                        start: range.start,
                        delete,
                        insert: b[range].to_vec(),
                    },
                });
            }
            return Ok(());
        }
        (_, Some(value)) => Op::Set {
            value: value.clone(),
        },
        (_, None) => Op::Remove,
    };
    out.push(ChangeDelta {
        path: path.clone(),
        operation: op,
    });
    Ok(())
}

/// The identity of each of `items`, none of which another of them holds.
fn ids<'a>(items: &'a [Value], key: &str) -> Result<Vec<&'a str>, CollaborationReplicaError> {
    let mut seen = BTreeSet::new();
    items
        .iter()
        .map(|item| {
            crate::substrate::value_at_path(item, key)
                .and_then(Value::as_str)
                .filter(|id| seen.insert(*id))
                .ok_or_else(|| CollaborationReplicaError::InvalidField {
                    path: key.to_owned(),
                    expected: "a unique string identity",
                })
        })
        .collect()
}

/// The edits that take the items of a tree from `before` to `after`. An
/// item's place is its place among the items of its parent, so an item that
/// keeps its parent and its place among the siblings it keeps has no edit of
/// its place, whatever moves above or beside it. An item that takes another
/// parent has the edit of its parent member, then its move.
fn tree(
    plan: &GeneratedCollaborationEntitySpec,
    path: &mut Vec<Segment>,
    before: &[Value],
    after: &[Value],
    key: &str,
    parent_key: &str,
    out: &mut Vec<ChangeDelta>,
) -> Result<(), CollaborationReplicaError> {
    let parent_of = |item: &'_ Value| -> Option<String> {
        crate::substrate::value_at_path(item, parent_key)
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    let previous_ids = ids(before, key)?;
    let previous: BTreeMap<_, _> = previous_ids.iter().copied().zip(before).collect();
    let next = ids(after, key)?;
    let kept: BTreeSet<_> = next.iter().copied().collect();
    for id in previous_ids.iter().filter(|id| !kept.contains(**id)) {
        path.push(Segment::Item((*id).to_owned()));
        out.push(ChangeDelta {
            path: path.clone(),
            operation: Op::Remove,
        });
        path.pop();
    }

    // The items of each parent as the edits so far leave them, and the parent
    // each item is under.
    let mut children: BTreeMap<Option<String>, Vec<&str>> = BTreeMap::new();
    let mut under: BTreeMap<&str, Option<String>> = BTreeMap::new();
    for (id, item) in previous_ids.iter().copied().zip(before) {
        if kept.contains(id) {
            children.entry(parent_of(item)).or_default().push(id);
            under.insert(id, parent_of(item));
        }
    }
    // The items each parent holds in `after`, each parent where the first of
    // its items is.
    let mut parents: Vec<Option<String>> = Vec::new();
    let mut wanted: BTreeMap<Option<String>, Vec<(&str, &Value)>> = BTreeMap::new();
    for (id, item) in next.iter().copied().zip(after) {
        let parent = parent_of(item);
        if !wanted.contains_key(&parent) {
            parents.push(parent.clone());
        }
        wanted.entry(parent).or_default().push((id, item));
    }

    for parent in parents {
        let siblings = &wanted[&parent];
        let in_place = kept_in_order(
            children.get(&parent).map_or(&[], Vec::as_slice),
            &siblings.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
        );
        let mut preceding: Option<&str> = None;
        for (id, item) in siblings.iter().copied() {
            path.push(Segment::Item(id.to_owned()));
            if let Some(old) = previous.get(id) {
                visit(plan, path, Some(old), Some(item), out)?;
            }
            if !in_place.contains(id) {
                if let Some(held) = under.get(id).and_then(|held| children.get_mut(held)) {
                    held.retain(|sibling| *sibling != id);
                }
                let placed = children.entry(parent.clone()).or_default();
                let index = preceding.map_or(0, |preceding| {
                    1 + placed
                        .iter()
                        .position(|sibling| *sibling == preceding)
                        .expect("the preceding sibling is placed under the same parent")
                });
                placed.insert(index, id);
                under.insert(id, parent.clone());
                out.push(ChangeDelta {
                    path: path.clone(),
                    operation: if previous.contains_key(id) {
                        Op::MoveItem { index }
                    } else {
                        Op::InsertItem {
                            index,
                            value: item.clone(),
                        }
                    },
                });
            }
            preceding = Some(id);
            path.pop();
        }
    }
    Ok(())
}

/// The largest set of the identities in both `current` and `wanted` that are
/// in the same order in each.
pub(crate) fn kept_in_order<'a>(current: &[&str], wanted: &[&'a str]) -> BTreeSet<&'a str> {
    let position: BTreeMap<&str, usize> = current
        .iter()
        .enumerate()
        .map(|(index, identity)| (*identity, index))
        .collect();
    // `wanted`, as the positions its identities hold in `current`. The kept
    // set is a longest increasing run of them.
    let held: Vec<(usize, &str)> = wanted
        .iter()
        .filter_map(|identity| Some((*position.get(identity)?, *identity)))
        .collect();
    // `ends[length - 1]` is the index into `held` that ends the increasing run
    // of `length` with the smallest position, and `before[index]` the index
    // that precedes `index` in the run it ends.
    let mut ends: Vec<usize> = Vec::new();
    let mut before: Vec<Option<usize>> = Vec::with_capacity(held.len());
    for (index, (place, _)) in held.iter().enumerate() {
        let length = ends.partition_point(|end| held[*end].0 < *place);
        before.push(length.checked_sub(1).map(|shorter| ends[shorter]));
        if length == ends.len() {
            ends.push(index);
        } else {
            ends[length] = index;
        }
    }
    let mut kept = BTreeSet::new();
    let mut end = ends.last().copied();
    while let Some(index) = end {
        kept.insert(held[index].1);
        end = before[index];
    }
    kept
}

fn keyed(
    plan: &GeneratedCollaborationEntitySpec,
    path: &mut Vec<Segment>,
    before: &[Value],
    after: &[Value],
    key: &str,
    out: &mut Vec<ChangeDelta>,
) -> Result<(), CollaborationReplicaError> {
    let mut order = ids(before, key)?;
    let previous: BTreeMap<_, _> = order.iter().copied().zip(before).collect();
    let next = ids(after, key)?;
    let kept: BTreeSet<_> = next.iter().copied().collect();
    for id in order.iter().filter(|id| !kept.contains(**id)) {
        path.push(Segment::Item((*id).to_owned()));
        out.push(ChangeDelta {
            path: path.clone(),
            operation: Op::Remove,
        });
        path.pop();
    }
    order.retain(|id| kept.contains(*id));
    for (index, (id, value)) in next.iter().zip(after).enumerate() {
        path.push(Segment::Item((*id).to_owned()));
        if let Some(old) = previous.get(id) {
            if order[index] != *id {
                let pos = index
                    + order[index..]
                        .iter()
                        .position(|item| item == id)
                        .expect("a retained identity remains in the unordered suffix");
                order.remove(pos);
                order.insert(index, id);
                out.push(ChangeDelta {
                    path: path.clone(),
                    operation: Op::MoveItem { index },
                });
            }
            visit(plan, path, Some(old), Some(value), out)?;
        } else {
            order.insert(index, id);
            out.push(ChangeDelta {
                path: path.clone(),
                operation: Op::InsertItem {
                    index,
                    value: value.clone(),
                },
            });
        }
        path.pop();
    }
    Ok(())
}
