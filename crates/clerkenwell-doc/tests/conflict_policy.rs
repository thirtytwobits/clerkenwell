//! Field conflict policy: `immutable` fields may not change, `explicit` fields
//! refuse two different changes to one value, and `merge` and
//! `lastWriterWins` fields accept concurrent changes. A field may judge one
//! kind of writer by another policy than its own.

mod support;

use clerkenwell_doc::{conflicting_field_paths, creation_conflicting_field_paths};
use clerkenwell_notebook::{
    ActorKind, GeneratedCollaborationConflict, GeneratedCollaborationEntitySpec,
    GeneratedCollaborationFieldSpec, GeneratedCollaborationStorageKind,
    GeneratedCollaborationValueCodec, GeneratedWriterPolicy, GENERATED_COLLABORATION_SPECS,
};
use serde_json::{json, Value};
use support::*;

/// Two values for a field, each different from `original` and from each other.
fn two_edits(codec: GeneratedCollaborationValueCodec, original: &Value) -> Option<(Value, Value)> {
    use GeneratedCollaborationValueCodec as Codec;
    match codec {
        Codec::String | Codec::OptionalString => {
            let original = original.as_str()?;
            Some((
                json!(format!("{original} (one)")),
                json!(format!("{original} (two)")),
            ))
        }
        Codec::Integer => {
            let original = original.as_i64()?;
            Some((json!(original + 1), json!(original + 2)))
        }
        Codec::Number | Codec::OptionalNumber => {
            let original = original.as_f64()?;
            Some((json!(original + 1.0), json!(original + 2.0)))
        }
        Codec::PropertyText => {
            let text = original["value"].as_str()?;
            let edit = |suffix: &str| json!({ "$mime": original["$mime"], "value": format!("{text} ({suffix})") });
            Some((edit("one"), edit("two")))
        }
        Codec::StringList => {
            let mut one = original.as_array()?.clone();
            let mut two = one.clone();
            one.push(json!("one"));
            two.push(json!("two"));
            Some((json!(one), json!(two)))
        }
        _ => None,
    }
}

/// Every declared field outside a keyed sequence whose fixture value can be
/// edited two ways.
fn editable_fields(
    plan: &'static GeneratedCollaborationEntitySpec,
) -> Vec<(&'static GeneratedCollaborationFieldSpec, Value, Value)> {
    let document = wire_document(plan);
    plan.fields
        .iter()
        .filter(|field| {
            !field.path.contains('*')
                && !matches!(
                    field.storage_kind,
                    GeneratedCollaborationStorageKind::DerivedIdentity
                        | GeneratedCollaborationStorageKind::DerivedRevision
                )
        })
        .filter_map(|field| {
            let original = document.pointer(&pointer(field.path))?;
            let (one, two) = two_edits(field.codec, original)?;
            Some((field, one, two))
        })
        .collect()
}

const KINDS: [ActorKind; 4] = [
    ActorKind::Human,
    ActorKind::Agent,
    ActorKind::Service,
    ActorKind::System,
];

#[test]
fn proposal_approval_preserves_each_field_conflict_policy() {
    use clerkenwell_notebook::GeneratedWriterConflict;
    use GeneratedCollaborationConflict as Conflict;
    for conflict in [
        Conflict::Immutable,
        Conflict::Explicit,
        Conflict::Merge,
        Conflict::LastWriterWins,
    ] {
        let field = GeneratedCollaborationFieldSpec {
            conflict,
            writers: &[
                GeneratedWriterConflict {
                    kind: ActorKind::Agent,
                    conflict: GeneratedWriterPolicy::Propose,
                },
                GeneratedWriterConflict {
                    kind: ActorKind::Service,
                    conflict: GeneratedWriterPolicy::Conflict(Conflict::Immutable),
                },
            ],
            ..NOTE.fields[0]
        };
        assert_eq!(
            field.writer_conflict(ActorKind::Agent),
            Some(GeneratedWriterPolicy::Propose)
        );
        assert_eq!(field.conflict_for(ActorKind::Agent), conflict);
        assert_eq!(field.writer_conflict(ActorKind::Human), None);
        assert_eq!(field.conflict_for(ActorKind::Human), conflict);
        assert_eq!(field.conflict_for(ActorKind::Service), Conflict::Immutable);
    }
}

