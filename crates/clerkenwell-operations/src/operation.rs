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
    /// Who makes the call: the principal the front end authenticated, and
    /// the connection that carries the principal's calls, where the
    /// application has one.
    pub caller: Caller,
    /// Where a streaming operation sends its records.
    pub records: Records,
    /// Resolves when the caller cancels the call.
    pub cancelled: Pin<Box<dyn Future<Output = ()> + Send>>,
}

impl Call {
    /// A call by `caller` that nobody cancels and whose records nobody reads.
    pub fn new(caller: Caller) -> Self {
        Self {
            caller,
            records: Records::discarded(),
            cancelled: Box::pin(std::future::pending()),
        }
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
}

impl fmt::Debug for Call {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Call")
            .field("caller", &self.caller)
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
    /// An operation that refuses with the codes a store and a front end
    /// refuse with, idempotent when it is a query.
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
                refusals: STORE_REFUSALS
                    .iter()
                    .chain(CALLER_REFUSALS)
                    .map(|(code, category)| ((*code).to_owned(), *category))
                    .collect(),
                idempotent: effect == Effect::Query,
                streams: false,
            },
            documents,
            run: Arc::new(move |call, input| Box::pin(run(call, input))),
        }
    }
}

impl<I, O> TypedOperation<I, O> {
    pub(crate) fn idempotent(mut self, idempotent: bool) -> Self {
        self.operation.idempotent = idempotent;
        self
    }

    pub(crate) fn streams(mut self) -> Self {
        self.operation.streams = true;
        self
    }

    pub(crate) fn refusal(mut self, (code, category): (&str, Category)) -> Self {
        self.operation.refusals.insert(code.to_owned(), category);
        self
    }
}

/// Takes each operation of a set with the types of its input and its result.
/// A front end that describes and converts typed operations itself
/// implements this; [`Catalogue`](crate::Catalogue) implements it for one
/// that takes JSON.
pub trait Visit {
    fn operation<I, O>(&mut self, operation: TypedOperation<I, O>)
    where
        I: JsonSchema + DeserializeOwned + Send + 'static,
        O: JsonSchema + Serialize + Send + 'static;
}
