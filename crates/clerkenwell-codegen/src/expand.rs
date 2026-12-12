//! The declarations a definition's collaboration section implies.
//!
//! Every collaborative entity has an authoring state: the projection a client
//! keeps a replica of the entity's document in step with. Its parameters name
//! the document, and its snapshot and patch are the same for every entity. The
//! generator writes them into the definition before checking it, so the
//! definition declares none of them.
//!
//! The snapshot, the patch and the types they hold are `SHARED`: Clerkenwell
//! owns their types, `clerkenwell_schema`'s in Rust and `@clerkenwell/client`'s
//! in TypeScript, and generated bindings name those rather than declaring
//! their own.

use crate::definition::Fields;
use crate::error::{refuse, Result};
use crate::json::{Json, Object};
use crate::shorthand::GeneratedImport;

/// The snapshot every authoring-state projection delivers.
pub const AUTHORING_STATE: &str = "AuthoringState";
/// The patch every authoring-state projection delivers.
pub const AUTHORING_STATE_PATCH: &str = "AuthoringStatePatch";
/// The block of peers every authoring state allocates its subscriber.
pub const AUTHORING_PEER_BLOCK: &str = "AuthoringPeerBlock";
/// How the store accepts an import of a document.
pub const COLLABORATION_EXCHANGE_MODE: &str = "CollaborationExchangeMode";

/// A change a store journalled, as an import's result and a reversal name it.
pub const CHANGE_CURSOR: &str = "ChangeCursor";

/// The declarations whose types Clerkenwell owns.
pub(crate) const SHARED: [&str; 5] = [
    AUTHORING_STATE,
    AUTHORING_STATE_PATCH,
    AUTHORING_PEER_BLOCK,
    COLLABORATION_EXCHANGE_MODE,
    CHANGE_CURSOR,
];

const CHANGE_CURSOR_SCHEMA: &str = r##"{
  "type": "object",
  "additionalProperties": false,
  "required": ["store", "entity", "resource_id", "incarnation", "generation"],
  "description": "A change a store journalled: a position in one incarnation of a document.",
  "properties": {
    "store": { "type": "string" },
    "entity": { "type": "string" },
    "resource_id": { "type": "string" },
    "incarnation": { "type": "string" },
    "generation": { "type": "integer", "minimum": 0 }
  }
}"##;

const AUTHORING_STATE_SCHEMA: &str = r##"{
  "type": "object",
  "additionalProperties": false,
  "required": ["schema_version", "accepted_frontier_base64", "update_base64", "etag", "exchange_modes", "peer_block", "replaces_held"],
  "properties": {
    "schema_version": {
      "type": "integer",
      "minimum": 0,
      "maximum": 4294967295,
      "description": "The layout version the document's operations are written in."
    },
    "accepted_frontier_base64": {
      "type": "string",
      "description": "The frontier of the accepted state this delivery leaves its client holding."
    },
    "update_base64": {
      "type": "string",
      "description": "A shallow snapshot for bootstrap or resync, or the operations after a known frontier."
    },
    "etag": {
      "type": "string",
      "description": "The accepted state's etag."
    },
    "exchange_modes": {
      "type": "array",
      "items": { "$ref": "#/$defs/CollaborationExchangeMode" },
      "description": "How the store accepts an import of this document."
    },
    "peer_block": { "$ref": "#/$defs/AuthoringPeerBlock" },
    "replaces_held": {
      "type": "boolean",
      "description": "Whether the client replaces what it holds with this delivery, because what it named holding is not of this document's history."
    }
  }
}"##;

const AUTHORING_PEER_BLOCK_SCHEMA: &str = r##"{
  "type": "object",
  "additionalProperties": false,
  "required": ["nonce", "base", "index_bits"],
  "description": "A block of peers allocated to the subscriber: every peer whose bits above the low index_bits are base's. An import names the block by its nonce.",
  "properties": {
    "nonce": { "type": "string" },
    "base": {
      "type": "string",
      "description": "The block's first peer, in decimal."
    },
    "index_bits": { "type": "integer", "minimum": 0, "maximum": 4294967295 }
  }
}"##;

