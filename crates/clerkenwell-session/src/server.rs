//! Serving the projection session protocol on one connection.
//!
//! A transport hands each request to [`serve_request`] with the application's
//! [`ProjectionHost`] and the connection's subscriptions. It answers the
//! request with the reply's result and sends each of the reply's events as a
//! `projection.update` notification. A mutation the reply accepted, or a
//! command it served, reaches the subscriptions of every other connection
//! through [`publish`]. A change the application announces reaches every
//! connection's subscriptions through [`deliver_announcement`].
//!
//! A transport that serves a connection's commands while it serves the
//! connection's other requests decodes each request with [`decode_request`]
//! and runs each command with [`run_command`], which reads and changes no
//! subscription. Once a command has run, [`publish_command`] sends each
//! connection's subscriptions the patches it brings them, and
//! [`command_reply`] is its caller's answer.

use std::future::Future;
use std::sync::{Mutex, PoisonError};

use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{json, Value};

use clerkenwell_events::{ChangeEvent, ChangeKind, Principal};
use clerkenwell_schema::AuthoringStatePatch;
use clerkenwell_store::{CollaborationHeld, DocumentPresence};

use crate::announcements::{Announced, AnnouncementFeed};
use crate::authoring::{AuthoringHeld, AuthoringStates, FollowedDocument, Held};
use crate::caller::{Caller, ConnectionId};
use crate::clock::MonotonicClock;
use crate::modifications::{ModificationCounter, Modified, NumberedSnapshot};
use crate::registry::ProjectionRegistry;
use crate::subscriptions::{ProjectionSubscription, ProjectionSubscriptions};
use crate::transport::{
    ProjectionCommandAccepted, ProjectionCommandRequest, ProjectionErrorCode,
    ProjectionErrorEnvelope, ProjectionMutationAccepted, ProjectionMutationRequest,
    ProjectionOperation, ProjectionResyncRequest, ProjectionSubscribeRequest,
    ProjectionTransportEvent, ProjectionUnsubscribeAccepted, ProjectionUnsubscribeRequest,
};

/// A projection protocol request.
#[derive(Debug, Clone, PartialEq)]
pub enum ProjectionRequest {
    Subscribe(ProjectionSubscribeRequest),
    Resync(ProjectionResyncRequest),
    Unsubscribe(ProjectionUnsubscribeRequest),
    Mutate(ProjectionMutationRequest),
    Command(ProjectionCommandRequest),
}

impl ProjectionRequest {
    /// The request `method` names with `params`, or `None` when the method is
    /// not part of the protocol.
    pub fn decode(method: &str, params: Option<Value>) -> Option<Result<Self, ProjectionRefusal>> {
        Some(match ProjectionOperation::for_method(method)? {
            ProjectionOperation::Subscribe => decode_params(params).map(Self::Subscribe),
            ProjectionOperation::Resync => decode_params(params).map(Self::Resync),
            ProjectionOperation::Unsubscribe => decode_params(params).map(Self::Unsubscribe),
            ProjectionOperation::Mutate => decode_params(params).map(Self::Mutate),
            ProjectionOperation::Command => decode_params(params).map(Self::Command),
        })
    }

    pub fn operation(&self) -> ProjectionOperation {
        match self {
            Self::Subscribe(_) => ProjectionOperation::Subscribe,
            Self::Resync(_) => ProjectionOperation::Resync,
            Self::Unsubscribe(_) => ProjectionOperation::Unsubscribe,
            Self::Mutate(_) => ProjectionOperation::Mutate,
            Self::Command(_) => ProjectionOperation::Command,
        }
    }

    /// The projection, mutation or command the request names.
    pub fn name(&self) -> Option<&str> {
        match self {
            Self::Subscribe(request) => Some(&request.projection),
            Self::Mutate(request) => Some(&request.mutation),
            Self::Command(request) => Some(&request.command),
            Self::Resync(_) | Self::Unsubscribe(_) => None,
        }
    }
}

fn decode_params<T: DeserializeOwned>(params: Option<Value>) -> Result<T, ProjectionRefusal> {
    let params = params.ok_or_else(|| {
        ProjectionRefusal::new(
            ProjectionErrorCode::InvalidParams,
            "This method requires params.",
            None,
        )
    })?;
    serde_json::from_value(params).map_err(|error| {
        ProjectionRefusal::new(ProjectionErrorCode::InvalidParams, error.to_string(), None)
    })
}

/// Why a request was refused, before the refusal is addressed to the request.
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectionRefusal {
    pub code: ProjectionErrorCode,
    pub message: String,
    pub details: Option<Value>,
}

impl ProjectionRefusal {
    pub fn new(
        code: ProjectionErrorCode,
        message: impl Into<String>,
        details: Option<Value>,
    ) -> Self {
        Self {
            code,
            message: message.into(),
            details,
        }
    }
}

/// A host's failure, which the session describes to the client whose request
/// it answers.
pub trait ProjectionFailure: Sized {
    /// The failure for a refusal the session raises itself.
    fn refused(refusal: ProjectionRefusal) -> Self;

    /// What the failure tells a client.
    fn describe(&self) -> ProjectionRefusal;

    /// This failure carrying `envelope` to its client.
    fn described(self, envelope: ProjectionErrorEnvelope) -> Self;
}

/// What an application provides to serve projections.
pub trait ProjectionHost: Sync {
    type Snapshot: Serialize + DeserializeOwned + Send;
    type Patch: Serialize + DeserializeOwned + Clone + PartialEq + Send;
    /// What an update leaves its client holding. A client sends it back when
    /// it subscribes again, and is sent only what it lacks.
    type Delivery: Clone + PartialEq + Serialize + DeserializeOwned + Send;
    type MutationResult: Serialize + Send + Sync;
    type CommandResult: Serialize + Send + Sync;
    /// The host's account of a change published on its announcement feed.
    type Announcement: Send + Sync;
    type Failure: ProjectionFailure + Send;

