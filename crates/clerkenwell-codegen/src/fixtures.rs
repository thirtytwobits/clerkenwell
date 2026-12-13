//! The two fixture corpora both language bindings are tested against: one
//! snapshot and one patch per patch kind for every projection, and one sample
//! document with its operations for every collaborative entity.

use crate::definition::{CollaborationEntity, CollaborationField, Definition, Materialization};
use crate::error::{refuse, Result};
use crate::json::{Json, Object};
use crate::names::kebab_identifier;
use crate::schema::{
    has_type, is_externally_tagged, nullable_inner, object_at, other_members_schema,
    primitive_union_types, read_string_array, resolve_ref, stringify_or_undefined,
    value_meets_bounds,
};
use crate::validate::{collaboration_path_presence, contract_property};

/// The collaboration fixture corpus.
pub fn render_collaboration_fixtures(definition: &Definition) -> Result<String> {
    let collaboration = definition.collaboration();
    let mut entities = Vec::new();
    for entity in collaboration.entities() {
        entities.push(collaboration_entity_fixture(definition, entity)?.into());
    }
    let mut corpus = Object::new();
    corpus.insert(
        "collaborationDefinitionVersion",
        collaboration.version().into(),
    );
    corpus.insert("entities", Json::Array(entities));
    Ok(format!("{}\n", Json::Object(corpus).stringify_pretty()))
}

fn collaboration_entity_fixture(
    definition: &Definition,
    entity: CollaborationEntity,
) -> Result<Object> {
    let fields: Vec<CollaborationField> = entity.fields().collect();
    let sequence_fields: Vec<&CollaborationField> = fields
        .iter()
        .filter(|field| field.holds_keyed_items())
        .collect();
    let mut document = Object::new();
    for field in &fields {
        if field.path.contains(".*.") || field.is_derived() || field.holds_keyed_items() {
            continue;
        }
        let value = collaboration_fixture_value(definition, entity.name, field, "value")?;
        set_fixture_path(&mut document, field.path, value);
    }
    for sequence in direct_child_sequences(&fields, None) {
        let items = sequence_items(definition, entity.name, &fields, sequence)?;
        set_fixture_path(&mut document, sequence.path, Json::Array(items));
    }
    // A derived field is written by whoever owns the document, never left out
    // by a client: the substrate refuses a sequence item with no identity. A
    // field its parent requires is left out only with the optional group
    // holding it. A fixture's tree items are root items, which name no parent.
    let mut optional_paths: Vec<String> = Vec::new();
    for field in fields
        .iter()
        .filter(|field| !field.is_derived() && !field.is_tree_parent())
    {
        let path = if !field.required_in_parent() {
            Some(field.path.to_owned())
        } else if !field.required() {
            optional_group(definition, entity.name, field.path)?
        } else {
            None
        };
        if let Some(path) = path.filter(|path| !optional_paths.contains(path)) {
            optional_paths.push(path);
        }
    }

    let mut scalar = Object::new();
    let explicit_scalar = fields
        .iter()
        .find(|field| field.storage_kind() == "scalar" && field.conflict() == "explicit");
    scalar.insert_some("path", explicit_scalar.map(|field| field.path.into()));
    let updated = match explicit_scalar {
        Some(field) => scalar_update_value(definition, entity.name, field)?,
        None => "updated-value".into(),
    };
    scalar.insert("value", updated);
    let sequence_operation = |key: &str, value: Json| -> Json {
        Json::Array(
            sequence_fields
                .iter()
                .map(|field| {
                    let mut operation = Object::new();
                    operation.insert("path", field.path.into());
                    operation.insert(key, value.clone());
                    operation.into()
                })
                .collect(),
        )
    };
    let mut operations = Object::new();
    operations.insert("scalar", scalar.into());
    operations.insert(
        "reorder",
        sequence_operation("order", Json::Array(vec![1.0.into(), 0.0.into()])),
    );
    operations.insert("delete", sequence_operation("index", 0.0.into()));
    let optional_paths: Vec<&str> = optional_paths.iter().map(String::as_str).collect();
    operations.insert("optionalPresent", optional_paths.clone().into());
    operations.insert("optionalAbsent", optional_paths.into());

    let first_sequence = sequence_fields.first().map(|field| Json::from(field.path));
    let invalid_sequence = |kind: &str| -> Json {
        let mut invalid = Object::new();
        invalid.insert("kind", kind.into());
        invalid.insert_some("sequencePath", first_sequence.clone());
        invalid.into()
    };
    let mut unsupported_version = Object::new();
    unsupported_version.insert("kind", "unsupportedSchemaVersion".into());
    unsupported_version.insert("schemaVersion", (entity.schema_version() + 1.0).into());

    let mut fixture = Object::new();
    fixture.insert("entity", entity.name.into());
    fixture.insert("schemaVersion", entity.schema_version().into());
    fixture.insert("wireDocument", document.into());
    fixture.insert("operations", operations.into());
    fixture.insert(
        "invalid",
        Json::Array(vec![
            invalid_sequence("missingIdentity"),
            invalid_sequence("duplicateIdentity"),
            unsupported_version.into(),
        ]),
    );
    Ok(fixture)
}