#[test]
fn every_plan_judges_each_kind_of_writer_by_the_policy_declared_for_it() {
    let mut judged = Vec::new();
    let mut overridden = false;
    for plan in GENERATED_COLLABORATION_SPECS {
        let base = wire_document(plan);
        for ((field, one, two), kind) in editable_fields(plan)
            .into_iter()
            .flat_map(|edits| KINDS.map(|kind| (edits.clone(), kind)))
        {
            let (path, conflict) = (field.path, field.conflict_for(kind));
            judged.push(conflict);
            overridden |= conflict != field.conflict;
            let at = pointer(path);
            let client = with(&base, &at, one.clone());
            let diverged = with(&base, &at, two);
            let agreed = with(&base, &at, one);
            let reported = |current: &Value| {
                conflicting_field_paths(plan, &base, &client, current, kind)
                    .contains(&path.to_string())
            };
            if field.writer_conflict(kind) == Some(GeneratedWriterPolicy::Propose) {
                assert!(reported(&base), "{}.{path} requires approval", plan.name);
                continue;
            }
            match conflict {
                GeneratedCollaborationConflict::Immutable => {
                    assert!(reported(&base), "{}.{path} may not change", plan.name);
                }
                GeneratedCollaborationConflict::Explicit => {
                    assert!(
                        reported(&diverged),
                        "{}.{path} refuses two different changes",
                        plan.name
                    );
                    assert!(
                        !reported(&agreed),
                        "{}.{path} accepts the same change twice",
                        plan.name
                    );
                    assert!(
                        !reported(&base),
                        "{}.{path} accepts a change nobody else made",
                        plan.name
                    );
                }
                GeneratedCollaborationConflict::Merge
                | GeneratedCollaborationConflict::LastWriterWins => {
                    assert!(
                        !reported(&diverged),
                        "{}.{path} accepts concurrent changes",
                        plan.name
                    );
                }
            }
        }
    }
    for policy in [
        GeneratedCollaborationConflict::Immutable,
        GeneratedCollaborationConflict::Explicit,
        GeneratedCollaborationConflict::Merge,
        GeneratedCollaborationConflict::LastWriterWins,
    ] {
        assert!(
            judged.contains(&policy),
            "the fixtures must exercise a {policy:?} field"
        );
    }
    assert!(
        overridden,
        "the fixtures must judge a kind of writer by another policy than its field's own"
    );
}

#[test]
fn creating_a_document_sets_fields_only_as_their_creators_kind_may() {
    for plan in GENERATED_COLLABORATION_SPECS {
        let created = wire_document(plan);
        for kind in KINDS {
            let expected: Vec<String> = plan
                .fields
                .iter()
                .filter(|field| {
                    matches!(
                        field.writer_conflict(kind),
                        Some(
                            GeneratedWriterPolicy::Propose
                                | GeneratedWriterPolicy::Conflict(
                                    GeneratedCollaborationConflict::Immutable
                                )
                        )
                    ) && created
                        .pointer(&pointer(field.path))
                        .is_some_and(|value| !value.is_null())
                })
                .map(|field| field.path.to_string())
                .collect();
            // A keyed item's field is named with its item's identity.
            let refused: Vec<String> = creation_conflicting_field_paths(plan, &created, kind)
                .into_iter()
                .filter(|path| !path.contains('['))
                .collect();
            assert_eq!(refused, expected, "{} created by {kind:?}", plan.name);
        }
    }
    assert_eq!(
        creation_conflicting_field_paths(NOTE, &wire_document(NOTE), ActorKind::Agent),
        ["status"]
    );
}