    /// The projections, mutations and commands served.
    fn registry(&self) -> &ProjectionRegistry;

    /// The counter shared by the host's snapshots and the modifications behind them.
    fn modifications(&self) -> &ModificationCounter;

    /// The clock the session measures how long each mutation takes by.
    fn clock(&self) -> &MonotonicClock;

    /// The authoring states of the collaborative documents served, which the
    /// session answers and delivers itself; `None` when none are served.
    fn authoring_states(&self) -> Option<&AuthoringStates> {
        None
    }

    /// The store whose document history `caller` may read, including after deletion.
    fn history_store(
        &self,
        _caller: &Caller,
        _request: &crate::history::WatchRequest,
    ) -> Option<clerkenwell_store::CollaborationService> {
        None
    }

    /// Route `caller`'s proposal operation to its store after checking access to the target.
    fn proposal_store(
        &self,
        _caller: &Caller,
        _target: &crate::proposals::ProposalTarget,
        _access: crate::proposals::ProposalAccess,
    ) -> Option<clerkenwell_store::CollaborationService> {
        None
    }

    /// Judges `candidate`, the document a proposal to `target` would leave
    /// and the document its store holds, before the proposal is recorded or
    /// accepted.
    fn validate_proposal(
        &self,
        _target: &crate::proposals::ProposalTarget,
        _candidate: &clerkenwell_store::CollaborationCandidate<'_>,
    ) -> Result<(), ProjectionRefusal> {
        Err(ProjectionRefusal::new(
            ProjectionErrorCode::UnsupportedMutation,
            "Proposal validation is unavailable.",
            None,
        ))
    }

    /// Route `caller`'s reversal of the change `target` names to the store
    /// that keeps the change's document, after checking the caller's
    /// principal may write the document.
    fn reversal_store(
        &self,
        _caller: &Caller,
        _target: &crate::reversals::RevertTarget,
    ) -> Option<clerkenwell_store::CollaborationService> {
        None
    }

    /// Judges `candidate`, the document the reversal of the change `target`
    /// names would leave and the document its store holds, before the
    /// reversal is committed.
    fn validate_reversal(
        &self,
        _target: &crate::reversals::RevertTarget,
        _candidate: &clerkenwell_store::CollaborationCandidate<'_>,
    ) -> Result<(), ProjectionRefusal> {
        Err(ProjectionRefusal::new(
            ProjectionErrorCode::UnsupportedMutation,
            "Reversal validation is unavailable.",
            None,
        ))
    }

    /// Route `caller`'s creation or deletion of the document `target` names
    /// to the store that keeps it, after checking the caller's principal may
    /// write the document.
    fn document_store(
        &self,
        _caller: &Caller,
        _target: &crate::documents::DocumentTarget,
    ) -> Option<clerkenwell_store::CollaborationService> {
        None
    }

    /// Judges `candidate`, the document a creation of `target` would leave,
    /// before the creation is committed.
    fn validate_creation(
        &self,
        _target: &crate::documents::DocumentTarget,
        _candidate: &clerkenwell_store::CollaborationCandidate<'_>,
    ) -> Result<(), ProjectionRefusal> {
        Err(ProjectionRefusal::new(
            ProjectionErrorCode::UnsupportedMutation,
            "Creation validation is unavailable.",
            None,
        ))
    }

    /// Judges the deletion of the document `target` names, before the store
    /// deletes it: a session's deletion, or the reversal of the document's
    /// creation.
    fn validate_deletion(
        &self,
        _target: &crate::documents::DocumentTarget,
    ) -> Result<(), ProjectionRefusal> {
        Err(ProjectionRefusal::new(
            ProjectionErrorCode::UnsupportedMutation,
            "Deletion validation is unavailable.",
            None,
        ))
    }

    /// The feed for changes the host announces.
    fn announcements(&self) -> Option<&AnnouncementFeed<Self::Announcement>> {
        None
    }

