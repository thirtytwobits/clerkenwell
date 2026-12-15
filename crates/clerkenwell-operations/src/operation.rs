//! What an operation is to the front end that offers it: its description, a
//! call of it, and the refusal of a call.

use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use clerkenwell_session::Caller;
use schemars::generate::SchemaSettings;
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::refusals::{CALLER_REFUSALS, STORE_REFUSALS};
use crate::scope::DocumentScope;
use crate::CatalogueError;

/// What running an operation does to the application's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Effect {
    /// Reads, and changes nothing.
    Query,
    /// Changes documents as a writer does.
    Mutation,
    /// Changes what an operator keeps: the audit, quarantine and evidence.
    Administrative,
    /// Removes stored data that no reversal restores.
    Destructive,
}

/// What a front end does about a refusal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    /// The input failed its schema or the operation's checks.
    InvalidInput,
    /// What the input names is absent.
    NotFound,
    /// A fence or the state of a document prevents the change.
    Conflict,
    /// The caller may not run the operation.
    Refused,
    /// A store or the server cannot take the call now.
    Unavailable,
    /// The call was cancelled or stopped.
    Interrupted,
    /// The application does not serve what the operation runs.
    Configuration,
    /// A fault.
    Internal,
}

/// What is known about whether a refused operation had its effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Dispatch {
    /// The operation did not run.
    NotDispatched,
    /// The operation ran to its end and refused.
    Completed,
    /// The operation may have had its effect.
    Uncertain,
}

/// Why an operation did not do what a call asked.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Refusal {
    /// The code the store, the server or the operation refused with.
    pub code: String,
    /// The category the operation declares for the code.
    pub category: Category,
    pub message: String,
    /// What a caller needs to act on the refusal: for a conflict, the
    /// accepted document and its etag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
    /// Whether the same call may succeed if made again.
    pub retryable: bool,
    pub dispatch: Dispatch,
}

impl Refusal {
    /// The refusal of an operation that ran to its end, which a retry would
    /// meet again.
    pub fn new(code: impl Into<String>, category: Category, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            category,
            message: message.into(),
            details: None,
            retryable: false,
            dispatch: Dispatch::Completed,
        }
    }

    /// The refusal of a call whose operation did not run.
    pub fn not_dispatched(
        code: impl Into<String>,
        category: Category,
        message: impl Into<String>,
    ) -> Self {
        Self::new(code, category, message).with_dispatch(Dispatch::NotDispatched)
    }

    pub fn with_dispatch(mut self, dispatch: Dispatch) -> Self {
        self.dispatch = dispatch;
        self
    }

    pub fn with_details(mut self, details: Option<Value>) -> Self {
        self.details = details;
        self
    }
}

impl fmt::Display for Refusal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for Refusal {}

/// What an operation runs against.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// The documents of a running server's stores. Its input names the
    /// documents the call reaches, for the application to grant or refuse.
    Document,
    /// A store as an operator recovers it, which needs no server.
    Recovery,
    /// A projection, mutation or command of the application's definition,
    /// run by its server.
    Generated,
    /// A workspace of files under its lease, which needs no server and
    /// judges no principal.
    Workspace,
}

/// An operation as a front end describes it to its callers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Operation {
    /// The operation's complete name: its namespace, then its name within
    /// the namespace, joined by `.`.
    pub name: String,
    pub description: String,
    pub kind: Kind,
    pub effect: Effect,
    /// The scope a caller's grant needs to run the operation.
    pub scope: String,
    /// The JSON Schema of the operation's input, an object.
    pub input: Map<String, Value>,
    /// The JSON Schema of the operation's result.
    pub output: Map<String, Value>,
    /// Each code the operation refuses with, and its category.
    pub refusals: BTreeMap<String, Category>,
    /// Whether a retry of a call leaves what the call left.
    pub idempotent: bool,
    /// Whether the operation sends records while it runs.
    pub streams: bool,
    /// Whether a call can ask what the operation would do, and have it do
    /// nothing.
    pub preview: bool,
    /// The input properties a command line takes by position, in order.
    pub positional: Vec<String>,
}

/// The future of a call.
pub type CallFuture<O> = Pin<Box<dyn Future<Output = Result<O, Refusal>> + Send>>;

type SendRecord = dyn Fn(Value) -> CallFuture<()> + Send + Sync;

/// Where a streaming operation sends its records, in order.
#[derive(Clone)]
pub struct Records(Arc<SendRecord>);

impl Records {
    /// Records given to `send`, each awaited before the next. A refusal from
    /// `send` ends the operation with that refusal.
    pub fn new<F, Fut>(send: F) -> Self
    where
        F: Fn(Value) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), Refusal>> + Send + 'static,
    {
        Self(Arc::new(move |record| Box::pin(send(record))))
    }

    /// Records nobody reads.
    pub fn discarded() -> Self {
        Self::new(|_| async { Ok(()) })
    }

    pub(crate) async fn send(&self, record: Value) -> Result<(), Refusal> {
        (self.0)(record).await
    }
}