fn collaboration_fixture_value(
    definition: &Definition,
    entity_name: &str,
    field: &CollaborationField,
    suffix: &str,
) -> Result<Json> {
    let path = field.path;
    Ok(match field.codec() {
        "integer" => 1.0.into(),
        "number" | "optionalNumber" => 1.5.into(),
        "boolean" => true.into(),
        "blobRef" => blob_ref_sample(&format!("{path}-{suffix}")),
        "string" | "optionalString" => {
            let declared = collaboration_field_declared_schema(definition, entity_name, path)?;
            match declared
                .and_then(|schema| schema.get("enum"))
                .and_then(Json::as_array)
            {
                Some(values) => values.first().cloned().unwrap_or(Json::Null),
                None => format!("{}-{suffix}", kebab_identifier(path)).into(),
            }
        }
        "propertyText" => {
            let mut value = Object::new();
            value.insert("$mime", "text/markdown".into());
            value.insert("value", format!("{path} {suffix}").into());
            value.into()
        }
        "richText" => {
            let mut value = Object::new();
            value.insert("text", format!("{path} {suffix}").into());
            value.into()
        }
        "stringList" => Json::Array(vec![format!("{}-{suffix}", kebab_identifier(path)).into()]),
        "structuredJson" => {
            let reference = field
                .value_schema()
                .expect("validation requires a structuredJson schema");
            let schema = resolve_ref(
                definition,
                reference,
                &format!("collaboration field {path}"),
            )?;
            let sample = sample_value(definition, schema, Some(suffix), None)?;
            if !matches!(field.storage_kind(), "structuredMap" | "structuredDocument") {
                Json::Array(vec![sample])
            } else if sample.as_object().is_some_and(Object::is_empty) {
                open_map_fixture_sample(definition, schema, path, suffix)?
            } else {
                sample
            }
        }
        "identity" | "keyedSequence" => format!("{}-{suffix}", kebab_identifier(path)).into(),
        other => unreachable!("the meta-schema admits no codec {other:?}"),
    })
}

/// A blob reference of the kind `fixture` whose digest is the hex of `seed`'s
/// bytes, padded or cut to 64 digits, so different seeds name different blobs.
fn blob_ref_sample(seed: &str) -> Json {
    let mut digest: String = seed.bytes().map(|byte| format!("{byte:02x}")).collect();
    digest.truncate(64);
    format!("fixture/{digest:0<64}").into()
}

/// A value of `field`'s codec and declared schema other than its sample value.
fn scalar_update_value(
    definition: &Definition,
    entity_name: &str,
    field: &CollaborationField,
) -> Result<Json> {
    Ok(match field.codec() {
        "integer" => 2.0.into(),
        "number" | "optionalNumber" => 2.5.into(),
        "boolean" => false.into(),
        "blobRef" => blob_ref_sample("updated-value"),
        _ => {
            let declared =
                collaboration_field_declared_schema(definition, entity_name, field.path)?;
            match declared
                .and_then(|schema| schema.get("enum"))
                .and_then(Json::as_array)
            {
                Some(values) => values
                    .get(1)
                    .or(values.first())
                    .cloned()
                    .unwrap_or(Json::Null),
                None => "updated-value".into(),
            }
        }
    })
}

/// An open map sampled from declared properties alone is `{}`, which leaves the
/// field's merge behaviour without coverage: emit one entry shaped by
/// `additionalProperties`.
fn open_map_fixture_sample(
    definition: &Definition,
    schema: &Object,
    path: &str,
    suffix: &str,
) -> Result<Json> {
    let stem = kebab_identifier(path);
    let entry = match object_at(schema, "additionalProperties") {
        Some(additional) if !has_type(additional, "json") => {
            sample_value(definition, additional, Some(suffix), None)?
        }
        _ => format!("{stem}-{suffix}").into(),
    };
    let mut sample = Object::new();
    sample.insert(format!("{stem}-key"), entry);
    Ok(sample.into())
}