    /// The entities `event`, a change of one of the stores of
    /// [`Self::authoring_states`], touches and the host's account of it, or
    /// `None` when the host announces no such change. The server announces
    /// each, numbered from [`Self::modifications`] on the committing thread,
    /// together with the authoring states of the change it belongs to.
    fn describe_stored(
        &self,
        event: &ChangeEvent,
    ) -> Option<(&'static [&'static str], Self::Announcement)> {
        let _ = event;
        None
    }

    /// `projection`'s state for `caller`, a client that holds `held`, which
    /// may carry only what that client lacks. The session asks for no
    /// authoring state.
    ///
    /// The snapshot covers every modification through the number it reports.
    /// Read [`Self::modifications`] under the same lock as the data for an
    /// exact boundary. Store-backed projections whose host describes its stores' changes
    /// read the number before the data and refresh the value on later announcements.
    fn snapshot(
        &self,
        caller: &Caller,
        projection: &str,
        params: &Value,
        held: Option<&Self::Delivery>,
    ) -> impl Future<Output = Result<NumberedSnapshot<Self::Snapshot>, Self::Failure>> + Send;

    /// What `snapshot` leaves its client holding, for a projection that names
    /// it.
    fn delivered(&self, snapshot: &Self::Snapshot) -> Option<Self::Delivery>;

    /// What `patch` leaves its client holding, for a projection that names
    /// it.
    fn delivered_by_patch(&self, patch: &Self::Patch) -> Option<Self::Delivery>;

    /// Makes `mutation` for `caller`.
    /// The result names the number of the modification the mutation saved,
    /// taken from [`Self::modifications`] while holding whatever keeps a
    /// snapshot from reading the data it saves.
    fn mutate(
        &self,
        caller: &Caller,
        mutation: &str,
        params: Value,
    ) -> impl Future<Output = Result<Modified<Self::MutationResult>, Self::Failure>> + Send;

    /// The patch an accepted mutation sends `subscription`, or `None` when its
    /// change reaches that subscription some other way. The session asks for
    /// no authoring state: those take each change their store announces.
    ///
    /// Patch hooks receive modifications numbered after the subscription's snapshot boundary.
    fn mutation_patch(
        &self,
        mutation: &str,
        result: &Self::MutationResult,
        subscription: &ProjectionSubscription<Held<Self::Delivery>>,
    ) -> impl Future<Output = Option<Self::Patch>> + Send;

    /// Runs `command` for `caller`.
    /// The result names the number of the modification the command saved, as
    /// a mutation's does.
    fn command(
        &self,
        caller: &Caller,
        command: &str,
        params: Value,
    ) -> impl Future<Output = Result<Modified<Self::CommandResult>, Self::Failure>> + Send;

    /// The patch a served command sends `subscription`, or `None` when its
    /// change reaches that subscription some other way. The session asks only
    /// for subscriptions to a projection that reads an entity the command
    /// touches, and for no authoring state.
    fn command_patch(
        &self,
        command: &str,
        result: &Self::CommandResult,
        subscription: &ProjectionSubscription<Held<Self::Delivery>>,
    ) -> impl Future<Output = Option<Self::Patch>> + Send;

    /// The patch an announced change sends `subscription`, or `None` when its
    /// change reaches that subscription some other way. The session asks only
    /// for subscriptions to a projection that reads an entity the change
    /// touches, and for no authoring state.
    fn announcement_patch(
        &self,
        announcement: &Self::Announcement,
        subscription: &ProjectionSubscription<Held<Self::Delivery>>,
    ) -> impl Future<Output = Option<Self::Patch>> + Send;

    /// Called once a session's connection has ended, with no request of the
    /// session left running.
    fn disconnected(&self, connection: ConnectionId) {
        let _ = connection;
    }
}

/// A connection's subscriptions, which the session changes one transition at
/// a time.
pub trait ProjectionConnection<P, D>: Sync {
    /// Runs `transition` on the subscriptions, holding them for the
    /// transition only.
    fn with_subscriptions<R: Send>(
        &self,
        transition: impl FnOnce(&mut ProjectionSubscriptions<P, D>) -> R + Send,
    ) -> impl Future<Output = R> + Send;
}