const COLLABORATION_EXCHANGE_MODE_SCHEMA: &str = r##"{
  "type": "string",
  "enum": ["incremental", "bootstrap"],
  "description": "Whether an import creates a document (bootstrap) or edits one (incremental)."
}"##;

const AUTHORING_STATE_PATCH_SCHEMA: &str = r##"{
  "type": "object",
  "additionalProperties": false,
  "required": ["kind"],
  "properties": {
    "kind": { "type": "string", "enum": ["replace", "remove"] },
    "state": { "$ref": "#/$defs/AuthoringState" }
  }
}"##;

/// `document` with every collaborative entity's authoring-state projection
/// and parameters, and the snapshot and patch they share, declared, and the
/// import mutations the generator declares in it.
pub(crate) fn expand(mut document: Object) -> Result<(Object, Vec<GeneratedImport>)> {
    let imports = crate::shorthand::expand(&mut document)?;
    let collaborative: Vec<(String, Object)> = document
        .get("collaboration")
        .and_then(|collaboration| collaboration.get("entities"))
        .and_then(Json::as_object)
        .map(|entities| {
            entities
                .iter()
                .filter_map(|(name, entity)| {
                    let authoring = entity.get("authoringState")?.as_object()?.clone();
                    Some((name.to_owned(), authoring))
                })
                .collect()
        })
        .unwrap_or_default();

    let mut defs = section(&document, "$defs");
    for reserved in SHARED {
        if defs.contains_key(reserved) {
            return refuse(format!(
                "$defs.{reserved} is the authoring state every collaborative entity shares; the generator declares it."
            ));
        }
    }
    defs.insert(AUTHORING_STATE, parse(AUTHORING_STATE_SCHEMA));
    defs.insert(AUTHORING_STATE_PATCH, parse(AUTHORING_STATE_PATCH_SCHEMA));
    defs.insert(AUTHORING_PEER_BLOCK, parse(AUTHORING_PEER_BLOCK_SCHEMA));
    defs.insert(
        COLLABORATION_EXCHANGE_MODE,
        parse(COLLABORATION_EXCHANGE_MODE_SCHEMA),
    );
    defs.insert(CHANGE_CURSOR, parse(CHANGE_CURSOR_SCHEMA));
    rich_text_types(&document, &mut defs)?;

    let entities = section(&document, "entities");
    let mut projections = section(&document, "projections");
    let mut expanded: Vec<(&str, String)> = Vec::new();
    for (name, authoring) in &collaborative {
        // The semantic checks refuse a collaboration entry for an unknown entity.
        let Some(entity) = entities.get(name).and_then(Json::as_object) else {
            continue;
        };
        let context = format!("collaboration.entities.{name}.authoringState");
        let projection = authoring.str_field("projection");
        if let Some((_, other)) = expanded
            .iter()
            .find(|(declared, _)| *declared == projection)
        {
            return refuse(format!(
                "{context}.projection names {projection}, which is {other}'s authoring state."
            ));
        }
        if projections.contains_key(projection) {
            return refuse(format!(
                "{context}.projection names {projection}, which projections declares; the generator declares every authoring state."
            ));
        }
        expanded.push((projection, name.clone()));
        let params_name = format!("{name}AuthoringParams");
        if defs.contains_key(&params_name) {
            return refuse(format!(
                "$defs.{params_name} holds {name}'s authoring-state parameters; the generator declares it."
            ));
        }
        let mut params: Vec<&str> = authoring.opt_strs_field("storeParams").unwrap_or_default();
        if authoring.opt_str("document").is_none() {
            let id = entity.str_field("id");
            if params.contains(&id) {
                return refuse(format!(
                    "{context}.storeParams names {id}, the parameter that names {name}'s document."
                ));
            }
            params.insert(0, id);
        }
        defs.insert(
            params_name.as_str(),
            parameters(name, entity.str_field("id"), &params),
        );
        projections.insert(
            projection,
            parse(&format!(
                r##"{{
                  "description": {description},
                  "params": {{ "$ref": {params} }},
                  "snapshot": {{ "$ref": "#/$defs/{AUTHORING_STATE}" }},
                  "patch": {{ "$ref": "#/$defs/{AUTHORING_STATE_PATCH}" }},
                  "dependsOn": [{entity}],
                  "materialization": {{
                    "strategy": "replaceOrRemove",
                    "snapshotMode": "field",
                    "snapshotField": "state",
                    "removeMode": "nullSnapshot"
                  }}
                }}"##,
                description = quote(&format!(
                    "The accepted state of one {name} document, for keeping a replica of it."
                )),
                params = quote(&format!("#/$defs/{params_name}")),
                entity = quote(name),
            )),
        );
    }
    document.insert("$defs", defs.into());
    document.insert("projections", projections.into());
    Ok((document, imports))
}