impl fmt::Debug for Records {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Records { .. }")
    }
}

/// One call of an operation.
pub struct Call {
    caller: Option<Caller>,
    /// Where a streaming operation sends its records.
    pub records: Records,
    /// Resolves when the caller cancels the call.
    pub cancelled: Pin<Box<dyn Future<Output = ()> + Send>>,
    /// Whether the call asks what the operation would do, and has it do
    /// nothing. An operation that does not preview ignores it.
    pub preview: bool,
}

impl Call {
    /// A call by `caller`, the principal the front end authenticated and
    /// the connection that carries the principal's calls, where the
    /// application has one. Nobody cancels the call or reads its records.
    pub fn new(caller: Caller) -> Self {
        Self {
            caller: Some(caller),
            ..Self::unattributed()
        }
    }

    /// A call no principal makes, which an operation that judges or records
    /// its caller refuses as `unauthenticated`.
    pub fn unattributed() -> Self {
        Self {
            caller: None,
            records: Records::discarded(),
            cancelled: Box::pin(std::future::pending()),
            preview: false,
        }
    }

    /// Who makes the call. A call no principal makes is refused as
    /// `unauthenticated`.
    pub fn caller(&self) -> Result<&Caller, Refusal> {
        self.caller.as_ref().ok_or_else(Refusal::unauthenticated)
    }

    pub fn records(mut self, records: Records) -> Self {
        self.records = records;
        self
    }

    /// Cancels the call when `cancelled` resolves.
    pub fn cancelled(mut self, cancelled: impl Future<Output = ()> + Send + 'static) -> Self {
        self.cancelled = Box::pin(cancelled);
        self
    }

    pub fn preview(mut self, preview: bool) -> Self {
        self.preview = preview;
        self
    }
}

impl fmt::Debug for Call {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Call")
            .field("caller", &self.caller)
            .field("preview", &self.preview)
            .finish_non_exhaustive()
    }
}

type Run<I, O> = dyn Fn(Call, I) -> CallFuture<O> + Send + Sync;

/// An operation with the types of its input and its result.
pub struct TypedOperation<I, O> {
    operation: Operation,
    documents: fn(&I) -> Vec<DocumentScope>,
    run: Arc<Run<I, O>>,
}

impl<I, O> Clone for TypedOperation<I, O> {
    fn clone(&self) -> Self {
        Self {
            operation: self.operation.clone(),
            documents: self.documents,
            run: self.run.clone(),
        }
    }
}

impl<I, O> TypedOperation<I, O> {
    pub fn operation(&self) -> &Operation {
        &self.operation
    }

    /// The documents a call with `input` reaches: none for an operation that
    /// is not of [`Kind::Document`].
    pub fn documents(&self, input: &I) -> Vec<DocumentScope> {
        (self.documents)(input)
    }

    /// Runs the operation for `call`'s caller.
    pub fn call(&self, call: Call, input: I) -> CallFuture<O> {
        (self.run)(call, input)
    }
}

impl<I: JsonSchema, O: JsonSchema> TypedOperation<I, O> {
    /// The operation `name`, which `run` runs: its input and result schemas
    /// are those of `I` and `O`. It declares no refusal code, is idempotent
    /// when it is a query, and reaches no document.
    pub fn new<F, Fut>(
        name: &str,
        description: &str,
        kind: Kind,
        effect: Effect,
        scope: &str,
        run: F,
    ) -> Self
    where
        F: Fn(Call, I) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<O, Refusal>> + Send + 'static,
    {
        let input = SchemaSettings::draft2020_12()
            .for_deserialize()
            .into_generator()
            .into_root_schema_for::<I>();
        let output = SchemaSettings::draft2020_12()
            .for_serialize()
            .into_generator()
            .into_root_schema_for::<O>();
        let object = |schema: schemars::Schema| {
            schema
                .as_object()
                .expect("a root schema is an object")
                .clone()
        };
        Self {
            operation: Operation {
                name: name.to_owned(),
                description: description.to_owned(),
                kind,
                effect,
                scope: scope.to_owned(),
                input: object(input),
                output: object(output),
                refusals: BTreeMap::new(),
                idempotent: effect == Effect::Query,
                streams: false,
                preview: false,
                positional: Vec::new(),
            },
            documents: |_| Vec::new(),
            run: Arc::new(move |call, input| Box::pin(run(call, input))),
        }
    }