/// Follows `$ref` until it reaches a schema that is not one.
fn resolve_fixture_schema_refs<'a>(
    definition: &'a Definition,
    schema: &'a Object,
) -> Result<&'a Object> {
    let mut current = schema;
    while current.get("$ref").is_some() {
        current = resolve_ref(definition, current, "collaboration entity schema")?;
    }
    Ok(current)
}

/// The entity schema property a collaboration field path names, so fixtures
/// can honour constraints the codec alone does not carry.
fn collaboration_field_declared_schema<'a>(
    definition: &'a Definition,
    entity_name: &str,
    path: &str,
) -> Result<Option<&'a Object>> {
    let Some(entity) = definition.entity(entity_name) else {
        return Ok(None);
    };
    let mut current = resolve_fixture_schema_refs(definition, entity.schema())?;
    for segment in path.split('.') {
        if segment == "*" {
            let Some(items) = object_at(current, "items") else {
                return Ok(None);
            };
            current = resolve_fixture_schema_refs(definition, items)?;
            continue;
        }
        let Some(property) =
            object_at(current, "properties").and_then(|properties| object_at(properties, segment))
        else {
            return Ok(None);
        };
        current = resolve_fixture_schema_refs(definition, property)?;
    }
    Ok(Some(current))
}

fn sequence_items(
    definition: &Definition,
    entity_name: &str,
    fields: &[CollaborationField],
    sequence: &CollaborationField,
) -> Result<Vec<Json>> {
    let identity_path = sequence
        .storage_setting("identityPath")
        .expect("validation requires the identityPath of a keyed sequence or a tree");
    let prefix = format!("{}.*.", sequence.path);
    let mut items = Vec::new();
    for suffix in ["one", "two"] {
        let mut item = Object::new();
        set_fixture_path(
            &mut item,
            identity_path,
            format!("{}-{suffix}", kebab_identifier(entity_name)).into(),
        );
        for field in direct_item_fields(fields, sequence.path) {
            if field.is_derived() || field.is_tree_parent() {
                continue;
            }
            let value = collaboration_fixture_value(definition, entity_name, field, suffix)?;
            set_fixture_path(&mut item, &field.path[prefix.len()..], value);
        }
        for child in direct_child_sequences(fields, Some(sequence.path)) {
            let child_items = sequence_items(definition, entity_name, fields, child)?;
            set_fixture_path(
                &mut item,
                &child.path[prefix.len()..],
                Json::Array(child_items),
            );
        }
        items.push(item.into());
    }
    Ok(items)
}

/// Keyed sequences directly under `parent` (the document root when `None`).
fn direct_child_sequences<'f, 'a>(
    fields: &'f [CollaborationField<'a>],
    parent: Option<&str>,
) -> Vec<&'f CollaborationField<'a>> {
    fields
        .iter()
        .filter(|field| {
            if !field.holds_keyed_items() {
                return false;
            }
            match parent {
                None => !field.path.contains(".*."),
                Some(parent) => {
                    let prefix = format!("{parent}.*.");
                    field.path.starts_with(&prefix) && !field.path[prefix.len()..].contains(".*.")
                }
            }
        })
        .collect()
}

/// Non-sequence fields of one item of the sequence at `sequence_path`.
fn direct_item_fields<'f, 'a>(
    fields: &'f [CollaborationField<'a>],
    sequence_path: &str,
) -> Vec<&'f CollaborationField<'a>> {
    let prefix = format!("{sequence_path}.*.");
    fields
        .iter()
        .filter(|field| {
            !field.holds_keyed_items()
                && field.path.starts_with(&prefix)
                && !field.path[prefix.len()..].contains(".*.")
        })
        .collect()
}

/// Assigns `value` at the dotted `path`, replacing whatever non-object stands
/// in the way.
fn set_fixture_path(root: &mut Object, path: &str, value: Json) {
    let mut segments: Vec<&str> = path.split('.').collect();
    let last = segments.pop().expect("split yields at least one segment");
    let mut current = root;
    for segment in segments {
        if !matches!(current.get(segment), Some(Json::Object(_))) {
            current.insert(segment, Object::new().into());
        }
        current = current
            .get_mut(segment)
            .and_then(Json::as_object_mut)
            .expect("inserted above");
    }
    current.insert(last, value);
}

