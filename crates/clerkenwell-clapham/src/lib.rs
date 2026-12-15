//! Clerkenwell's operations, contributed to Clapham.
//!
//! [`contribute`] gives a Clapham composition each operation of
//! `clerkenwell-operations`: the `clerkenwell` namespace's document and
//! recovery operations, and one operation per projection, mutation and
//! command of the application's definition, under its namespace.
//!
//! Every operation runs under the caller's verified OAuth grant, as the
//! caller [`GrantHost::caller`] maps it to. Each document operation names a
//! resource policy of its own name, which [`document_policies`] makes from
//! the application's per-document check and the application registers on
//! its `clapham::Configuration`. A composition that registers none is
//! refused.
//!
//! A [`Contributor`] gives Clapham the operations another crate makes with
//! `clerkenwell-operations`' types, as one contribution.

use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};

use clapham::{
    Contribution, Evidence, Handler, HandlerFuture, Locality, OAuthContext, Outcome, ResourcePolicy,
};
use clerkenwell_axum::ProjectionServer;
use clerkenwell_operations::{
    Call, CatalogueError, Category, Dispatch, DocumentInput, DocumentScope, Effect, Entry,
    GeneratedHost, Kind, Operation, OperationsHost, Records, Refusal, TypedOperation, Visit,
    VisitInputs, NAMESPACE,
};
use clerkenwell_session::{AuthoringStates, Caller};
use schemars::{JsonSchema, Schema};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;

/// The application, with its identity binding.
pub trait GrantHost: OperationsHost {
    /// The caller the verified grant `auth` acts as: the principal the call
    /// is made by, and the connection that carries the grant's calls, where
    /// the application has one. `None` refuses the call as
    /// `unauthenticated`.
    fn caller(&self, auth: &OAuthContext) -> Option<Caller>;
}

/// Why the application refuses a grant a document, as `forbidden`.
#[derive(Debug, Clone, PartialEq)]
pub struct Forbidden {
    pub message: String,
    pub details: Option<Value>,
}

impl Forbidden {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            details: None,
        }
    }
}

/// Why a definition entry cannot be a Clapham operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContributionError {
    /// The operation's complete name.
    pub operation: String,
    pub reason: String,
}

impl std::fmt::Display for ContributionError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "{} is not an operation: {}",
            self.operation, self.reason
        )
    }
}

impl std::error::Error for ContributionError {}

impl From<CatalogueError> for ContributionError {
    fn from(error: CatalogueError) -> Self {
        Self {
            operation: error.operation,
            reason: error.reason,
        }
    }
}

/// The operations of a running server: the `clerkenwell` namespace's
/// document and recovery operations over the stores its authoring states
/// keep, where it serves any, and an operation per projection, mutation and
/// command of its registry, under its namespace.
pub fn contribute<A: GeneratedHost>(
    server: Arc<ProjectionServer<A>>,
    host: Arc<dyn GrantHost>,
) -> Result<Vec<Contribution>, ContributionError> {
    let mut contributions = Vec::new();
    if let Some(authoring) = server.application().authoring_states() {
        let mut clerkenwell = Contributor::new(NAMESPACE, host.clone());
        clerkenwell_operations::document_operations(
            authoring.clone(),
            host.clone(),
            &mut clerkenwell,
        )?;
        clerkenwell_operations::recovery_operations(
            authoring.stores().clone(),
            host.clone(),
            &mut clerkenwell,
        )?;
        contributions.push(clerkenwell.contribution());
    }
    let namespace = server.application().registry().namespace();
    let entries = clerkenwell_operations::generated_operations(&server)?;
    let mut generated = Contribution::new(namespace);
    for entry in entries {
        let operation = descriptor(entry.operation())?;
        generated = generated.operation(
            operation,
            Generated {
                entry,
                host: Some(host.clone()),
            },
        );
    }
    contributions.push(generated);
    Ok(contributions)
}

/// The recovery operations over `authoring`'s stores, for a process that
/// holds the workspace under the application's exclusivity and runs no
/// server.
pub fn contribute_held(
    authoring: AuthoringStates,
    host: Arc<dyn GrantHost>,
) -> Result<Contribution, ContributionError> {
    let mut clerkenwell = Contributor::new(NAMESPACE, host.clone());
    clerkenwell_operations::recovery_operations(
        authoring.stores().clone(),
        host,
        &mut clerkenwell,
    )?;
    Ok(clerkenwell.contribution())
}

/// The resource policy of every document operation, each under the name its
/// descriptor names, for the application to register on its
/// `clapham::Configuration`. Each refuses a call `check` refuses as
/// `forbidden`, before the operation runs.
pub fn document_policies<F, Fut>(check: F) -> Vec<(String, ResourcePolicy)>
where
    F: Fn(OAuthContext, DocumentScope) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<(), Forbidden>> + Send + 'static,
{
    let mut policies = Policies {
        check: Arc::new(check),
        policies: Vec::new(),
    };
    clerkenwell_operations::document_inputs(&mut policies);
    policies.policies
}