#[test]
fn a_keyed_item_field_is_judged_per_item_and_named_by_its_identity() {
    let base = board();
    let identity = base["columns"][0]["column_id"]
        .as_str()
        .expect("column identity")
        .to_string();
    let client = with(&base, "/columns/0/title", json!("Client title"));
    let current = with(&base, "/columns/0/title", json!("Current title"));
    let sibling_changed = with(&base, "/columns/1/title", json!("Sibling title"));

    assert_eq!(
        conflicting_field_paths(BOARD, &base, &client, &current, ActorKind::Human),
        vec![format!("columns[{identity}].title")]
    );
    assert!(
        conflicting_field_paths(BOARD, &base, &client, &sibling_changed, ActorKind::Human)
            .is_empty()
    );
}

#[test]
fn a_replica_refuses_an_update_that_diverges_from_what_it_has_accepted() {
    let seed_document = wire_document(NOTE);
    let mut server = seed(NOTE, &seed_document);
    let base_frontier = server.accepted_frontier_base64();
    let seeded = server.export_update_base64().expect("export seed");
    let edit = |at: &str, value: Value| {
        let mut replica = hydrate(NOTE, &seeded);
        replica
            .replace_document(&with(&seed_document, at, value))
            .expect("edit client");
        replica
            .export_incremental_update_base64(&base_frontier)
            .expect("export edit")
    };

    server
        .adopt_versioned_update_base64(
            NOTE.schema_version,
            &edit("/title", json!("Accepted title")),
        )
        .expect("accept the first edit");

    let judge_as = |kind: ActorKind, update: &str| {
        server
            .policy_conflicts_for_incremental_update(
                &base_frontier,
                NOTE.schema_version,
                update,
                kind,
            )
            .expect("judge")
    };
    let judge = |update: &str| judge_as(ActorKind::Human, update);
    assert_eq!(
        judge(&edit("/title", json!("Rival title"))),
        vec!["title".to_string()]
    );
    assert!(judge(&edit("/title", json!("Accepted title"))).is_empty());
    assert!(judge(&edit("/summary", json!("Merged prose."))).is_empty());
    assert_eq!(
        judge(&edit("/created_at", json!("rewritten"))),
        vec!["created_at".to_string()],
        "an immutable field refuses any change"
    );
    assert!(judge(&edit("/status", json!("archived"))).is_empty());
    assert_eq!(
        judge_as(ActorKind::Agent, &edit("/status", json!("archived"))),
        vec!["status".to_string()],
        "an agent may not change what its kind is judged immutable on, unopposed"
    );
}

mod nested {
    //! A plan whose explicit field sits two keyed sequences deep. Policy is
    //! judged on materialised documents, so only paths, identities, storage
    //! kinds and policies matter here.

    use clerkenwell_notebook::{
        GeneratedCollaborationConflict as Conflict, GeneratedCollaborationEntitySpec,
        GeneratedCollaborationFieldSpec, GeneratedCollaborationStorageKind as Storage,
        GeneratedCollaborationValueCodec as Codec,
    };

    const fn field(
        path: &'static str,
        storage_kind: Storage,
        identity_path: Option<&'static str>,
        codec: Codec,
        conflict: Conflict,
    ) -> GeneratedCollaborationFieldSpec {
        GeneratedCollaborationFieldSpec {
            path,
            storage_kind,
            container: None,
            container_template: None,
            key: None,
            identity_path,
            identity_variable: None,
            order_container: None,
            item_container_template: None,
            metadata_container: None,
            metadata_container_template: None,
            metadata_key: None,
            codec,
            value_schema: None,
            rich_text: None,
            required: true,
            required_in_parent: true,
            conflict,
            writers: &[],
        }
    }

    static FIELDS: &[GeneratedCollaborationFieldSpec] = &[
        field(
            "columns",
            Storage::KeyedSequence,
            Some("column_id"),
            Codec::KeyedSequence,
            Conflict::Merge,
        ),
        field(
            "columns.*.cards",
            Storage::KeyedSequence,
            Some("card_id"),
            Codec::KeyedSequence,
            Conflict::Merge,
        ),
        field(
            "columns.*.cards.*.status",
            Storage::Scalar,
            None,
            Codec::String,
            Conflict::Explicit,
        ),
    ];

