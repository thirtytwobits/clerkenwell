//! One operation per projection, mutation and command of an application's
//! definition, run by its server.

use std::sync::Arc;

use clerkenwell_axum::ProjectionServer;
use clerkenwell_schema::GeneratedTransportValue;
use clerkenwell_session::AuthoringStates;
use futures_util::future::{select, Either};
use serde_json::{json, Map, Value};

use crate::catalogue::Entry;
use crate::host::GeneratedHost;
use crate::operation::{Call, Effect, Kind, Operation, Refusal};
use crate::refusals::{self, host_refusals, CALLER_REFUSALS};
use crate::CatalogueError;

/// What a generated operation runs.
#[derive(Clone, Copy)]
enum Run {
    Projection,
    Mutation,
    Command,
}

/// One operation per projection, mutation and command of `server`'s
/// registry, under its namespace. A collaborative entity's authoring state
/// and import mutation carry encoded replica updates, so neither is an
/// operation.
pub(crate) fn entries<A: GeneratedHost>(
    server: &Arc<ProjectionServer<A>>,
) -> Result<Vec<Entry>, CatalogueError> {
    let application = server.application();
    let registry = application.registry();
    let namespace = registry.namespace();
    let authoring = application.authoring_states();
    let replicated =
        |projection: &str| authoring.is_some_and(|states| states.plan(projection).is_some());
    let imports = |mutation: &str, touches: &[&str]| {
        touches.iter().any(|entity| {
            authoring
                .and_then(|states: &AuthoringStates| states.entity(entity))
                .is_some_and(|plan| plan.import_mutation == mutation)
        })
    };
    let mut entries = Vec::new();
    for spec in registry
        .projections()
        .iter()
        .filter(|spec| !replicated(spec.name))
    {
        let operation = described(
            namespace,
            spec.name,
            spec.description,
            Effect::Query,
            spec.params_schema,
            "snapshot",
            spec.snapshot_schema,
        )?;
        entries.push(entry(operation, Run::Projection, spec.name, server)?);
    }
    for spec in registry
        .mutations()
        .iter()
        .filter(|spec| !imports(spec.name, spec.touches))
    {
        let operation = described(
            namespace,
            spec.name,
            spec.description,
            Effect::Mutation,
            spec.params_schema,
            "result",
            spec.result_schema,
        )?;
        entries.push(entry(operation, Run::Mutation, spec.name, server)?);
    }
    for spec in registry.commands() {
        let effect = if spec.changes_state {
            Effect::Mutation
        } else {
            Effect::Query
        };
        let operation = described(
            namespace,
            spec.name,
            spec.description,
            effect,
            spec.params_schema,
            "result",
            spec.result_schema,
        )?;
        entries.push(entry(operation, Run::Command, spec.name, server)?);
    }
    Ok(entries)
}

/// The description of the entry `name`, whose input is its parameter schema
/// and whose output holds the number of the modification it reads or saved
/// and, under `field`, a value of `schema`.
fn described(
    namespace: &str,
    name: &str,
    description: &str,
    effect: Effect,
    params_schema: &str,
    field: &str,
    schema: &str,
) -> Result<Operation, CatalogueError> {
    let complete = format!("{namespace}.{name}");
    let invalid = |reason: String| CatalogueError {
        operation: complete.clone(),
        reason,
    };
    let input: Map<String, Value> = serde_json::from_str(params_schema)
        .map_err(|error| invalid(format!("its parameter schema is not an object: {error}")))?;
    let mut value: Map<String, Value> = serde_json::from_str(schema)
        .map_err(|error| invalid(format!("its {field} schema is not an object: {error}")))?;
    // References resolve against the output's root, which holds the value's
    // definitions.
    let definitions = value.remove("$defs");
    let mut output = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["modification", field],
        "properties": {
            "modification": {
                "description": "The number of the last modification it reads or saved; null when it names none.",
                "type": ["integer", "null"],
                "minimum": 0,
            },
            field: value,
        },
    });
    if let Some(definitions) = definitions {
        output["$defs"] = definitions;
    }
    let Value::Object(output) = output else {
        unreachable!("the output schema is built as an object")
    };
    let scope = match effect {
        Effect::Query => format!("{namespace}:read"),
        _ => format!("{namespace}:write"),
    };
    Ok(Operation {
        name: complete,
        description: description.to_owned(),
        kind: Kind::Generated,
        effect,
        scope,
        input,
        output,
        refusals: host_refusals()
            .chain(CALLER_REFUSALS.iter().copied())
            .map(|(code, category)| (code.to_owned(), category))
            .collect(),
        idempotent: matches!(effect, Effect::Query),
        streams: false,
        preview: false,
        positional: Vec::new(),
    })
}

/// The entry of one generated operation, which `server` runs.
fn entry<A: GeneratedHost>(
    operation: Operation,
    run: Run,
    name: &'static str,
    server: &Arc<ProjectionServer<A>>,
) -> Result<Entry, CatalogueError> {
    let server = Arc::clone(server);
    Entry::new(
        operation,
        |_| Ok(Vec::new()),
        move |call, input| {
            let server = Arc::clone(&server);
            Box::pin(async move { ran(run, name, &server, call, input).await })
        },
    )
}

async fn ran<A: GeneratedHost>(
    run: Run,
    name: &'static str,
    server: &Arc<ProjectionServer<A>>,
    call: Call,
    input: Value,
) -> Result<Value, Refusal> {
    let caller = call.caller()?.clone();
    let cancelled = call.cancelled;
    let (field, modification, value) = match run {
        Run::Projection => {
            let numbered = server
                .application()
                .snapshot(&caller, name, &input, None)
                .await
                .map_err(refusals::host)?;
            let value = numbered
                .snapshot
                .value()
                .map_err(|error| refusals::unencodable(name, error))?;
            ("snapshot", Some(numbered.through), value)
        }
        Run::Mutation => {
            let made = server
                .mutate(&caller, name, input, |result| result.value())
                .await
                .map_err(refusals::host)?;
            ("result", made.modification, made.result)
        }
        Run::Command => {
            let running = server.command(&caller, name, input, |result| result.value());
            futures_util::pin_mut!(running);
            match select(running, cancelled).await {
                Either::Left((ran, _)) => {
                    let ran = ran.map_err(refusals::host)?;
                    ("result", ran.modification, ran.result)
                }
                Either::Right(((), _)) => return Err(refusals::cancelled_while_running(name)),
            }
        }
    };
    let mut result = json!({ "modification": modification });
    result[field] = value;
    Ok(result)
}
