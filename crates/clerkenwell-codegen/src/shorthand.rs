//! Expand schema-derived fields and standard import mutations to the explicit definition.
use std::collections::BTreeSet;

use crate::definition::Fields;
use crate::error::{refuse, Error, Result};
use crate::json::{Json, Object};
use crate::names::pascal_identifier;
use crate::schema::{local_reference_name, object_at, read_string_array};
use crate::validate::check_meta_schema;

const ANNOTATION: &str = "x-clerkenwell";

/// An import mutation the generator declares for a collaborative entity.
#[derive(Clone, Debug)]
pub(crate) struct GeneratedImport {
    /// The entity whose documents the mutation imports into.
    pub entity: String,
    /// The entity's id, which the mutation's result names the document by.
    pub id: String,
    /// The type of the mutation's parameters.
    pub params: String,
    /// The type of the mutation's result.
    pub result: String,
}

/// Expands `document`'s shorthand, and returns the import mutations the
/// expansion declares.
pub(crate) fn expand(document: &mut Object) -> Result<Vec<GeneratedImport>> {
    let collaboration = document
        .object_field("collaboration")
        .object_field("entities");
    let shorthand: Vec<_> = collaboration
        .iter()
        .filter_map(|(name, plan)| {
            let plan = plan.as_object().expect("validated collaboration entity");
            let authoring = plan.object_field("authoringState");
            let import = object_at(authoring, "importMutation");
            let derive_fields = plan.opt_str("fields") == Some("schema");
            (derive_fields || import.is_some()).then_some((
                name,
                plan,
                authoring,
                derive_fields,
                import,
            ))
        })
        .collect();
    let mut imports = Vec::new();
    if shorthand.is_empty() {
        return Ok(imports);
    }

    let mut plans = collaboration.clone();
    let source_defs = document.object_field("$defs");
    let mut defs = source_defs.clone();
    let mut mutations = document.object_field("mutations").clone();
    if shorthand
        .iter()
        .any(|(_, _, _, _, import)| import.is_some())
    {
        if defs.contains_key("CollaborationImportFence") {
            return refuse("Generated imports declare $defs.CollaborationImportFence; the name is already in use.");
        }
        defs.insert(
            "CollaborationImportFence",
            Json::parse(IMPORT_FENCE).expect("generator schema is JSON"),
        );
    }
    for (name, plan, authoring, derive_fields, import) in shorthand {
        let entity = object_at(document.object_field("entities"), name)
            .ok_or_else(|| Error::Definition(format!("Unknown collaboration entity {name}.")))?;
        let output = plans
            .get_mut(name)
            .and_then(Json::as_object_mut)
            .expect("existing plan");
        if derive_fields {
            let schema_name = local_reference_name(entity.object_field("schema").get("$ref"))
                .ok_or_else(|| {
                    Error::Definition(format!(
                        "entities.{name}.schema must name a local definition."
                    ))
                })?;
            // Read annotations from the source, including when multiple plans use the same schema.
            let schema = object_at(source_defs, schema_name).ok_or_else(|| {
                Error::Definition(format!(
                    "entities.{name}.schema references unknown definition {schema_name}."
                ))
            })?;
            let fields = derive(
                schema,
                schema_name,
                entity.str_field("id"),
                plan.str_field("rootContainer"),
                source_defs,
            )?;
            let properties = defs
                .get_mut(schema_name)
                .and_then(Json::as_object_mut)
                .and_then(|schema| schema.get_mut("properties"))
                .and_then(Json::as_object_mut)
                .expect("derived object properties");
            for field in fields.keys() {
                properties
                    .get_mut(field)
                    .and_then(Json::as_object_mut)
                    .expect("derived property")
                    .remove(ANNOTATION);
            }
            output.insert("fields", fields.into());
        }
        if let Some(import) = import {
            imports.push(declare_import(
                name,
                entity.str_field("id"),
                authoring,
                import,
                &mut mutations,
                &mut defs,
            )?);
            output
                .get_mut("authoringState")
                .and_then(Json::as_object_mut)
                .expect("validated authoring state")
                .insert("importMutation", import.str_field("name").into());
        }
    }
    document.insert("$defs", defs.into());
    document.insert("mutations", mutations.into());
    document
        .get_mut("collaboration")
        .and_then(Json::as_object_mut)
        .expect("validated collaboration")
        .insert("entities", plans.into());
    // The expanded field policies and operation declarations obey the same schema as explicit ones.
    check_meta_schema(&Json::Object(document.clone()))?;
    Ok(imports)
}