    pub static PLAN: GeneratedCollaborationEntitySpec = GeneratedCollaborationEntitySpec {
        name: "Board",
        id_field: "board_id",
        schema_version: 1,
        authoring_projection: "boards.authoringState",
        authoring_document: None,
        authoring_store_params: &[],
        import_mutation: "board.importUpdate",
        root_container: "board",
        fields: FIELDS,
    };
}

fn nested_board(first: &str, second: &str) -> Value {
    json!({
        "columns": [{
            "column_id": "c1",
            "cards": [
                { "card_id": "k1", "status": first },
                { "card_id": "k2", "status": second },
            ],
        }],
    })
}

#[test]
fn an_explicit_field_two_keyed_sequences_deep_is_judged_per_nested_item() {
    let base = nested_board("todo", "todo");

    let same_card = conflicting_field_paths(
        &nested::PLAN,
        &base,
        &nested_board("doing", "todo"),
        &nested_board("done", "todo"),
        ActorKind::Human,
    );
    assert_eq!(same_card, ["columns[c1].cards[k1].status"]);

    let different_cards = conflicting_field_paths(
        &nested::PLAN,
        &base,
        &nested_board("doing", "todo"),
        &nested_board("todo", "done"),
        ActorKind::Human,
    );
    assert!(different_cards.is_empty(), "{different_cards:?}");
}

/// An archived column no fixture holds, with one card.
fn added_column(title: &str) -> Value {
    let mut column = wire_document(BOARD)["archive"][0].clone();
    column["column_id"] = json!("added");
    column["title"] = json!(title);
    let mut card = column["cards"][0].clone();
    card["card_id"] = json!("added-card");
    column["cards"] = json!([card]);
    column
}

/// `board` with `item` appended to the sequence at `pointer`.
fn appended(board: &Value, pointer: &str, item: Value) -> Value {
    let mut edited = board.clone();
    edited
        .pointer_mut(pointer)
        .and_then(Value::as_array_mut)
        .expect("a sequence")
        .push(item);
    edited
}

#[test]
fn an_edit_that_adds_a_keyed_item_sets_the_items_immutable_fields() {
    let base = wire_document(BOARD);
    let mut column = added_column("Added");
    column
        .as_object_mut()
        .expect("a column")
        .remove("wip_limit");
    let card = column["cards"][0].clone();
    let with_column = appended(&base, "/archive", column);
    let with_card = appended(&base, "/archive/0/cards", card);

    for (client, kind) in [&with_column, &with_card]
        .into_iter()
        .flat_map(|client| KINDS.map(|kind| (client, kind)))
    {
        let conflicts = conflicting_field_paths(BOARD, &base, client, &base, kind);
        assert!(conflicts.is_empty(), "{kind:?}: {conflicts:?}");
    }
}

/// `board` with the item at `index` of the sequence at `pointer` removed.
fn removed(board: &Value, pointer: &str, index: usize) -> Value {
    let mut edited = board.clone();
    edited
        .pointer_mut(pointer)
        .and_then(Value::as_array_mut)
        .expect("a sequence")
        .remove(index);
    edited
}

// An edit that removes a keyed item changes none of the item's `immutable` fields. The board's
// first archived column holds an `immutable` title and its first card an `immutable` done, and
// each kind of writer removes the column and, apart, the card. A writer whose changes to the
// title need approval removes the column without approval.
#[test]
fn an_edit_that_removes_a_keyed_item_changes_none_of_its_immutable_fields() {
    let base = wire_document(BOARD);
    let without_column = removed(&base, "/archive", 0);
    let without_card = removed(&base, "/archive/0/cards", 0);

    for (client, kind) in [&without_column, &without_card]
        .into_iter()
        .flat_map(|client| KINDS.map(|kind| (client, kind)))
    {
        let conflicts = conflicting_field_paths(BOARD, &base, client, &base, kind);
        assert!(conflicts.is_empty(), "{kind:?}: {conflicts:?}");
    }
    let proposing = board_whose_agents_propose_an_archived_title();
    let by_an_agent =
        conflicting_field_paths(proposing, &base, &without_column, &base, ActorKind::Agent);
    assert!(by_an_agent.is_empty(), "{by_an_agent:?}");
}