/// Declares in `defs` the value of each rich text field of `document`'s
/// collaborative entities: the type its `value.schema` names, and a union of
/// the ranges, of the line values and of the embedded values it declares,
/// named after that type.
fn rich_text_types(document: &Object, defs: &mut Object) -> Result<()> {
    let Some(entities) = document
        .get("collaboration")
        .and_then(|collaboration| collaboration.get("entities"))
        .and_then(Json::as_object)
    else {
        return Ok(());
    };
    let declared = section(document, "entities");
    let mut declarers: Vec<(String, String)> = Vec::new();
    for (entity, collaboration) in entities.iter() {
        // The semantic checks refuse a collaboration entry for an unknown entity.
        if !declared.contains_key(entity) {
            continue;
        }
        let Some(fields) = collaboration.get("fields").and_then(Json::as_object) else {
            continue;
        };
        for (path, field) in fields.iter() {
            let Some(value) = field.get("value").and_then(Json::as_object) else {
                continue;
            };
            if value.get("codec").and_then(Json::as_str) != Some("richText") {
                continue;
            }
            let context = format!("collaboration.entities.{entity}.fields.{path}.value");
            let Some(name) = value
                .get("schema")
                .and_then(|schema| schema.get("$ref"))
                .and_then(Json::as_str)
                .and_then(|reference| reference.strip_prefix("#/$defs/"))
            else {
                return refuse(format!(
                    "{context}.schema names the type the generator declares for the field's value."
                ));
            };
            if let Some((_, other)) = declarers.iter().find(|(type_name, _)| type_name == name) {
                return refuse(format!(
                    "{context}.schema names {name}, which is the value of the rich text field at {other}."
                ));
            }
            declarers.push((name.to_owned(), context.clone()));
            let mut properties = Object::from_iter([(
                "text",
                schema(
                    "The characters. U+FFFC stands at the place of each embedded value.",
                    [("type", "string".into())],
                ),
            )]);
            let marks = [
                (
                    "ranges",
                    "Range",
                    "The ranges over the text.",
                    "A range over the text: a run of its characters that carries a value.",
                ),
                (
                    "lines",
                    "Line",
                    "The values of the text's lines.",
                    "A value of one line of the text.",
                ),
                (
                    "embeds",
                    "Embed",
                    "The values embedded in the text.",
                    "A value embedded in the text, at the place of a U+FFFC.",
                ),
            ];
            for (member, suffix, held, description) in marks {
                let Some(declarations) = value.get(member).and_then(Json::as_object) else {
                    continue;
                };
                let union = format!("{name}{suffix}");
                properties.insert(
                    member,
                    schema(
                        held,
                        [
                            ("type", "array".into()),
                            (
                                "items",
                                Object::from_iter([("$ref", format!("#/$defs/{union}").into())])
                                    .into(),
                            ),
                        ],
                    ),
                );
                let variants: Object = declarations
                    .iter()
                    .map(|(tag, declaration)| (tag, mark_variant(member, tag, declaration)))
                    .collect();
                declare(
                    defs,
                    &context,
                    &union,
                    schema(
                        description,
                        [
                            ("type", "object".into()),
                            ("discriminator", "name".into()),
                            ("oneOf", variants.into()),
                        ],
                    ),
                )?;
            }
            let text = schema(
                &format!(
                    "The text of {entity}'s `{path}`, with what it holds beside its characters."
                ),
                [
                    ("type", "object".into()),
                    ("additionalProperties", false.into()),
                    ("required", vec!["text"].into()),
                    ("properties", properties.into()),
                ],
            );
            declare(defs, &context, name, text)?;
        }
    }
    Ok(())
}