fn derive(
    schema: &Object,
    schema_name: &str,
    id: &str,
    root: &str,
    defs: &Object,
) -> Result<Object> {
    let context = format!("$defs.{schema_name}");
    let properties = object_at(schema, "properties").ok_or_else(|| {
        Error::Definition(format!(
            "{context} needs object properties to derive collaboration fields."
        ))
    })?;
    let required = read_string_array(schema.get("required"), &format!("{context}.required"))?;
    let mut fields = Object::new();
    for (name, property) in properties.iter() {
        let context = format!("{context}.properties.{name}");
        let property = property
            .as_object()
            .ok_or_else(|| Error::Definition(format!("{context} must be a schema object.")))?;
        let annotation = object_at(property, ANNOTATION);
        let mut value = property;
        let mut visited = BTreeSet::new();
        while let Some(reference) = value.get("$ref") {
            let target = local_reference_name(Some(reference))
                .filter(|t| visited.insert(*t))
                .and_then(|t| object_at(defs, t))
                .ok_or_else(|| {
                    Error::Definition(format!(
                        "{context} has an invalid or cyclic schema reference."
                    ))
                })?;
            value = target;
        }
        let scalar = match value.opt_str("type") {
            Some(kind @ ("string" | "integer" | "number" | "boolean" | "blobRef")) => kind,
            _ => {
                return refuse(format!(
                    "{context} needs an explicit collaboration field table for this schema type."
                ))
            }
        };
        let default_storage = if name == id {
            "derivedIdentity"
        } else {
            "scalar"
        };
        let kind = annotation
            .and_then(|a| a.opt_str("storage"))
            .unwrap_or(default_storage);
        let mut storage = Object::new();
        storage.insert("kind", kind.into());
        let (codec, policy) = match kind {
            "scalar" => {
                storage.insert("container", root.into());
                storage.insert("key", name.into());
                (scalar, "lastWriterWins")
            }
            "text" if scalar == "string" => {
                storage.insert("container", name.into());
                ("string", "merge")
            }
            "derivedIdentity" if scalar == "string" => ("identity", "immutable"),
            "derivedRevision" if scalar == "string" => ("string", "immutable"),
            _ => {
                return refuse(format!(
                    "{context}.{ANNOTATION}.storage cannot derive {kind} for {scalar}."
                ))
            }
        };
        let mut field = Object::new();
        field.insert("storage", storage.into());
        field.insert("value", Object::from_iter([("codec", codec.into())]).into());
        field.insert("required", required.contains(&name).into());
        field.insert(
            "conflict",
            annotation
                .and_then(|a| a.get("conflict"))
                .cloned()
                .unwrap_or_else(|| policy.into()),
        );
        field.insert_some(
            "writers",
            annotation.and_then(|a| a.get("writers")).cloned(),
        );
        fields.insert(name, field.into());
    }
    Ok(fields)
}

const IMPORT_FENCE: &str = r#"{
  "type":"object","discriminator":"kind",
  "description":"What an import is judged against when it commits.",
  "oneOf":{
    "frontier":{"type":"object","additionalProperties":false,"properties":{},
                "description":"Operations after the base frontier merge under each field's conflict policy."},
    "etag":{"type":"object","additionalProperties":false,"required":["expected_etag"],
            "description":"The accepted document must still be the one read at the expected etag.",
            "properties":{"expected_etag":{"type":"string","minLength":1,
                                           "description":"The etag the writer read the document at."}}}
  }
}"#;