#[test]
fn an_immutable_field_of_a_keyed_item_the_base_holds_refuses_any_change() {
    let base = wire_document(BOARD);
    let column = base["archive"][0]["column_id"].as_str().expect("a column");
    let card = base["archive"][0]["cards"][0]["card_id"]
        .as_str()
        .expect("a card");
    let retitled = with(&base, "/archive/0/title", json!("Retitled"));
    let recarded = with(&base, "/archive/0/cards/0/done", json!(false));

    assert_eq!(
        conflicting_field_paths(BOARD, &base, &retitled, &base, ActorKind::Human),
        [format!("archive[{column}].title")]
    );
    assert_eq!(
        conflicting_field_paths(BOARD, &base, &recarded, &base, ActorKind::Human),
        [format!("archive[{column}].cards[{card}].done")]
    );
}

#[test]
fn an_edit_adds_a_keyed_item_the_accepted_document_holds_only_with_the_same_immutable_value() {
    let base = wire_document(BOARD);
    let mine = appended(&base, "/archive", added_column("Mine"));
    let theirs = appended(&base, "/archive", added_column("Theirs"));

    assert_eq!(
        conflicting_field_paths(BOARD, &base, &mine, &theirs, ActorKind::Human),
        ["archive[added].title"]
    );
    let agreed = conflicting_field_paths(BOARD, &base, &mine, &mine, ActorKind::Human);
    assert!(agreed.is_empty(), "{agreed:?}");
}

#[test]
fn a_kind_of_writer_adds_a_keyed_item_only_as_it_may_create_a_document() {
    let base = wire_document(BOARD);
    let added = appended(&base, "/archive", added_column("Added"));

    assert_eq!(
        conflicting_field_paths(BOARD, &base, &added, &base, ActorKind::Agent),
        ["archive[added].wip_limit"]
    );
    let by_a_person = conflicting_field_paths(BOARD, &base, &added, &base, ActorKind::Human);
    assert!(by_a_person.is_empty(), "{by_a_person:?}");
    let mut limited: Vec<String> = added["archive"]
        .as_array()
        .expect("the archive")
        .iter()
        .map(|column| {
            format!(
                "archive[{}].wip_limit",
                column["column_id"].as_str().unwrap()
            )
        })
        .collect();
    limited.sort();
    assert_eq!(
        creation_conflicting_field_paths(BOARD, &added, ActorKind::Agent),
        limited
    );
}

/// `BOARD` with an agent's change to an archived column's `immutable` title
/// needing approval.
fn board_whose_agents_propose_an_archived_title() -> &'static GeneratedCollaborationEntitySpec {
    use clerkenwell_notebook::GeneratedWriterConflict;
    let fields: Vec<GeneratedCollaborationFieldSpec> = BOARD
        .fields
        .iter()
        .map(|field| GeneratedCollaborationFieldSpec {
            writers: if field.path == "archive.*.title" {
                &[GeneratedWriterConflict {
                    kind: ActorKind::Agent,
                    conflict: GeneratedWriterPolicy::Propose,
                }]
            } else {
                field.writers
            },
            ..*field
        })
        .collect();
    Box::leak(Box::new(GeneratedCollaborationEntitySpec {
        fields: fields.leak(),
        ..*BOARD
    }))
}