    /// An operation over a store's documents, which refuses with the codes
    /// a store and a front end refuse with, and refuses a call no principal
    /// makes before `run` takes it.
    pub(crate) fn declared<F, Fut>(
        name: &str,
        description: &str,
        kind: Kind,
        effect: Effect,
        scope: &str,
        documents: fn(&I) -> Vec<DocumentScope>,
        run: F,
    ) -> Self
    where
        O: 'static,
        F: Fn(Call, I) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<O, Refusal>> + Send + 'static,
    {
        let attributed = move |call: Call, input: I| -> CallFuture<O> {
            match call.caller().err() {
                Some(refused) => Box::pin(async move { Err(refused) }),
                None => Box::pin(run(call, input)),
            }
        };
        let mut operation = Self::new(name, description, kind, effect, scope, attributed);
        operation.documents = documents;
        for (code, category) in STORE_REFUSALS.iter().chain(CALLER_REFUSALS) {
            operation = operation.refusal(code, *category);
        }
        operation
    }
}

impl<I, O> TypedOperation<I, O> {
    /// Whether a retry of a call leaves what the call left.
    pub fn idempotent(mut self, idempotent: bool) -> Self {
        self.operation.idempotent = idempotent;
        self
    }

    /// Declares that the operation sends records while it runs.
    pub fn streams(mut self) -> Self {
        self.operation.streams = true;
        self
    }

    /// Declares that the operation refuses with `code`, under `category`.
    pub fn refusal(mut self, code: &str, category: Category) -> Self {
        self.operation.refusals.insert(code.to_owned(), category);
        self
    }

    /// Declares that a call can ask what the operation would do.
    pub fn previews(mut self) -> Self {
        self.operation.preview = true;
        self
    }

    /// The input properties a command line takes by position, in order.
    pub fn positional(mut self, properties: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.operation.positional = properties.into_iter().map(Into::into).collect();
        self
    }
}

/// Takes each operation of a set with the types of its input and its result.
/// A front end that describes and converts typed operations itself
/// implements this; [`Catalogue`](crate::Catalogue) implements it for one
/// that takes JSON.
pub trait Visit {
    /// Takes `operation`, or refuses one it cannot offer.
    fn operation<I, O>(&mut self, operation: TypedOperation<I, O>) -> Result<(), CatalogueError>
    where
        I: JsonSchema + DeserializeOwned + Send + 'static,
        O: JsonSchema + Serialize + Send + 'static;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, Deserialize, JsonSchema)]
    struct Note {
        title: String,
    }

    #[derive(Debug, PartialEq, Serialize, JsonSchema)]
    struct Length {
        characters: usize,
    }

    /// An operation of another crate: the length of a note's title, or the
    /// preview flag's value as the length when the call is a preview.
    fn length() -> TypedOperation<Note, Length> {
        TypedOperation::new(
            "notes.note.length",
            "The length of a note's title.",
            Kind::Workspace,
            Effect::Query,
            "notes:read",
            |call: Call, note: Note| async move {
                call.caller().map(drop).or_else(|refused| {
                    if call.preview {
                        Ok(())
                    } else {
                        Err(refused)
                    }
                })?;
                Ok(Length {
                    characters: note.title.chars().count(),
                })
            },
        )
    }

    #[test]
    fn an_operation_is_described_by_the_schemas_of_its_input_and_result() {
        let operation = length();
        let described = operation.operation();

        assert_eq!(described.name, "notes.note.length");
        assert_eq!(described.kind, Kind::Workspace);
        assert_eq!(described.scope, "notes:read");
        assert_eq!(described.input["required"], serde_json::json!(["title"]));
        assert_eq!(
            described.output["required"],
            serde_json::json!(["characters"])
        );
        assert!(described.refusals.is_empty());
    }

    #[test]
    fn an_operation_previews_takes_positions_and_refuses_only_as_it_declares() {
        let plain = length();
        let declared = length()
            .previews()
            .positional(["title"])
            .idempotent(false)
            .refusal("note_missing", Category::NotFound);

        assert!(!plain.operation().preview);
        assert!(plain.operation().positional.is_empty());
        assert!(plain.operation().idempotent);
        assert!(declared.operation().preview);
        assert_eq!(declared.operation().positional, ["title"]);
        assert!(!declared.operation().idempotent);
        assert_eq!(
            declared.operation().refusals,
            BTreeMap::from([("note_missing".to_owned(), Category::NotFound)])
        );
    }

    #[tokio::test]
    async fn a_call_carries_whether_it_is_a_preview_and_who_makes_it() {
        let operation = length();
        let note = || Note {
            title: "four".to_owned(),
        };

        let previewed = operation
            .call(Call::unattributed().preview(true), note())
            .await;
        let refused = operation.call(Call::unattributed(), note()).await;

        assert_eq!(previewed, Ok(Length { characters: 4 }));
        assert_eq!(
            refused.expect_err("no principal makes the call").code,
            "unauthenticated"
        );
    }
}