const IMPORT_PARAMS: &str = r##"{
  "type":"object","additionalProperties":false,
  "description":"An import of the operations a replica wrote.",
  "required":["operation_id","collaboration_schema_version","exchange_mode","fence","update_base64","peer_nonces"],
  "properties":{
    "operation_id":{"type":"string","minLength":1,"description":"The id the writer gives the import."},
    "collaboration_schema_version":{"type":"integer","minimum":1,"maximum":4294967295,
                                    "description":"The layout version the update's operations are written in."},
    "fence":{"$ref":"#/$defs/CollaborationImportFence","description":"What the import is judged against when it commits."},
    "exchange_mode":{"$ref":"#/$defs/CollaborationExchangeMode","description":"Whether the import creates the document or edits it."},
    "base_frontier_base64":{"type":"string","description":"The frontier the update's operations follow. Required for incremental imports under either fence."},
    "update_base64":{"type":"string","minLength":1,"description":"The operations to import."},
    "peer_nonces":{"type":"array","description":"The nonce of every peer block the update's operations are written under.","items":{"type":"string"}},
    "intent":{"type":"string","description":"Why the writer made the change."}
  }
}"##;
const IMPORT_RESULT: &str = r##"{
  "type":"object","additionalProperties":false,
  "description":"What an import left accepted.",
  "required":["operation_id","duplicate","collaboration_schema_version","etag","accepted_frontier_base64","missing_update_base64"],
  "properties":{
    "operation_id":{"type":"string","minLength":1,"description":"The id of the import."},
    "duplicate":{"type":"boolean","description":"Whether the store had already accepted the import."},
    "collaboration_schema_version":{"type":"integer","minimum":1,"maximum":4294967295,
                                    "description":"The layout version the accepted document's operations are written in."},
    "etag":{"type":"string","description":"The accepted state's etag."},
    "accepted_frontier_base64":{"type":"string","description":"The frontier of the accepted state."},
    "missing_update_base64":{"type":"string","description":"The accepted operations the writer lacks: those beyond its base frontier and the update it sent."},
    "change":{"$ref":"#/$defs/ChangeCursor","description":"The change the store journalled for the import. Absent when the import changed nothing, and when the store no longer retains the operation of a duplicate."}
  }
}"##;

/// `template` with the parameters that address an `entity` document, whose
/// id is `id`, declared and required before its own.
fn addressed_schema(
    template: &str,
    entity: &str,
    id: &str,
    address: &[&str],
    context: &str,
) -> Result<Json> {
    let Json::Object(mut schema) = Json::parse(template).expect("generator schema is JSON") else {
        unreachable!()
    };
    let protocol = schema.object_field("properties");
    let mut properties = Object::new();
    for key in address {
        if protocol.contains_key(key) || properties.contains_key(key) {
            return refuse(format!("{context} repeats the parameter {key}."));
        }
        properties.insert(
            *key,
            crate::expand::address_parameter(entity, id, key).into(),
        );
    }
    properties.spread(protocol);
    let mut required = address.to_vec();
    required.extend(schema.strs_field("required"));
    schema.insert("required", required.into());
    schema.insert("properties", properties.into());
    Ok(schema.into())
}

fn declare_import(
    entity: &str,
    id: &str,
    authoring: &Object,
    import: &Object,
    mutations: &mut Object,
    defs: &mut Object,
) -> Result<GeneratedImport> {
    let name = import.str_field("name");
    let context = format!("collaboration.entities.{entity}.authoringState.importMutation");
    if mutations.contains_key(name) {
        return refuse(format!(
            "{context} cannot generate the already declared mutation {name}."
        ));
    }
    let mut address = authoring.opt_strs_field("storeParams").unwrap_or_default();
    if authoring.opt_str("document").is_none() {
        address.insert(0, id);
    }
    let mut mutation = Object::new();
    let description = import
        .opt_str("description")
        .map(str::to_owned)
        .unwrap_or_else(|| format!("Imports replica operations for {entity}."));
    mutation.insert("description", description.into());
    let stem = pascal_identifier(entity);
    let mut types = Vec::new();
    for (role, type_key, default, template, keys) in [
        (
            "params",
            "paramsType",
            format!("{stem}ImportParams"),
            IMPORT_PARAMS,
            address.as_slice(),
        ),
        (
            "result",
            "resultType",
            format!("{stem}ImportResult"),
            IMPORT_RESULT,
            std::slice::from_ref(&id),
        ),
    ] {
        let type_name = import.opt_str(type_key).unwrap_or(&default);
        if defs.contains_key(type_name) {
            return refuse(format!(
                "{context} cannot generate the already declared $defs.{type_name}."
            ));
        }
        defs.insert(
            type_name,
            addressed_schema(template, entity, id, keys, &context)?,
        );
        mutation.insert(
            role,
            Object::from_iter([("$ref", format!("#/$defs/{type_name}").into())]).into(),
        );
        types.push(type_name.to_owned());
    }
    mutation.insert("touches", vec![entity].into());
    mutations.insert(name, mutation.into());
    let [params, result] = types.try_into().expect("parameters and a result");
    Ok(GeneratedImport {
        entity: entity.to_owned(),
        id: id.to_owned(),
        params,
        result,
    })
}