#[test]
fn a_kind_that_proposes_an_immutable_field_sets_it_on_a_keyed_item_it_adds_with_approval() {
    let plan = board_whose_agents_propose_an_archived_title();
    let base = wire_document(BOARD);
    let server = seed(plan, &base);
    let base_frontier = server.accepted_frontier_base64();
    let seeded = server.export_update_base64().expect("export seed");
    let assess = |edited: &Value, kind: ActorKind| {
        let mut replica = hydrate(plan, &seeded);
        replica.replace_document(edited).expect("edit client");
        let update = replica
            .export_incremental_update_base64(&base_frontier)
            .expect("export edit");
        server
            .assess_update(&base_frontier, plan.schema_version, &update, kind)
            .expect("assess")
    };
    let mut column = added_column("Added");
    column
        .as_object_mut()
        .expect("a column")
        .remove("wip_limit");
    let added = appended(&base, "/archive", column);

    let by_an_agent = assess(&added, ActorKind::Agent);
    assert_eq!(by_an_agent.requires_proposal, ["archive[added].title"]);
    assert!(
        by_an_agent.conflicts.is_empty(),
        "{:?}",
        by_an_agent.conflicts
    );

    let by_a_person = assess(&added, ActorKind::Human);
    assert!(
        by_a_person.requires_proposal.is_empty(),
        "{:?}",
        by_a_person.requires_proposal
    );
    assert!(
        by_a_person.conflicts.is_empty(),
        "{:?}",
        by_a_person.conflicts
    );

    let held = base["archive"][0]["column_id"].as_str().expect("a column");
    let retitled = assess(
        &with(&base, "/archive/0/title", json!("Retitled")),
        ActorKind::Agent,
    );
    assert_eq!(
        retitled.requires_proposal,
        [format!("archive[{held}].title")]
    );
    assert_eq!(
        retitled.conflicts,
        [format!("archive[{held}].title")],
        "approval does not let a kind change an immutable field"
    );
}

/// `plan` with the field at `path` judged by `conflict`.
fn with_conflict(
    plan: &GeneratedCollaborationEntitySpec,
    path: &str,
    conflict: GeneratedCollaborationConflict,
) -> GeneratedCollaborationEntitySpec {
    let fields: Vec<_> = plan
        .fields
        .iter()
        .map(|field| GeneratedCollaborationFieldSpec {
            conflict: if field.path == path {
                conflict
            } else {
                field.conflict
            },
            ..*field
        })
        .collect();
    assert!(fields.iter().any(|field| field.path == path), "{path}");
    GeneratedCollaborationEntitySpec {
        fields: fields.leak(),
        ..*plan
    }
}

// A move is a change to the member that names an item's parent, judged per
// item by that member's policy. Under `explicit`, a move is refused where the
// accepted document has meanwhile moved the same item elsewhere, and the
// refusal names the member by the item's identity. The same move is accepted
// where the accepted document made the same move, moved another item, or
// edited another member of the moved item; and under `lastWriterWins` it is
// accepted against any of them.
#[test]
fn a_move_is_judged_by_the_policy_of_the_member_that_names_the_parent() {
    let base = outline(&[("a", None), ("b", None), ("c", None), ("d", None)]);
    let beneath = |item: &str, parent: &str| {
        let mut moved = base.clone();
        for held in items_mut(&mut moved, "/items") {
            if held["item_id"] == item {
                held["parent_id"] = json!(parent);
            }
        }
        moved
    };
    let client = beneath("c", "a");
    let moved_elsewhere = beneath("c", "b");
    let another_moved = beneath("d", "b");
    let edited = with(&base, "/items/2/text", json!("Text of c, edited"));
    let explicit = with_conflict(
        OUTLINE,
        "items.*.parent_id",
        GeneratedCollaborationConflict::Explicit,
    );
    let last_writer_wins = with_conflict(
        OUTLINE,
        "items.*.parent_id",
        GeneratedCollaborationConflict::LastWriterWins,
    );

    for kind in KINDS {
        let judged = |plan: &GeneratedCollaborationEntitySpec, current: &Value| {
            conflicting_field_paths(plan, &base, &client, current, kind)
        };
        assert_eq!(
            judged(&explicit, &moved_elsewhere),
            ["items[c].parent_id"],
            "{kind:?}"
        );
        for accepted in [&base, &client, &another_moved, &edited] {
            assert!(
                judged(&explicit, accepted).is_empty(),
                "{kind:?} {accepted}"
            );
        }
        for accepted in [&base, &client, &moved_elsewhere, &another_moved, &edited] {
            assert!(
                judged(&last_writer_wins, accepted).is_empty(),
                "{kind:?} {accepted}"
            );
        }
    }
}