/// The projection contract fixture corpus.
pub fn render_contract_fixtures(definition: &Definition) -> Result<String> {
    let mut projections = Vec::new();
    for projection in definition.projections() {
        let name = projection.name;
        let snapshot_schema = resolve_ref(
            definition,
            projection.snapshot(),
            &format!("projections.{name}.snapshot"),
        )?;
        let patch_schema = resolve_ref(
            definition,
            projection.patch(),
            &format!("projections.{name}.patch"),
        )?;
        let materialization = projection.materialization();
        let snapshot = prepare_fixture_snapshot(
            sample_schema_value(definition, snapshot_schema)?,
            materialization,
        );
        let kind_schema = contract_property(
            patch_schema,
            "kind",
            &format!("projections.{name}.patch.kind"),
        )?;
        let kinds = read_string_array(
            kind_schema.get("enum"),
            &format!("projections.{name}.patch.kind.enum"),
        )?;
        let mut cases = Vec::new();
        for kind in kinds {
            let updates_field = materialization.setting("updatesField").filter(|field| {
                materialization.strategy() == "replaceOrRemove" && !field.is_empty()
            });
            let sampled_changes = match updates_field {
                Some(field) => sample_schema_value(
                    definition,
                    contract_property(patch_schema, field, "update changes")?,
                )?,
                None => Object::new().into(),
            };
            let (patch, expected) =
                projection_fixture_case(materialization, kind, &snapshot, &sampled_changes)?;
            let mut transported = Object::new();
            transported.insert("projection", name.into());
            transported.insert("value", patch.into());
            let mut case = Object::new();
            case.insert("kind", kind.into());
            case.insert("patch", transported.into());
            case.insert("expectedSnapshot", expected);
            cases.push(case.into());
        }
        let mut transported = Object::new();
        transported.insert("projection", name.into());
        transported.insert("value", snapshot);
        let mut fixture = Object::new();
        fixture.insert("projection", name.into());
        fixture.insert("strategy", materialization.strategy().into());
        fixture.insert("snapshot", transported.into());
        fixture.insert("cases", Json::Array(cases));
        projections.push(fixture.into());
    }
    let mut corpus = Object::new();
    corpus.insert("version", 1.0.into());
    corpus.insert("projections", Json::Array(projections));
    Ok(format!("{}\n", Json::Object(corpus).stringify_pretty()))
}

/// A keyed or sequenced snapshot gets exactly one item with a known identity.
fn prepare_fixture_snapshot(sampled: Json, plan: Materialization) -> Json {
    let strategy = plan.strategy();
    if strategy != "keyedCollection" && strategy != "sequencedText" {
        return sampled;
    }
    let mut snapshot = sampled.as_object().cloned().unwrap_or_default();
    let collection_field = plan.required("collectionField");
    let mut item = first_object_item(snapshot.get(collection_field))
        .cloned()
        .unwrap_or_default();
    item.insert(plan.required("itemIdentityField"), "fixture-id".into());
    if strategy == "sequencedText" {
        item.insert(
            plan.required("snapshotOutputField"),
            empty_output(plan).into(),
        );
    }
    snapshot.insert(collection_field, Json::Array(vec![item.into()]));
    snapshot.into()
}

fn empty_output(plan: Materialization) -> Object {
    let mut output = Object::new();
    output.insert(plan.required("sequenceField"), 0.0.into());
    output.insert(plan.required("textField"), "".into());
    output
}

fn first_object_item(collection: Option<&Json>) -> Option<&Object> {
    collection?.as_array()?.first()?.as_object()
}

/// The most characters a fixture string holds.
const FIXTURE_STRING_LIMIT: usize = 1 << 20;

/// A sample value of `schema`: required properties only, the first enum value,
/// the first union member, the first tagged variant.
fn sample_schema_value(definition: &Definition, schema: &Object) -> Result<Json> {
    sample_value(definition, schema, None, None)
}

/// A sample value of `schema`, as [`sample_schema_value`] samples it. With a
/// `suffix`, each free string names the property `key` holding it and the
/// suffix; enum values, constants and tags are kept, and each value meets
/// its bounds.
fn sample_value(
    definition: &Definition,
    schema: &Object,
    suffix: Option<&str>,
    key: Option<&str>,
) -> Result<Json> {
    sample_within(definition, schema, suffix, key, true)
}

