//! Operations that take and give JSON.

use std::sync::Arc;

use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;

use crate::operation::{Call, CallFuture, Operation, Refusal, TypedOperation, Visit};
use crate::refusals;
use crate::scope::DocumentScope;

type Reached = dyn Fn(&Value) -> Result<Vec<DocumentScope>, Refusal> + Send + Sync;
type Run = dyn Fn(Call, Value) -> CallFuture<Value> + Send + Sync;

/// One operation that takes its input and gives its result as JSON.
#[derive(Clone)]
pub struct Entry {
    operation: Operation,
    documents: Arc<Reached>,
    run: Arc<Run>,
}

impl Entry {
    pub(crate) fn new(
        operation: Operation,
        documents: impl Fn(&Value) -> Result<Vec<DocumentScope>, Refusal> + Send + Sync + 'static,
        run: impl Fn(Call, Value) -> CallFuture<Value> + Send + Sync + 'static,
    ) -> Self {
        Self {
            operation,
            documents: Arc::new(documents),
            run: Arc::new(run),
        }
    }

    pub fn operation(&self) -> &Operation {
        &self.operation
    }

    /// The documents a call with `input` reaches, for the application to
    /// grant or refuse the caller before the call: none for an operation
    /// that is not of [`Kind::Document`](crate::Kind::Document). Input the
    /// operation does not take is refused as `invalid_params`.
    pub fn documents(&self, input: &Value) -> Result<Vec<DocumentScope>, Refusal> {
        (self.documents)(input)
    }

    /// Runs the operation for `call`'s caller. Input the operation does not
    /// take is refused as `invalid_params`, before the operation runs.
    pub fn call(&self, call: Call, input: Value) -> CallFuture<Value> {
        (self.run)(call, input)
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

    pub(crate) fn extend(&mut self, entries: impl IntoIterator<Item = Entry>) {
        self.entries.extend(entries);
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
        self.entries.push(Entry::new(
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
        ));
    }
}
