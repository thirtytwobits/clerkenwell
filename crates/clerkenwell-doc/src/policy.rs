//! Field conflict policy evaluation over materialised documents.
//!
//! A concurrent edit is judged field by field: `immutable` fields may not
//! change at all, `explicit` fields refuse two different changes to one value,
//! and `merge` and `lastWriterWins` fields always accept. Fields inside a keyed
//! sequence or a tree are judged per item, addressed by the item's identity,
//! and a move of a tree's item is a change to the member that names its
//! parent. A field may judge one kind of writer by another policy than its own.
//!
//! An `immutable` field takes the value its creation sets, with its document
//! or with its keyed item. An edit that adds a keyed item sets the item's
//! `immutable` fields, and is refused only where the accepted document already
//! holds the item with another value. An edit that removes a keyed item
//! changes none of the item's `immutable` fields: the sequence's policy judges
//! the removal. A policy that replaces the field's own
//! for one kind of writer judges a field that kind creates: a kind judged
//! `immutable` may not set the field at all.

use std::collections::{BTreeMap, BTreeSet};

use clerkenwell_schema::{
    ActorKind, GeneratedCollaborationConflict, GeneratedCollaborationEntitySpec,
    GeneratedCollaborationFieldSpec, GeneratedCollaborationStorageKind, GeneratedWriterPolicy,
};
use serde_json::Value;

/// Field paths that need another principal's approval and paths whose merge policy refuses the edit.
#[derive(Debug, Default)]
pub struct FieldDecision {
    pub requires_proposal: Vec<String>,
    pub conflicts: Vec<String>,
}

impl FieldDecision {
    pub(crate) fn direct_conflicts(self) -> Vec<String> {
        self.conflicts
            .into_iter()
            .chain(self.requires_proposal)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }
}

/// The declared field paths an edit `kind` made from `base` to `client`
/// changes against their conflict policy for `kind`, given that the accepted
/// document has meanwhile become `current`. Keyed item fields are reported as
/// `sequence[identity].field`. An edit that adds a keyed item sets the item's
/// `immutable` fields, and an edit that removes a keyed item changes none of
/// them.
pub fn conflicting_field_paths(
    plan: &GeneratedCollaborationEntitySpec,
    base: &Value,
    client: &Value,
    current: &Value,
    kind: ActorKind,
) -> Vec<String> {
    judged_field_paths(plan, Some(base), client, current, kind).direct_conflicts()
}

/// The declared field paths a document `kind` creates sets against the
/// policy that replaces the field's own for `kind`. A field without such a
/// policy is set as its creation chooses.
pub fn creation_conflicting_field_paths(
    plan: &GeneratedCollaborationEntitySpec,
    created: &Value,
    kind: ActorKind,
) -> Vec<String> {
    judged_field_paths(plan, None, created, &Value::Null, kind).direct_conflicts()
}

/// Judge an edit against its base and the accepted document. Creation has no base
/// and judges only fields with an explicit writer override.
pub(super) fn judged_field_paths(
    plan: &GeneratedCollaborationEntitySpec,
    base: Option<&Value>,
    client: &Value,
    current: &Value,
    kind: ActorKind,
) -> FieldDecision {
    let mut conflicts = BTreeSet::new();
    let mut proposals = BTreeSet::new();
    for field in plan.fields {
        let writer = field.writer_conflict(kind);
        if base.is_none() && writer.is_none() {
            continue;
        }
        let requires_proposal = writer == Some(GeneratedWriterPolicy::Propose);
        let conflict = field.conflict_for(kind);
        if (!requires_proposal
            && matches!(
                conflict,
                GeneratedCollaborationConflict::Merge
                    | GeneratedCollaborationConflict::LastWriterWins
            ))
            || matches!(
                field.storage_kind,
                GeneratedCollaborationStorageKind::DerivedIdentity
                    | GeneratedCollaborationStorageKind::DerivedRevision
            )
        {
            continue;
        }
        let base_values = field_values(plan, field, base.unwrap_or(&Value::Null));
        let client_values = field_values(plan, field, client);
        let current_values = field_values(plan, field, current);
        let keys = base_values
            .keys()
            .chain(client_values.keys())
            .chain(current_values.keys())
            .cloned()
            .collect::<BTreeSet<_>>();
        for key in keys {
            // `base_values` has no entry for a field of a keyed item the base does not hold.
            let held = base_values.get(&key);
            let base_value = held.unwrap_or(&Value::Null);
            let client_value = client_values.get(&key).unwrap_or(&Value::Null);
            let current_value = current_values.get(&key).unwrap_or(&Value::Null);
            if client_value == base_value {
                continue;
            }
            // The edit removes the keyed item that holds the field.
            let removed = held.is_some() && !client_values.contains_key(&key);
            if removed && conflict == GeneratedCollaborationConflict::Immutable {
                continue;
            }
            if requires_proposal {
                proposals.insert(key.clone());
            }
            let refused = match conflict {
                GeneratedCollaborationConflict::Immutable => {
                    held.is_some()
                        || matches!(writer, Some(GeneratedWriterPolicy::Conflict(_)))
                        || current_values
                            .get(&key)
                            .is_some_and(|accepted| accepted != client_value)
                }
                GeneratedCollaborationConflict::Explicit => {
                    current_value != base_value && client_value != current_value
                }
                GeneratedCollaborationConflict::Merge
                | GeneratedCollaborationConflict::LastWriterWins => false,
            };
            if refused {
                conflicts.insert(key);
            }
        }
    }
    FieldDecision {
        conflicts: conflicts.into_iter().collect(),
        requires_proposal: proposals.into_iter().collect(),
    }
}

fn field_values(
    plan: &GeneratedCollaborationEntitySpec,
    field: &GeneratedCollaborationFieldSpec,
    document: &Value,
) -> BTreeMap<String, Value> {
    let mut values = BTreeMap::new();
    collect_field_values(plan, "", field.path, document, "", &mut values);
    values
}

/// Collects the values `relative` addresses in `scope`, whose declared path
/// prefix is `declared_prefix`, descending through every keyed sequence on the
/// way. Each value is keyed by its field path with every enclosing item named
/// by its identity: `sequence[identity].nested[identity].field`.
fn collect_field_values(
    plan: &GeneratedCollaborationEntitySpec,
    declared_prefix: &str,
    relative: &str,
    scope: &Value,
    key_prefix: &str,
    values: &mut BTreeMap<String, Value>,
) {
    let Some((sequence_relative, rest)) = relative.split_once(".*.") else {
        values.insert(
            format!("{key_prefix}{relative}"),
            value_at_path(scope, relative)
                .cloned()
                .unwrap_or(Value::Null),
        );
        return;
    };
    let sequence_path = format!("{declared_prefix}{sequence_relative}");
    let identity_path = plan
        .fields
        .iter()
        .find(|candidate| {
            candidate.path == sequence_path && candidate.storage_kind.holds_keyed_items()
        })
        .and_then(|candidate| candidate.identity_path);
    let (Some(identity_path), Some(items)) = (
        identity_path,
        value_at_path(scope, sequence_relative).and_then(Value::as_array),
    ) else {
        return;
    };
    for item in items {
        let Some(identity) = value_at_path(item, identity_path).and_then(Value::as_str) else {
            continue;
        };
        collect_field_values(
            plan,
            &format!("{sequence_path}.*."),
            rest,
            item,
            &format!("{key_prefix}{sequence_relative}[{identity}]."),
            values,
        );
    }
}

fn value_at_path<'a>(value: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('.')
        .filter(|segment| !segment.is_empty())
        .try_fold(value, |current, segment| current.get(segment))
}