/// [`sample_value`], giving each open object an undeclared member when
/// `extend` holds. The value of such a member is sampled without, so an open
/// object whose other members are of its own type has a finite sample.
fn sample_within(
    definition: &Definition,
    schema: &Object,
    suffix: Option<&str>,
    key: Option<&str>,
    extend: bool,
) -> Result<Json> {
    if schema.get("$ref").is_some() {
        return sample_within(
            definition,
            resolve_ref(definition, schema, "fixture schema")?,
            suffix,
            key,
            extend,
        );
    }
    if let Some(constant) = schema.get("const") {
        return Ok(constant.clone());
    }
    // A nullable schema's sample is a value of the schema beside `null`.
    if let Some(inner) = nullable_inner(schema) {
        return sample_within(definition, &inner, suffix, key, extend);
    }
    // An externally tagged union's sample is its first data variant.
    if is_externally_tagged(schema) {
        let (tag, variant) = object_at(schema, "oneOf")
            .and_then(|variants| variants.iter().next())
            .expect("validation requires a data variant");
        let variant = variant
            .as_object()
            .expect("validation requires object variants");
        let mut sample = Object::new();
        sample.insert(
            tag,
            sample_within(definition, variant, suffix, key, extend)?,
        );
        return Ok(sample.into());
    }
    if let Some(values) = schema.get("enum").and_then(Json::as_array) {
        let Some(value) = values
            .iter()
            .find(|value| value_meets_bounds(schema, value))
        else {
            return refuse(
                "Cannot generate a fixture for an enum none of whose values meets its bounds.",
            );
        };
        return Ok(value.clone());
    }
    // A union's sample is of its first member its constraints leave values of.
    if let Some(members) = primitive_union_types(schema)? {
        let mut refusal = None;
        for member_type in members {
            let mut member = schema.clone();
            member.insert("type", member_type.into());
            match sample_within(definition, &member, suffix, key, extend) {
                Ok(sample) => return Ok(sample),
                Err(error) => refusal = Some(error),
            }
        }
        return Err(refusal.expect("a union has members"));
    }
    let schema_type = schema.get("type");
    Ok(match schema_type.and_then(Json::as_str) {
        Some("string") => {
            let mut sample = match (suffix, key) {
                (None, _) => "fixture".to_owned(),
                (Some(suffix), Some(key)) => format!("{}-{suffix}", kebab_identifier(key)),
                (Some(suffix), None) => format!("{suffix}-value"),
            };
            let min_length = schema
                .get("minLength")
                .and_then(Json::as_f64)
                .unwrap_or(0.0);
            if min_length > FIXTURE_STRING_LIMIT as f64 {
                return refuse(format!(
                    "Cannot generate a fixture for a string schema whose minLength exceeds the {FIXTURE_STRING_LIMIT} characters a fixture string holds."
                ));
            }
            let min_length = min_length as usize;
            let length = sample.chars().count();
            sample.push_str(&"x".repeat(min_length.saturating_sub(length)));
            sample.into()
        }
        Some(numeric @ ("integer" | "number")) => {
            bounded_sample(schema, numeric == "integer")?.into()
        }
        Some("boolean") => true.into(),
        Some("blobRef") => blob_ref_sample(suffix.unwrap_or("fixture")),
        Some("json") | Some("null") => Json::Null,
        Some("array") => {
            let items = object_at(schema, "items").expect("validation requires array items");
            Json::Array(vec![sample_within(
                definition, items, suffix, None, extend,
            )?])
        }
        Some("object") => {
            if let Some(variants) = object_at(schema, "oneOf") {
                let (tag, variant) = variants
                    .iter()
                    .next()
                    .expect("validation requires a variant");
                let discriminator = schema
                    .get("discriminator")
                    .and_then(Json::as_str)
                    .expect("validation requires a discriminator");
                let mut sample = Object::new();
                sample.insert(discriminator, tag.into());
                let variant = variant
                    .as_object()
                    .expect("validation requires object variants");
                if let Json::Object(fields) =
                    sample_within(definition, variant, suffix, key, extend)?
                {
                    sample.spread(&fields);
                }
                return Ok(sample.into());
            }
            let required = read_string_array(schema.get("required"), "fixture required")?;
            let mut sample = Object::new();
            if let Some(properties) = object_at(schema, "properties") {
                for (property, property_schema) in properties.iter() {
                    if required.contains(&property) {
                        let property_schema = property_schema
                            .as_object()
                            .expect("validation requires object property schemas");
                        sample.insert(
                            property,
                            sample_within(
                                definition,
                                property_schema,
                                suffix,
                                Some(property),
                                extend,
                            )?,
                        );
                    }
                }
            }
            // An open object's sample holds one member it does not declare.
            if let (true, Some(properties), Some(additional)) = (
                extend,
                object_at(schema, "properties"),
                other_members_schema(schema),
            ) {
                let mut name = "other-member".to_owned();
                while properties.contains_key(&name) {
                    name.push('-');
                }
                let value = if has_type(additional, "json") {
                    "other-value".into()
                } else {
                    sample_within(definition, additional, suffix, Some(&name), false)?
                };
                sample.insert(name, value);
            }
            sample.into()
        }
        _ => {
            return refuse(format!(
                "Cannot generate fixture for schema type {}.",
                stringify_or_undefined(schema_type)
            ))
        }
    })
}

