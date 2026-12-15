//! Operations that take and give JSON.

use std::sync::Arc;

use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;

use crate::operation::{Call, CallFuture, Operation, Refusal, TypedOperation, Visit};
use crate::refusals;
use crate::scope::DocumentScope;
use crate::CatalogueError;

type Reached = dyn Fn(&Value) -> Result<Vec<DocumentScope>, Refusal> + Send + Sync;
type Run = dyn Fn(Call, Value) -> CallFuture<Value> + Send + Sync;

/// One operation that takes its input and gives its result as JSON.
#[derive(Clone)]
pub struct Entry {
    operation: Operation,
    input: Arc<jsonschema::Validator>,
    documents: Arc<Reached>,
    run: Arc<Run>,
}

impl Entry {
    /// The entry of `operation`, whose input schema judges every input
    /// before `documents` or `run` takes it.
    pub(crate) fn new(
        operation: Operation,
        documents: impl Fn(&Value) -> Result<Vec<DocumentScope>, Refusal> + Send + Sync + 'static,
        run: impl Fn(Call, Value) -> CallFuture<Value> + Send + Sync + 'static,
    ) -> Result<Self, CatalogueError> {
        let input = jsonschema::validator_for(&Value::Object(operation.input.clone())).map_err(
            |error| CatalogueError {
                operation: operation.name.clone(),
                reason: format!("its input schema is invalid: {error}"),
            },
        )?;
        Ok(Self {
            operation,
            input: Arc::new(input),
            documents: Arc::new(documents),
            run: Arc::new(run),
        })
    }

    pub fn operation(&self) -> &Operation {
        &self.operation
    }

    /// The documents a call with `input` reaches, for the application to
    /// grant or refuse the caller before the call: none for an operation
    /// that is not of [`Kind::Document`](crate::Kind::Document). Input that
    /// fails the operation's input schema is refused as `invalid_params`.
    pub fn documents(&self, input: &Value) -> Result<Vec<DocumentScope>, Refusal> {
        self.accepts(input)?;
        (self.documents)(input)
    }

    /// Runs the operation for `call`'s caller. Input that fails the
    /// operation's input schema is refused as `invalid_params`, before the
    /// operation runs.
    pub fn call(&self, call: Call, input: Value) -> CallFuture<Value> {
        if let Err(refusal) = self.accepts(&input) {
            return Box::pin(async move { Err(refusal) });
        }
        (self.run)(call, input)
    }

    /// Refuses `input` that fails the operation's input schema, naming each
    /// failure by its place in the input.
    fn accepts(&self, input: &Value) -> Result<(), Refusal> {
        let failures: Vec<Value> = self
            .input
            .iter_errors(input)
            .map(|error| {
                serde_json::json!({
                    "path": error.instance_path().as_str(),
                    "message": error.to_string(),
                })
            })
            .collect();
        match failures.first() {
            None => Ok(()),
            Some(first) => Err(refusals::invalid_params(
                format!(
                    "The input of \"{}\" fails its schema: {}",
                    self.operation.name, first["message"]
                ),
                serde_json::json!({ "failures": failures }),
            )),
        }
    }
}

impl std::fmt::Debug for Entry {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Entry")
            .field("operation", &self.operation)
            .finish_non_exhaustive()
    }
}

/// A set of operations that take and give JSON, in the order they were
/// given to it.
#[derive(Debug, Clone, Default)]
pub struct Catalogue {
    entries: Vec<Entry>,
}

impl Catalogue {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// The operation of the complete name `name`.
    pub fn entry(&self, name: &str) -> Option<&Entry> {
        self.entries
            .iter()
            .find(|entry| entry.operation.name == name)
    }

    /// Adds `entry`, refusing one whose complete name an entry of the
    /// catalogue has: [`Catalogue::entry`] would reach only the first.
    pub(crate) fn add(&mut self, entry: Entry) -> Result<(), CatalogueError> {
        if self.entry(&entry.operation.name).is_some() {
            return Err(CatalogueError {
                operation: entry.operation.name.clone(),
                reason: "another operation has its name".to_owned(),
            });
        }
        self.entries.push(entry);
        Ok(())
    }
}

impl Visit for Catalogue {
    fn operation<I, O>(&mut self, operation: TypedOperation<I, O>)
    where
        I: JsonSchema + DeserializeOwned + Send + 'static,
        O: JsonSchema + Serialize + Send + 'static,
    {
        let (reached, run) = (operation.clone(), operation.clone());
        let name = operation.operation().name.clone();
        let entry = Entry::new(
            operation.operation().clone(),
            move |input| {
                let input: I =
                    serde_json::from_value(input.clone()).map_err(refusals::invalid_input)?;
                Ok(reached.documents(&input))
            },
            move |call, input| {
                let input: I = match serde_json::from_value(input) {
                    Ok(input) => input,
                    Err(error) => {
                        let refusal = refusals::invalid_input(error);
                        return Box::pin(async move { Err(refusal) });
                    }
                };
                let (running, name) = (run.call(call, input), name.clone());
                Box::pin(async move {
                    let result = running.await?;
                    serde_json::to_value(result)
                        .map_err(|error| refusals::unencodable(&name, error))
                })
            },
        )
        .expect("a schema derived from a type is valid");
        self.add(entry)
            .expect("Clerkenwell's operation names differ");
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use serde_json::json;

    use super::*;
    use crate::operation::{Effect, Kind};

    /// An operation named `name` that takes `input` and gives its input
    /// back.
    fn echo(name: &str, input: Value) -> Result<Entry, CatalogueError> {
        let Value::Object(input) = input else {
            panic!("an input schema is an object");
        };
        Entry::new(
            Operation {
                name: name.to_owned(),
                description: "Gives its input back.".to_owned(),
                kind: Kind::Generated,
                effect: Effect::Query,
                scope: "notes:read".to_owned(),
                input,
                output: serde_json::Map::new(),
                refusals: BTreeMap::new(),
                idempotent: true,
                streams: false,
            },
            |_| Ok(Vec::new()),
            |_, input| Box::pin(async move { Ok(input) }),
        )
    }

    #[test]
    fn a_catalogue_refuses_a_second_operation_of_a_name_it_holds() {
        let mut catalogue = Catalogue::new();
        let object = json!({ "type": "object" });
        catalogue
            .add(echo("notes.note.get", object.clone()).expect("an entry"))
            .expect("the first of its name");
        catalogue
            .add(echo("notes.note.list", object.clone()).expect("an entry"))
            .expect("another name");

        let refused = catalogue
            .add(echo("notes.note.get", object).expect("an entry"))
            .expect_err("a name the catalogue holds");

        assert_eq!(refused.operation, "notes.note.get");
        assert_eq!(catalogue.entries().len(), 2);
    }

    #[test]
    fn an_operation_whose_input_schema_is_not_a_schema_is_not_an_entry() {
        let refused =
            echo("notes.note.get", json!({ "type": "nothing" })).expect_err("an invalid schema");

        assert_eq!(refused.operation, "notes.note.get");
    }
}