/// The policies of the document operations, each made from one check.
struct Policies<F> {
    check: Arc<F>,
    policies: Vec<(String, ResourcePolicy)>,
}

impl<F, Fut> VisitInputs for Policies<F>
where
    F: Fn(OAuthContext, DocumentScope) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<(), Forbidden>> + Send + 'static,
{
    fn input<I>(&mut self, operation: &'static str)
    where
        I: DocumentInput + JsonSchema + DeserializeOwned + Send + 'static,
    {
        let check = self.check.clone();
        // A call `check` refuses any document of is refused.
        let policy = ResourcePolicy::typed(move |auth: OAuthContext, input: I| {
            let (check, scopes) = (check.clone(), input.documents());
            async move {
                for scope in scopes {
                    check(auth.clone(), scope).await.map_err(|forbidden| {
                        refusal(
                            Refusal::forbidden(forbidden.message).with_details(forbidden.details),
                        )
                    })?;
                }
                Ok(())
            }
        });
        self.policies.push((operation.to_owned(), policy));
    }
}

/// The contribution of one namespace, which takes each operation made with
/// `clerkenwell-operations`' types as a Clapham typed operation. An
/// operation whose complete name is not a Clapham operation name is
/// refused.
pub struct Contributor {
    namespace: String,
    contribution: Contribution,
    host: Option<Arc<dyn GrantHost>>,
}

impl Contributor {
    /// The contribution of `namespace`, each of whose operations runs as
    /// the caller `host` maps the call's grant to.
    pub fn new(namespace: &str, host: Arc<dyn GrantHost>) -> Self {
        Self {
            namespace: namespace.to_owned(),
            contribution: Contribution::new(namespace),
            host: Some(host),
        }
    }

    /// The contribution of `namespace`, each of whose operations is called
    /// by no principal: for operations that judge none, which Clapham's
    /// scopes and policies alone gate.
    pub fn unattributed(namespace: &str) -> Self {
        Self {
            namespace: namespace.to_owned(),
            contribution: Contribution::new(namespace),
            host: None,
        }
    }

    /// The operations taken, as Clapham composes them.
    pub fn contribution(self) -> Contribution {
        self.contribution
    }
}

impl std::fmt::Debug for Contributor {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Contributor")
            .field("namespace", &self.namespace)
            .field("attributed", &self.host.is_some())
            .finish_non_exhaustive()
    }
}

impl Visit for Contributor {
    fn operation<I, O>(&mut self, operation: TypedOperation<I, O>) -> Result<(), CatalogueError>
    where
        I: JsonSchema + DeserializeOwned + Send + 'static,
        O: JsonSchema + Serialize + Send + 'static,
    {
        let described = operation.operation();
        let mut typed = clapham::TypedOperation::<I, O>::new(
            described.name.as_str(),
            described.description.as_str(),
            effect(described.effect),
        )
        .map_err(|error| CatalogueError {
            operation: described.name.clone(),
            reason: format!("it is not a Clapham operation: {error}"),
        })?
        .locality(locality(described.kind))
        .require_scope(described.scope.as_str())
        .idempotent(described.idempotent)
        .streams(described.streams)
        .preview(described.preview)
        .positional(described.positional.clone())
        .open_world(false);
        if described.kind == Kind::Document {
            // Each document operation names a policy of its own name, which
            // `document_policies` makes.
            typed = typed.policy(described.name.as_str());
        }
        for (code, declared) in &described.refusals {
            typed = typed.refusal(code.as_str(), category(*declared));
        }
        let host = self.host.clone();
        let contribution = std::mem::replace(
            &mut self.contribution,
            Contribution::new(self.namespace.as_str()),
        );
        self.contribution =
            contribution.typed_operation(typed, move |call: clapham::Call, input: I| {
                let (operation, host) = (operation.clone(), host.clone());
                async move {
                    let (call, sink) = call_of(host.as_deref(), &call)?;
                    operation
                        .call(call, input)
                        .await
                        .map_err(|refused| sink.refusal(refused))
                }
            });
        Ok(())
    }
}

/// The handler of one generated operation.
struct Generated {
    entry: Entry,
    host: Option<Arc<dyn GrantHost>>,
}

impl Handler for Generated {
    fn call(&self, call: clapham::Call) -> HandlerFuture<'_> {
        Box::pin(async move {
            let (neutral, sink) = call_of(self.host.as_deref(), &call)?;
            self.entry
                .call(neutral, call.input)
                .await
                .map(Outcome::new)
                .map_err(|refused| sink.refusal(refused))
        })
    }
}