/// 1, or the bound nearest it of a schema that excludes 1; an integer
/// schema's sample is an integer an `i64` holds, as the Rust model's integers
/// are.
fn bounded_sample(schema: &Object, integer: bool) -> Result<f64> {
    let mut sample: f64 = 1.0;
    if let Some(minimum) = schema.get("minimum").and_then(Json::as_f64) {
        if sample < minimum {
            sample = if integer { minimum.ceil() } else { minimum };
        }
    }
    if let Some(maximum) = schema.get("maximum").and_then(Json::as_f64) {
        if sample > maximum {
            sample = if integer { maximum.floor() } else { maximum };
        }
    }
    let within = |bound: &str, holds: fn(f64, f64) -> bool| {
        schema
            .get(bound)
            .and_then(Json::as_f64)
            .is_none_or(|limit| holds(sample, limit))
    };
    let held = within("minimum", |value, limit| value >= limit)
        && within("maximum", |value, limit| value <= limit);
    let representable = !integer || (sample >= i64::MIN as f64 && sample < -(i64::MIN as f64));
    if !held || !representable {
        return refuse(
            "Cannot generate a fixture for an integer schema whose bounds admit no integer an i64 holds.",
        );
    }
    Ok(sample)
}

/// One patch of `kind` and the snapshot applying it to `snapshot` yields.
fn projection_fixture_case(
    plan: Materialization,
    kind: &str,
    sampled_snapshot: &Json,
    sampled_changes: &Json,
) -> Result<(Object, Json)> {
    let snapshot = sampled_snapshot.as_object().cloned().unwrap_or_default();
    let mut patch = Object::new();
    patch.insert("kind", kind.into());
    match plan.strategy() {
        "keyedCollection" => {
            let collection_field = plan.required("collectionField");
            let item: Json = match first_object_item(snapshot.get(collection_field)) {
                Some(item) => item.clone().into(),
                None => {
                    let mut item = Object::new();
                    item.insert(plan.required("itemIdentityField"), "fixture-id".into());
                    item.into()
                }
            };
            let mut keyed_snapshot = snapshot.clone();
            keyed_snapshot.insert(collection_field, Json::Array(vec![item.clone()]));
            match kind {
                "reset" => {
                    patch.insert(collection_field, Json::Array(vec![item]));
                    Ok((patch, keyed_snapshot.into()))
                }
                "upsert" => {
                    patch.insert(plan.required("itemField"), item);
                    Ok((patch, keyed_snapshot.into()))
                }
                "remove" => {
                    patch.insert(plan.required("patchIdentityField"), "fixture-id".into());
                    keyed_snapshot.insert(collection_field, Json::Array(Vec::new()));
                    Ok((patch, keyed_snapshot.into()))
                }
                _ => refuse(format!("Unsupported keyed fixture patch kind {kind}.")),
            }
        }
        "sequencedText" => {
            let collection_field = plan.required("collectionField");
            let item_identity_field = plan.required("itemIdentityField");
            let output_field = plan.required("snapshotOutputField");
            let sequence_field = plan.required("sequenceField");
            let text_field = plan.required("textField");
            let item = match first_object_item(snapshot.get(collection_field)) {
                Some(item) => item.clone(),
                None => {
                    let mut item = Object::new();
                    item.insert(item_identity_field, "fixture-id".into());
                    item.insert(output_field, empty_output(plan).into());
                    item
                }
            };
            let mut stream_snapshot = snapshot.clone();
            stream_snapshot.insert(collection_field, Json::Array(vec![item.clone().into()]));
            match kind {
                "reset" => {
                    patch.spread(&stream_snapshot);
                    Ok((patch, stream_snapshot.into()))
                }
                "output" => {
                    let current_output = item.get(output_field).and_then(Json::as_object);
                    let sequence = current_output
                        .and_then(|output| output.get(sequence_field))
                        .and_then(Json::as_f64)
                        .map_or(1.0, |sequence| sequence + 1.0);
                    let text = current_output
                        .and_then(|output| output.get(text_field))
                        .and_then(Json::as_str)
                        .unwrap_or("");
                    patch.insert_some(
                        plan.required("patchIdentityField"),
                        item.get(item_identity_field).cloned(),
                    );
                    let mut delta = Object::new();
                    delta.insert(sequence_field, sequence.into());
                    delta.insert(plan.required("deltaTextField"), "fixture".into());
                    patch.insert(plan.required("patchOutputField"), delta.into());
                    let mut output = Object::new();
                    output.insert(sequence_field, sequence.into());
                    output.insert(text_field, format!("{text}fixture").into());
                    let mut next_item = item.clone();
                    next_item.insert(output_field, output.into());
                    let mut expected = stream_snapshot.clone();
                    expected.insert(collection_field, Json::Array(vec![next_item.into()]));
                    Ok((patch, expected.into()))
                }
                _ => refuse(format!(
                    "Unsupported sequenced-text fixture patch kind {kind}."
                )),
            }
        }
        "replaceOrRemove" => {
            if kind == "update" {
                let update_field = plan.required("updateField");
                let changes: Object = sampled_changes
                    .as_object()
                    .map(|changes| {
                        changes
                            .iter()
                            .map(|(key, value)| {
                                let value = if value.as_array().is_some() {
                                    Json::Array(Vec::new())
                                } else {
                                    value.clone()
                                };
                                (key, value)
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let mut patch = patch;
                patch.insert(plan.required("updatesField"), changes.clone().into());
                let mut target = snapshot
                    .get(update_field)
                    .and_then(Json::as_object)
                    .cloned()
                    .unwrap_or_default();
                target.spread(&changes);
                let mut expected = snapshot.clone();
                expected.insert(update_field, target.into());
                return Ok((patch, expected.into()));
            }
            if kind == "replace" {
                return Ok((patch_for_snapshot(plan, &snapshot), snapshot.into()));
            }
            if plan.setting("removeMode") == Some("nullSnapshot") {
                return Ok((patch, Json::Null));
            }
            let mut expected = snapshot.clone();
            expected.insert(plan.required("removeField"), Json::Null);
            Ok((patch, expected.into()))
        }
        "replace" => Ok((patch_for_snapshot(plan, &snapshot), snapshot.into())),
        "reset" => {
            patch.spread(&snapshot);
            Ok((patch, snapshot.into()))
        }
        other => unreachable!("the meta-schema admits no strategy {other:?}"),
    }
}

fn patch_for_snapshot(plan: Materialization, snapshot: &Object) -> Object {
    let mut patch = Object::new();
    patch.insert("kind", "replace".into());
    if plan.setting("snapshotMode") == Some("field") {
        patch.insert(plan.required("snapshotField"), snapshot.clone().into());
        return patch;
    }
    let omitted = plan.snapshot_omit_fields().unwrap_or_default();
    for (field, value) in snapshot.iter() {
        if !omitted.contains(&field) {
            patch.insert(field, value.clone());
        }
    }
    patch
}

/// The nearest group enclosing `path` that its own parent may leave out, up
/// to the item of the innermost sequence holding it.
fn optional_group(definition: &Definition, entity: &str, path: &str) -> Result<Option<String>> {
    let mut group = path;
    while let Some((parent, _)) = group.rsplit_once('.') {
        if parent.ends_with('*') {
            return Ok(None);
        }
        let presence = collaboration_path_presence(definition, entity, parent)?
            .expect("a field's parent resolves wherever the field does");
        if !presence.required_in_parent {
            return Ok(Some(parent.to_owned()));
        }
        group = parent;
    }
    Ok(None)
}