impl<P: Send, D: Send> ProjectionConnection<P, D> for Mutex<ProjectionSubscriptions<P, D>> {
    async fn with_subscriptions<R: Send>(
        &self,
        transition: impl FnOnce(&mut ProjectionSubscriptions<P, D>) -> R + Send,
    ) -> R {
        transition(&mut self.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

/// A mutation one connection accepted, or a command it served, as every
/// connection publishes it.
#[derive(Debug, Clone, PartialEq)]
pub enum Accepted<M, C> {
    Mutation {
        mutation: String,
        result: M,
        modification: Option<u64>,
    },
    Command {
        command: String,
        result: C,
        modification: Option<u64>,
    },
}

/// A served request's result and the updates it sends.
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectionReply<S, P, M, C> {
    /// The accepted request, as the protocol encodes it.
    pub result: Value,
    /// The updates to send the connection's subscriptions, in order.
    pub events: Vec<ProjectionTransportEvent<S, P>>,
    /// The mutation the request made, or the command it ran, for the other
    /// connections to publish.
    pub accepted: Option<Accepted<M, C>>,
}

type Reply<H> = ProjectionReply<
    <H as ProjectionHost>::Snapshot,
    <H as ProjectionHost>::Patch,
    <H as ProjectionHost>::MutationResult,
    <H as ProjectionHost>::CommandResult,
>;
type Change<H> =
    Accepted<<H as ProjectionHost>::MutationResult, <H as ProjectionHost>::CommandResult>;

/// What a delivery brings a connection's subscriptions: a mutation's change, a
/// command's, or one the application announced.
enum Source<'a, H: ProjectionHost> {
    Mutation {
        mutation: &'a str,
        result: &'a H::MutationResult,
        modification: Option<u64>,
    },
    Command {
        command: &'a str,
        result: &'a H::CommandResult,
        modification: Option<u64>,
    },
    Announced(&'a Announced<H::Announcement>),
}

impl<'a, H: ProjectionHost> Source<'a, H> {
    fn accepted(accepted: &'a Change<H>) -> Self {
        match accepted {
            Accepted::Mutation {
                mutation,
                result,
                modification,
            } => Self::Mutation {
                mutation,
                result,
                modification: *modification,
            },
            Accepted::Command {
                command,
                result,
                modification,
            } => Self::Command {
                command,
                result,
                modification: *modification,
            },
        }
    }

    /// The number of the modification the change saved; `None` when it saved
    /// none.
    fn modification(&self) -> Option<u64> {
        match self {
            Self::Mutation { modification, .. } | Self::Command { modification, .. } => {
                *modification
            }
            Self::Announced(announced) => Some(announced.modification),
        }
    }
}
type Event<H> =
    ProjectionTransportEvent<<H as ProjectionHost>::Snapshot, <H as ProjectionHost>::Patch>;

/// Serves the request `method` names with `params` on `connection`, or
/// returns `None` when the method is not part of the protocol. A request
/// whose params do not decode is refused like a request that fails.
pub async fn serve_request<H, C>(
    host: &H,
    connection: &C,
    method: &str,
    params: Option<Value>,
) -> Option<Result<Reply<H>, H::Failure>>
where
    H: ProjectionHost,
    C: ProjectionConnection<H::Patch, Held<H::Delivery>>,
{
    Some(match decode_request(method, params)? {
        Ok(request) => serve(host, connection, request).await,
        Err(failure) => Err(failure),
    })
}

/// The request `method` names with `params`, or `None` when the method is
/// not part of the protocol. A request whose params do not decode is refused,
/// addressed to its operation.
pub fn decode_request<F: ProjectionFailure>(
    method: &str,
    params: Option<Value>,
) -> Option<Result<ProjectionRequest, F>> {
    let operation = ProjectionOperation::for_method(method)?;
    Some(
        ProjectionRequest::decode(method, params)?
            .map_err(|refusal| addressed(F::refused(refusal), operation, None)),
    )
}

/// Makes `mutation` with `params` for `caller`. It reads and changes no subscription: every
/// connection publishes the change as an [`Accepted::Mutation`]. A failure
/// reaches its client described by a [`ProjectionErrorEnvelope`] addressed to
/// the mutation.
pub async fn run_mutation<H: ProjectionHost>(
    host: &H,
    caller: &Caller,
    mutation: &str,
    params: Value,
) -> Result<Modified<H::MutationResult>, H::Failure> {
    execute_mutation(host, caller, mutation, params)
        .await
        .map_err(|failure| addressed(failure, ProjectionOperation::Mutate, Some(mutation)))
}

/// A command its host ran, for its connection to answer.
#[derive(Debug, Clone, PartialEq)]
pub struct RanCommand<C> {
    pub command: String,
    pub operation_id: Option<String>,
    pub result: C,
    /// The number of the modification the command's updates describe; `None`
    /// when they describe none.
    pub modification: Option<u64>,
}

/// Runs the command `request` names for `caller`. It reads and changes no
/// subscription. A failure reaches its client described by a
/// [`ProjectionErrorEnvelope`] addressed to the command.
pub async fn run_command<H: ProjectionHost>(
    host: &H,
    caller: &Caller,
    request: ProjectionCommandRequest,
) -> Result<RanCommand<H::CommandResult>, H::Failure> {
    let name = request.command.clone();
    execute_command(host, caller, request)
        .await
        .map_err(|failure| addressed(failure, ProjectionOperation::Command, Some(&name)))
}

/// Sends the subscriptions on `connection` the patches the command `ran`
/// brings them. Returns the revision its effects reach there and the updates
/// to send, in order.
pub async fn publish_command<H, C>(
    host: &H,
    connection: &C,
    ran: &RanCommand<H::CommandResult>,
) -> (u64, Vec<Event<H>>)
where
    H: ProjectionHost,
    C: ProjectionConnection<H::Patch, Held<H::Delivery>>,
{
    let source = Source::Command {
        command: &ran.command,
        result: &ran.result,
        modification: ran.modification,
    };
    deliver(host, connection, source).await
}

/// The answer to the command `ran`, whose effects reach `revision` on its
/// caller's connection, as the protocol encodes it. A failure reaches its
/// client described by a [`ProjectionErrorEnvelope`] addressed to the command.
pub fn command_reply<H: ProjectionHost>(
    ran: &RanCommand<H::CommandResult>,
    revision: u64,
) -> Result<Value, H::Failure> {
    encode::<H, _>(&ProjectionCommandAccepted {
        operation_id: ran.operation_id.clone(),
        revision,
        result: &ran.result,
    })
    .map_err(|failure| addressed(failure, ProjectionOperation::Command, Some(&ran.command)))
}

/// Serves one request on `connection`. A failure reaches its client described
/// by a [`ProjectionErrorEnvelope`] addressed to the request.
pub async fn serve<H, C>(
    host: &H,
    connection: &C,
    request: ProjectionRequest,
) -> Result<Reply<H>, H::Failure>
where
    H: ProjectionHost,
    C: ProjectionConnection<H::Patch, Held<H::Delivery>>,
{
    let operation = request.operation();
    let name = request.name().map(str::to_owned);
    let started = host.clock().now();
    let outcome = match request {
        ProjectionRequest::Subscribe(request) => subscribe(host, connection, request).await,
        ProjectionRequest::Resync(request) => resync(host, connection, request).await,
        ProjectionRequest::Unsubscribe(request) => unsubscribe::<H, C>(connection, request).await,
        ProjectionRequest::Mutate(request) => mutate(host, connection, request).await,
        ProjectionRequest::Command(request) => {
            let caller = caller_of(connection).await;
            match execute_command(host, &caller, request).await {
                Ok(ran) => reply_to_command(host, connection, ran).await,
                Err(failure) => Err(failure),
            }
        }
    };
    let outcome = outcome.map_err(|failure| addressed(failure, operation, name.as_deref()));
    if operation == ProjectionOperation::Mutate {
        let latency = host.clock().now().saturating_sub(started);
        let rejection = outcome
            .as_ref()
            .err()
            .map(|failure| failure.describe().code.as_str());
        connection
            .with_subscriptions(move |subscriptions| {
                subscriptions.record_mutation(latency, rejection);
            })
            .await;
    }
    outcome
}

/// Sends the subscriptions on `connection` the patches an accepted mutation,
/// or a served command, brings them. Returns the revision its effects reach
/// there and the updates to send, in order.
pub async fn publish<H, C>(host: &H, connection: &C, accepted: &Change<H>) -> (u64, Vec<Event<H>>)
where
    H: ProjectionHost,
    C: ProjectionConnection<H::Patch, Held<H::Delivery>>,
{
    deliver(host, connection, Source::accepted(accepted)).await
}

/// Sends the subscriptions on `connection` the patches a change the
/// application announced brings them, in order.
pub async fn deliver_announcement<H, C>(
    host: &H,
    connection: &C,
    announced: &Announced<H::Announcement>,
) -> Vec<Event<H>>
where
    H: ProjectionHost,
    C: ProjectionConnection<H::Patch, Held<H::Delivery>>,
{
    deliver(host, connection, Source::Announced(announced))
        .await
        .1
}

/// Sends the subscriptions on `connection` the patches `source` brings them.
/// Returns the revision its effects reach there and the updates to send, in
/// order.
async fn deliver<H, C>(host: &H, connection: &C, source: Source<'_, H>) -> (u64, Vec<Event<H>>)
where
    H: ProjectionHost,
    C: ProjectionConnection<H::Patch, Held<H::Delivery>>,
{
    let registry = host.registry();
    let modification = source.modification();
    let publishes = modification.is_some()
        && match &source {
            Source::Mutation { mutation, .. } => !registry.plans_only(mutation),
            Source::Command { command, .. } => registry
                .command(command)
                .is_some_and(|spec| !spec.touches.is_empty()),
            Source::Announced(announced) => !announced.touches.is_empty(),
        };
    let affects = |projection: &str| match &source {
        Source::Mutation { mutation, .. } => {
            registry.mutation_affects_projection(mutation, projection)
        }
        Source::Command { command, .. } => registry.command_affects_projection(command, projection),
        Source::Announced(announced) => {
            registry.entities_affect_projection(announced.touches, projection)
        }
    };
    let revision = connection
        .with_subscriptions(move |subscriptions| subscriptions.change_revision(publishes))
        .await;
    let mut events = Vec::new();
    if !publishes {
        return (revision, events);
    }
    let affected = connection
        .with_subscriptions(|subscriptions| {
            let mut affected = subscriptions
                .all()
                .iter()
                .filter(|(_, subscription)| {
                    affects(&subscription.projection)
                        && !is_authoring(host, &subscription.projection)
                        && modification.is_some_and(|number| number > subscription.through)
                })
                .map(|(subscription_id, subscription)| (*subscription_id, subscription.clone()))
                .collect::<Vec<_>>();
            affected.sort_by_key(|(subscription_id, _)| *subscription_id);
            affected
        })
        .await;
    for (subscription_id, subscription) in affected {
        let patch = match &source {
            Source::Mutation {
                mutation, result, ..
            } => host.mutation_patch(mutation, result, &subscription).await,
            Source::Command {
                command, result, ..
            } => host.command_patch(command, result, &subscription).await,
            Source::Announced(announced) => {
                host.announcement_patch(&announced.announcement, &subscription)
                    .await
            }
        };
        let Some(patch) = patch else {
            continue;
        };
        let delivered = host.delivered_by_patch(&patch).map(Held::Host);
        let event = connection
            .with_subscriptions(move |subscriptions| {
                subscriptions.deliver_patch(subscription_id, revision, patch, delivered)
            })
            .await;
        events.extend(event);
    }
    (revision, events)
}

/// Sends every subscription on `connection` a snapshot, as after the
/// connection missed updates, recording `reason` as why. A subscription to
/// the authoring state of a document its store holds no longer is sent the
/// document's removal. A subscription whose snapshot cannot be built keeps the
/// revision it holds.
pub async fn resync_all<H, C>(host: &H, connection: &C, reason: &str) -> Vec<Event<H>>
where
    H: ProjectionHost,
    C: ProjectionConnection<H::Patch, Held<H::Delivery>>,
{
    let mut subscriptions = connection
        .with_subscriptions(|subscriptions| {
            subscriptions
                .all()
                .iter()
                .map(|(id, subscription)| {
                    (
                        *id,
                        subscription.clone(),
                        subscriptions.resync_frontiers.get(id).cloned(),
                    )
                })
                .collect::<Vec<_>>()
        })
        .await;
    subscriptions.sort_by_key(|(subscription_id, _, _)| *subscription_id);
    let caller = caller_of(connection).await;
    let mut events = Vec::new();
    for (subscription_id, subscription, base) in subscriptions {
        let read = snapshot_for(
            host,
            &caller,
            &subscription.projection,
            &subscription.params,
            None,
            base.as_deref(),
        );
        let read = match read.await {
            Ok(Some(read)) => read,
            Ok(None) => {
                let removal = deliver_removal::<H, C>(connection, subscription_id, &subscription);
                events.extend(removal.await);
                continue;
            }
            Err(_) => continue,
        };
        let reason = reason.to_owned();
        let resynced = connection
            .with_subscriptions(move |subscriptions| {
                read.resync(subscriptions, subscription_id, &reason)
            })
            .await;
        events.extend(resynced.map(|(_, event)| event));
    }
    events
}

/// Sends the subscriptions on `connection` that follow the document `change`
/// names what the change brings them: the accepted operations a commit adds,
/// or its removal where it was deleted. A subscription whose client already
/// holds the change is sent nothing.
pub async fn deliver_change<H, C>(host: &H, connection: &C, change: &ChangeEvent) -> Vec<Event<H>>
where
    H: ProjectionHost,
    C: ProjectionConnection<H::Patch, Held<H::Delivery>>,
{
    let Some(authoring) = host.authoring_states() else {
        return Vec::new();
    };
    let mut subscriptions = connection
        .with_subscriptions(|subscriptions| {
            subscriptions
                .all()
                .iter()
                .filter(|(_, subscription)| {
                    authoring
                        .plan(&subscription.projection)
                        .is_some_and(|plan| plan.name == change.data.entity)
                })
                .map(|(subscription_id, subscription)| (*subscription_id, subscription.clone()))
                .collect::<Vec<_>>()
        })
        .await;
    subscriptions.sort_by_key(|(subscription_id, _)| *subscription_id);
    let caller = caller_of(connection).await;
    let mut events = Vec::new();
    for (subscription_id, subscription) in subscriptions {
        let Some(Ok(document)) = authoring.follow(&subscription.projection, &subscription.params)
        else {
            continue;
        };
        if document.store != change.source {
            continue;
        }
        if document.id.resource_id != change.data.resource_id {
            continue;
        }
        if change.kind == ChangeKind::Deleted {
            let removal = deliver_removal::<H, C>(connection, subscription_id, &subscription);
            events.extend(removal.await);
            continue;
        }
        let delivery = deliver_state::<H, C>(
            authoring,
            connection,
            subscription_id,
            &subscription,
            &document,
            caller.principal(),
        );
        events.extend(delivery.await);
    }
    events
}

/// The update that tells the client of the subscription `subscription_id` that
/// the store holds the document the subscription follows no longer. `None`
/// when the client holds nothing of the document.
async fn deliver_removal<H, C>(
    connection: &C,
    subscription_id: u64,
    subscription: &ProjectionSubscription<Held<H::Delivery>>,
) -> Option<Event<H>>
where
    H: ProjectionHost,
    C: ProjectionConnection<H::Patch, Held<H::Delivery>>,
{
    subscription.delivered.as_ref()?;
    let patch = AuthoringStatePatch::remove();
    let patch = authoring_patch::<H>(&subscription.projection, patch).ok()?;
    connection
        .with_subscriptions(move |subscriptions| {
            let event = subscriptions.deliver_patch(subscription_id, 0, patch, None)?;
            subscriptions.resync_frontiers.remove(&subscription_id);
            Some(event)
        })
        .await
}

/// The update that brings the client of the subscription `subscription_id` the
/// accepted state of `document`, the document the subscription follows: the
/// operations the client lacks. `None` when the store holds no such document,
/// and when the client holds the state already.
async fn deliver_state<H, C>(
    authoring: &AuthoringStates,
    connection: &C,
    subscription_id: u64,
    subscription: &ProjectionSubscription<Held<H::Delivery>>,
    document: &FollowedDocument,
    principal: &Principal,
) -> Option<Event<H>>
where
    H: ProjectionHost,
    C: ProjectionConnection<H::Patch, Held<H::Delivery>>,
{
    let held = subscription.delivered.as_ref().and_then(Held::authoring);
    let held_frontier = held.map(|h| CollaborationHeld::Frontier(&h.frontier));
    let state = authoring.state(document, held_frontier, principal).ok()??;
    let replacement_base =
        (held.is_none() || state.replaces_held).then(|| state.accepted_frontier_base64.clone());
    let delivered = Held::Authoring(AuthoringHeld::from(&state));
    let patch = AuthoringStatePatch::replace(state);
    let patch = authoring_patch::<H>(&subscription.projection, patch).ok()?;
    let from_revision = subscription.revision;
    let delivery = connection
        .with_subscriptions(move |subscriptions| {
            let event = subscriptions.deliver_following(
                subscription_id,
                from_revision,
                patch,
                delivered,
            )?;
            if let Some(base) = replacement_base {
                subscriptions.resync_frontiers.insert(subscription_id, base);
            }
            Ok::<_, crate::subscriptions::FollowingDelivery>(event)
        })
        .await;
    delivery.ok()
}

fn is_authoring<H: ProjectionHost>(host: &H, projection: &str) -> bool {
    host.authoring_states()
        .is_some_and(|authoring| authoring.plan(projection).is_some())
}

/// The caller that makes `connection`'s requests.
async fn caller_of<P: Send, D: Send>(connection: &impl ProjectionConnection<P, D>) -> Caller {
    connection
        .with_subscriptions(|subscriptions| subscriptions.caller().clone())
        .await
}

struct SubscriptionSnapshot<S, D> {
    snapshot: NumberedSnapshot<S>,
    delivered: Option<Held<D>>,
    /// The oldest base needed to reconcile writes made on this subscription.
    resync_frontier: Option<String>,
}

impl<S, D: Serialize> SubscriptionSnapshot<S, D> {
    fn resync<P>(
        self,
        subscriptions: &mut ProjectionSubscriptions<P, Held<D>>,
        id: u64,
        reason: &str,
    ) -> Option<(
        crate::transport::ProjectionResyncAccepted,
        ProjectionTransportEvent<S, P>,
    )> {
        let event = subscriptions.resync(id, self.snapshot, self.delivered, reason)?;
        if let Some(frontier) = self.resync_frontier {
            subscriptions.resync_frontiers.insert(id, frontier);
        }
        Some(event)
    }
}

/// A subscription's snapshot for a client that holds `held`, served to
/// `caller`, and what it leaves the client holding. `None` when the
/// projection is the authoring state of a document its store does not hold.
async fn snapshot_for<H: ProjectionHost>(
    host: &H,
    caller: &Caller,
    projection: &str,
    params: &Value,
    held: Option<&Held<H::Delivery>>,
    resync_frontier: Option<&str>,
) -> Result<Option<SubscriptionSnapshot<H::Snapshot, H::Delivery>>, H::Failure> {
    let authoring = host.authoring_states();
    if let Some(document) = authoring.and_then(|authoring| authoring.follow(projection, params)) {
        let document = document.map_err(H::Failure::refused)?;
        let state = authoring
            .expect("a followed document is an authoring state's")
            .state(
                &document,
                resync_frontier
                    .map(CollaborationHeld::SnapshotFrom)
                    .or_else(|| {
                        held.and_then(Held::authoring)
                            .map(|h| CollaborationHeld::Frontier(&h.frontier))
                    }),
                caller.principal(),
            )
            .map_err(H::Failure::refused)?;
        let Some(state) = state else {
            return Ok(None);
        };
        let starting = if state.replaces_held {
            None
        } else {
            resync_frontier.or_else(|| held.and_then(Held::authoring).map(|h| h.frontier.as_str()))
        };
        let base = starting
            .unwrap_or(&state.accepted_frontier_base64)
            .to_owned();
        let delivered = Held::Authoring(AuthoringHeld::from(&state));
        // An authoring state takes the operations its store announces, judged
        // by the frontier its client holds, so no modification is numbered.
        let snapshot = NumberedSnapshot {
            snapshot: typed::<H, H::Snapshot>(json!({ "projection": projection, "value": state }))?,
            through: 0,
        };
        return Ok(Some(SubscriptionSnapshot {
            snapshot,
            delivered: Some(delivered),
            resync_frontier: Some(base),
        }));
    }
    let held = match held {
        Some(Held::Host(held)) => Some(held),
        _ => None,
    };
    let snapshot = host.snapshot(caller, projection, params, held).await?;
    let delivered = host.delivered(&snapshot.snapshot).map(Held::Host);
    Ok(Some(SubscriptionSnapshot {
        snapshot,
        delivered,
        resync_frontier: None,
    }))
}

/// `patch` to `projection`, as the host's type for it.
fn authoring_patch<H: ProjectionHost>(
    projection: &str,
    patch: AuthoringStatePatch,
) -> Result<H::Patch, H::Failure> {
    typed::<H, _>(json!({ "projection": projection, "value": patch }))
}

/// `value` as the host's type for it.
fn typed<H: ProjectionHost, T: DeserializeOwned>(value: Value) -> Result<T, H::Failure> {
    serde_json::from_value(value).map_err(|error| {
        H::Failure::refused(ProjectionRefusal::new(
            ProjectionErrorCode::InternalError,
            format!("The host's model does not hold the authoring state: {error}"),
            None,
        ))
    })
}

/// `failure` described to the client of the request it answers.
fn addressed<F: ProjectionFailure>(
    failure: F,
    operation: ProjectionOperation,
    name: Option<&str>,
) -> F {
    let refusal = failure.describe();
    failure.described(ProjectionErrorEnvelope::new(
        refusal.code,
        refusal.message,
        operation,
        name,
        refusal.details,
    ))
}

async fn subscribe<H, C>(
    host: &H,
    connection: &C,
    request: ProjectionSubscribeRequest,
) -> Result<Reply<H>, H::Failure>
where
    H: ProjectionHost,
    C: ProjectionConnection<H::Patch, Held<H::Delivery>>,
{
    if host.registry().projection(&request.projection).is_none() {
        return Err(H::Failure::refused(ProjectionRefusal::new(
            ProjectionErrorCode::UnknownProjection,
            format!("Unknown projection \"{}\".", request.projection),
            Some(json!({ "projection": request.projection })),
        )));
    }
    let params = request.params.unwrap_or_else(|| json!({}));
    let held = request.held.and_then(|held| {
        if is_authoring(host, &request.projection) {
            serde_json::from_value(held).ok().map(Held::Authoring)
        } else {
            serde_json::from_value(held).ok().map(Held::Host)
        }
    });
    let caller = caller_of(connection).await;
    let read = snapshot_for(
        host,
        &caller,
        &request.projection,
        &params,
        held.as_ref(),
        None,
    )
    .await?;
    let followed = host.authoring_states().and_then(|states| {
        let document = states.follow(&request.projection, &params)?.ok()?;
        Some((states, document))
    });
    let presence = followed.as_ref().and_then(|(states, document)| {
        states
            .stores()
            .store(&document.store)?
            .enter_document(&document.id, caller.principal())
    });
    let projection = request.projection;
    let Some(read) = read else {
        let (states, document) = followed.expect("only a followed document is absent");
        return follow_absent::<H, C>(connection, states, &document, projection, params, presence)
            .await;
    };
    let (accepted, events) = connection
        .with_subscriptions(move |subscriptions| {
            let (accepted, events) = subscriptions.accept_subscription(
                projection,
                params,
                held,
                read.snapshot,
                read.delivered,
            );
            if let Some(frontier) = read.resync_frontier {
                subscriptions
                    .resync_frontiers
                    .insert(accepted.subscription_id, frontier);
            }
            if let Some(presence) = presence {
                subscriptions
                    .presence
                    .insert(accepted.subscription_id, presence);
            }
            (accepted, events)
        })
        .await;
    Ok(ProjectionReply {
        result: encode::<H, _>(&accepted)?,
        events,
        accepted: None,
    })
}

/// Accepts a subscription to the authoring state of `document`, which its
/// store does not hold. The subscription sends the document's state once the
/// store holds it.
async fn follow_absent<H, C>(
    connection: &C,
    states: &AuthoringStates,
    document: &FollowedDocument,
    projection: String,
    params: Value,
    presence: Option<DocumentPresence>,
) -> Result<Reply<H>, H::Failure>
where
    H: ProjectionHost,
    C: ProjectionConnection<H::Patch, Held<H::Delivery>>,
{
    let caller = caller_of(connection).await;
    let (accepted, subscription) = connection
        .with_subscriptions(move |subscriptions| {
            let accepted = subscriptions.accept_absent(projection, params);
            if let Some(presence) = presence {
                subscriptions
                    .presence
                    .insert(accepted.subscription_id, presence);
            }
            let subscription = subscriptions.get(accepted.subscription_id).cloned();
            (accepted, subscription)
        })
        .await;
    // A document its store took between the question and the subscription
    // was announced to no subscription: the reply carries its state.
    let mut events = Vec::new();
    if let Some(subscription) = subscription {
        let id = accepted.subscription_id;
        let delivery = deliver_state::<H, C>(
            states,
            connection,
            id,
            &subscription,
            document,
            caller.principal(),
        );
        events.extend(delivery.await);
    }
    Ok(ProjectionReply {
        result: encode::<H, _>(&accepted)?,
        events,
        accepted: None,
    })
}

async fn resync<H, C>(
    host: &H,
    connection: &C,
    request: ProjectionResyncRequest,
) -> Result<Reply<H>, H::Failure>
where
    H: ProjectionHost,
    C: ProjectionConnection<H::Patch, Held<H::Delivery>>,
{
    let subscription_id = request.subscription_id;
    let (subscription, base) = connection
        .with_subscriptions(move |subscriptions| {
            Some((
                subscriptions.get(subscription_id)?.clone(),
                subscriptions
                    .resync_frontiers
                    .get(&subscription_id)
                    .cloned(),
            ))
        })
        .await
        .ok_or_else(|| subscription_not_found::<H>(subscription_id))?;
    let caller = caller_of(connection).await;
    let read = snapshot_for(
        host,
        &caller,
        &subscription.projection,
        &subscription.params,
        None,
        request.authoring_frontier.as_deref().or(base.as_deref()),
    )
    .await?
    .ok_or_else(|| {
        H::Failure::refused(ProjectionRefusal::new(
            ProjectionErrorCode::NotFound,
            format!("The store holds no document for subscription {subscription_id} to follow."),
            Some(json!({ "subscription_id": subscription_id })),
        ))
    })?;
    let (accepted, event) = connection
        .with_subscriptions(move |subscriptions| {
            read.resync(subscriptions, subscription_id, "clientRequested")
        })
        .await
        .ok_or_else(|| subscription_not_found::<H>(subscription_id))?;
    Ok(ProjectionReply {
        result: encode::<H, _>(&accepted)?,
        events: vec![event],
        accepted: None,
    })
}

fn subscription_not_found<H: ProjectionHost>(subscription_id: u64) -> H::Failure {
    H::Failure::refused(ProjectionRefusal::new(
        ProjectionErrorCode::NotFound,
        format!("Projection subscription {subscription_id} does not exist."),
        Some(json!({ "subscription_id": subscription_id })),
    ))
}

async fn unsubscribe<H, C>(
    connection: &C,
    request: ProjectionUnsubscribeRequest,
) -> Result<Reply<H>, H::Failure>
where
    H: ProjectionHost,
    C: ProjectionConnection<H::Patch, Held<H::Delivery>>,
{
    let removed = connection
        .with_subscriptions(move |subscriptions| subscriptions.remove(request.subscription_id))
        .await;
    Ok(ProjectionReply {
        result: encode::<H, _>(&ProjectionUnsubscribeAccepted { removed })?,
        events: Vec::new(),
        accepted: None,
    })
}

async fn mutate<H, C>(
    host: &H,
    connection: &C,
    request: ProjectionMutationRequest,
) -> Result<Reply<H>, H::Failure>
where
    H: ProjectionHost,
    C: ProjectionConnection<H::Patch, Held<H::Delivery>>,
{
    let caller = caller_of(connection).await;
    let mutation = request.mutation;
    let Modified {
        result,
        modification,
    } = execute_mutation(host, &caller, &mutation, request.params).await?;
    let encoded = encode::<H, _>(&result)?;
    let accepted = Accepted::Mutation {
        mutation,
        result,
        modification,
    };
    let (revision, events) = publish(host, connection, &accepted).await;
    let reply = ProjectionMutationAccepted {
        operation_id: request.operation_id,
        base_revision: request.base_revision,
        revision,
        result: encoded,
    };
    Ok(ProjectionReply {
        result: encode::<H, _>(&reply)?,
        events,
        accepted: Some(accepted),
    })
}

async fn execute_mutation<H: ProjectionHost>(
    host: &H,
    caller: &Caller,
    mutation: &str,
    params: Value,
) -> Result<Modified<H::MutationResult>, H::Failure> {
    if host.registry().mutation(mutation).is_none() {
        return Err(H::Failure::refused(ProjectionRefusal::new(
            ProjectionErrorCode::UnknownMutation,
            format!("Unknown mutation \"{mutation}\"."),
            Some(json!({ "mutation": mutation })),
        )));
    }
    host.mutate(caller, mutation, params).await
}

async fn execute_command<H: ProjectionHost>(
    host: &H,
    caller: &Caller,
    request: ProjectionCommandRequest,
) -> Result<RanCommand<H::CommandResult>, H::Failure> {
    let command = request.command;
    if host.registry().command(&command).is_none() {
        return Err(H::Failure::refused(ProjectionRefusal::new(
            ProjectionErrorCode::UnknownCommand,
            format!("Unknown command \"{command}\"."),
            Some(json!({ "command": command })),
        )));
    }
    let Modified {
        result,
        modification,
    } = host.command(caller, &command, request.params).await?;
    Ok(RanCommand {
        command,
        operation_id: request.operation_id,
        result,
        modification,
    })
}

async fn reply_to_command<H, C>(
    host: &H,
    connection: &C,
    ran: RanCommand<H::CommandResult>,
) -> Result<Reply<H>, H::Failure>
where
    H: ProjectionHost,
    C: ProjectionConnection<H::Patch, Held<H::Delivery>>,
{
    let (revision, events) = publish_command(host, connection, &ran).await;
    let result = encode::<H, _>(&ProjectionCommandAccepted {
        operation_id: ran.operation_id.clone(),
        revision,
        result: &ran.result,
    })?;
    Ok(ProjectionReply {
        result,
        events,
        accepted: Some(Accepted::Command {
            command: ran.command,
            result: ran.result,
            modification: ran.modification,
        }),
    })
}

fn encode<H: ProjectionHost, T: Serialize>(value: &T) -> Result<Value, H::Failure> {
    serde_json::to_value(value).map_err(|error| {
        H::Failure::refused(ProjectionRefusal::new(
            ProjectionErrorCode::InternalError,
            format!("Could not encode the projection result: {error}"),
            None,
        ))
    })
}
