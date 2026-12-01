//! Changes between successive accepted materialisations.
use crate::CollaborationReplicaError;
use clerkenwell_events::{ChangeDelta, ChangeOperation as Op, ChangeSegment as Segment};
use clerkenwell_schema::{
    GeneratedCollaborationEntitySpec, GeneratedCollaborationStorageKind as Kind,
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
            matches!(last,Segment::Field(name) if name=="value")
                && field_at(parent).is_some_and(|f| {
                    f.codec == clerkenwell_schema::GeneratedCollaborationValueCodec::PropertyText
                })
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
            if let Some(key) = field
                .filter(|f| f.storage_kind == Kind::KeyedSequence)
                .and_then(|f| f.identity_path)
            {
                return keyed(plan, path, a, b, key, out);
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

fn keyed(
    plan: &GeneratedCollaborationEntitySpec,
    path: &mut Vec<Segment>,
    before: &[Value],
    after: &[Value],
    key: &str,
    out: &mut Vec<ChangeDelta>,
) -> Result<(), CollaborationReplicaError> {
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