/// The Clapham descriptor of a generated operation.
fn descriptor(operation: &Operation) -> Result<clapham::Operation, ContributionError> {
    let invalid = |reason: String| ContributionError {
        operation: operation.name.clone(),
        reason,
    };
    Ok(clapham::Operation {
        name: operation
            .name
            .parse()
            .map_err(|_| invalid("it is not a Clapham operation name".to_owned()))?,
        title: None,
        description: operation.description.clone(),
        input: operation.input.clone(),
        output: Some(
            Schema::try_from(Value::Object(operation.output.clone()))
                .map_err(|error| invalid(format!("its output schema is invalid: {error}")))?,
        ),
        effect: effect(operation.effect),
        scopes: vec![operation.scope.clone()],
        policies: Vec::new(),
        locality: locality(operation.kind),
        refusals: operation
            .refusals
            .iter()
            .map(|(code, declared)| (code.clone(), category(*declared)))
            .collect(),
        streams: operation.streams,
        preview: operation.preview,
        positional: operation.positional.clone(),
        confirmation: false,
        idempotent: operation.idempotent,
        open_world: false,
    })
}

/// The refusal a Clapham record sink gave, kept as Clapham made it.
#[derive(Clone, Default)]
struct Sink(Arc<Mutex<Option<clapham::Refusal>>>);

impl Sink {
    /// `refused` as Clapham carries it: the record sink's own refusal where
    /// the operation ended with that.
    fn refusal(&self, refused: Refusal) -> clapham::Refusal {
        let kept = self.0.lock().unwrap_or_else(PoisonError::into_inner).take();
        match kept {
            Some(kept) if kept.code == refused.code && kept.message == refused.message => kept,
            _ => refusal(refused),
        }
    }
}

/// `call` as an operation takes it, and the sink that keeps a refusal of
/// its records. With a `host` the call is made by the caller its grant acts
/// as; without one, by no principal.
fn call_of(
    host: Option<&dyn GrantHost>,
    call: &clapham::Call,
) -> Result<(Call, Sink), clapham::Refusal> {
    let neutral = match host {
        Some(host) => Call::new(
            host.caller(&call.auth)
                .ok_or_else(|| refusal(Refusal::unauthenticated()))?,
        ),
        None => Call::unattributed(),
    };
    let sink = Sink::default();
    let (records, kept) = (call.records.clone(), sink.clone());
    let records = Records::new(move |record| {
        let (records, kept) = (records.clone(), kept.clone());
        async move {
            records.send(record).await.map_err(|refused| {
                // The operation ends with this refusal, which `Sink::refusal`
                // gives back as Clapham made it.
                let ended = Refusal::new(
                    refused.code.clone(),
                    Category::Internal,
                    refused.message.clone(),
                );
                *kept.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(refused);
                ended
            })
        }
    });
    let cancel = call.cancel.clone();
    let neutral = neutral
        .records(records)
        .preview(call.preview)
        .cancelled(async move { cancel.cancelled().await });
    Ok((neutral, sink))
}

fn refusal(refused: Refusal) -> clapham::Refusal {
    let mut refusal =
        clapham::Refusal::new(refused.code, category(refused.category), refused.message)
            .with_evidence(match refused.dispatch {
                Dispatch::NotDispatched => Evidence::NotDispatched,
                Dispatch::Completed => Evidence::Completed,
                Dispatch::Uncertain => Evidence::Uncertain,
            });
    refusal.details = refused.details;
    refusal.retryable = refused.retryable;
    refusal
}

fn category(category: Category) -> clapham::Category {
    match category {
        Category::InvalidInput => clapham::Category::InvalidInput,
        Category::NotFound => clapham::Category::NotFound,
        Category::Conflict => clapham::Category::Conflict,
        Category::Refused => clapham::Category::Refused,
        Category::Unavailable => clapham::Category::Unavailable,
        Category::Interrupted => clapham::Category::Interrupted,
        Category::Configuration => clapham::Category::Configuration,
        Category::Internal => clapham::Category::Internal,
    }
}

fn effect(effect: Effect) -> clapham::Effect {
    match effect {
        Effect::Query => clapham::Effect::Query,
        Effect::Mutation => clapham::Effect::Mutation,
        Effect::Administrative => clapham::Effect::Administrative,
        Effect::Destructive => clapham::Effect::Destructive,
    }
}

/// Where Clapham runs an operation: a recovery or workspace operation in
/// the process that holds the workspace, any other in the daemon that runs
/// the server.
fn locality(kind: Kind) -> Locality {
    match kind {
        Kind::Recovery | Kind::Workspace => Locality::Workspace,
        Kind::Document | Kind::Generated => Locality::Daemon,
    }
}