/// The variant of a rich text field's `member` union for the name `tag`,
/// whose `declaration` gives its value's schema.
fn mark_variant(member: &str, tag: &str, declaration: &Json) -> Json {
    let offset = |description: &str| {
        schema(
            description,
            [("type", "integer".into()), ("minimum", 0.0.into())],
        )
    };
    let mut properties = Object::new();
    let mut required = vec!["value"];
    let value_description = match member {
        "ranges" => "The range's value.",
        "lines" => "The line's value.",
        _ => "The embedded value.",
    };
    match member {
        "ranges" => {
            properties.insert(
                "from",
                offset("The UTF-16 offset of the range's first character."),
            );
            properties.insert(
                "to",
                offset("The UTF-16 offset after the range's last character."),
            );
            required.extend(["from", "to"]);
        }
        "lines" => {
            properties.insert("line", offset("The index of the line, the first line's 0."));
            required.push("line");
        }
        _ => {
            properties.insert("at", offset("The UTF-16 offset of the value's U+FFFC."));
            required.push("at");
        }
    }
    let mut value = declaration
        .get("value")
        .and_then(Json::as_object)
        .cloned()
        .unwrap_or_default();
    value.insert("description", value_description.into());
    properties.insert("value", value.into());
    let description = declaration
        .get("description")
        .and_then(Json::as_str)
        .map_or_else(|| format!("Named `{tag}`."), str::to_owned);
    schema(
        &description,
        [
            ("type", "object".into()),
            ("additionalProperties", false.into()),
            ("required", required.into()),
            ("properties", properties.into()),
        ],
    )
}

/// A schema of `members` and `description`.
fn schema<const N: usize>(description: &str, members: [(&str, Json); N]) -> Json {
    let mut schema = Object::from_iter(members);
    schema.insert("description", description.into());
    schema.into()
}

/// Declares `schema` as `defs`' entry `name`, which the definition must not
/// declare itself.
fn declare(defs: &mut Object, context: &str, name: &str, schema: Json) -> Result<()> {
    if defs.contains_key(name) {
        return refuse(format!(
            "$defs.{name} is the value of the rich text field at {context}; the generator declares it."
        ));
    }
    defs.insert(name, schema);
    Ok(())
}

/// An object schema requiring every one of `names` as a string: the
/// parameters that name one `entity` document, whose id is `id`.
fn parameters(entity: &str, id: &str, names: &[&str]) -> Json {
    let properties: Vec<String> = names
        .iter()
        .map(|name| {
            format!(
                "{}: {}",
                quote(name),
                Json::from(address_parameter(entity, id, name)).stringify()
            )
        })
        .collect();
    let required: Vec<String> = names.iter().map(|name| quote(name)).collect();
    parse(&format!(
        r#"{{ "type": "object", "additionalProperties": false, "description": {}, "required": [{}], "properties": {{ {} }} }}"#,
        quote(&format!(
            "Names the {entity} document an authoring state follows."
        )),
        required.join(", "),
        properties.join(", "),
    ))
}

/// The schema of `name`, a parameter that addresses an `entity` document: the
/// document's `id`, or a parameter that chooses its store.
pub(crate) fn address_parameter(entity: &str, id: &str, name: &str) -> Object {
    let description = if name == id {
        format!("The id of the {entity}.")
    } else {
        format!("Chooses the store the {entity} lives in.")
    };
    Object::from_iter([
        ("type", "string".into()),
        ("description", description.into()),
    ])
}

fn section(document: &Object, key: &str) -> Object {
    document
        .get(key)
        .and_then(Json::as_object)
        .cloned()
        .unwrap_or_default()
}

fn parse(text: &str) -> Json {
    Json::parse(text).expect("the generator's own declarations are JSON")
}

fn quote(text: &str) -> String {
    serde_json::to_string(text).expect("a string serialises")
}
