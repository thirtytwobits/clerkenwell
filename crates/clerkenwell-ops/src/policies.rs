//! The application's per-document access, as the resource policy each
//! document operation names.

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Arc;

use clapham::{Category, OAuthContext, Refusal, ResourcePolicy};
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::documents::{
    CreateInput, DeleteInput, EditInput, EditTextInput, GetInput, ListInput, CREATE, DELETE, EDIT,
    EDIT_TEXT, GET, LIST,
};

/// What a document operation reaches: one document of an entity, or, for
/// `clerkenwell.document.list`, every document of it. A reversal reaches the
/// document of each change it names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentScope {
    pub entity: String,
    /// The document; `None` for every document of the entity.
    pub id: Option<String>,
    /// The parameters that choose the store keeping the entity's documents.
    pub store: BTreeMap<String, String>,
}

impl DocumentScope {
    pub(crate) fn new(entity: &str, id: Option<&str>, store: &BTreeMap<String, String>) -> Self {
        Self {
            entity: entity.to_owned(),
            id: id.map(str::to_owned),
            store: store.clone(),
        }
    }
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

/// The resource policy of every document operation, each under the name its
/// descriptor names, for the application to register on its
/// `clapham::Configuration`. Each refuses a call `check` refuses as
/// `forbidden`, before the operation runs.
pub fn document_policies<F, Fut>(check: F) -> Vec<(String, ResourcePolicy)>
where
    F: Fn(OAuthContext, DocumentScope) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<(), Forbidden>> + Send + 'static,
{
    use crate::proposals::{self as p, Target};
    use clerkenwell_session::proposals::{
        ProposalRequest, ProposalTarget, ProposeRequest, RejectRequest,
    };
    let check = Arc::new(check);
    vec![
        policy::<ProposalTarget, _, _>(p::LIST, check.clone(), Target::scope),
        policy::<ProposalRequest, _, _>(p::GET, check.clone(), Target::scope),
        policy::<ProposeRequest, _, _>(p::PROPOSE, check.clone(), Target::scope),
        policy::<ProposalRequest, _, _>(p::ACCEPT, check.clone(), Target::scope),
        policy::<RejectRequest, _, _>(p::REJECT, check.clone(), Target::scope),
        policy::<ProposalRequest, _, _>(p::WITHDRAW, check.clone(), Target::scope),
        policy::<crate::history::History, _, _>(
            crate::history::HISTORY,
            check.clone(),
            crate::history::history_scope,
        ),
        policy::<crate::history::Watch, _, _>(
            crate::history::WATCH,
            check.clone(),
            crate::history::watch_scope,
        ),
        policy::<crate::history::Blame, _, _>(
            crate::history::BLAME,
            check.clone(),
            crate::history::blame_scope,
        ),
        policy::<ListInput, _, _>(LIST, check.clone(), ListInput::scope),
        policy::<GetInput, _, _>(GET, check.clone(), GetInput::scope),
        policy::<CreateInput, _, _>(CREATE, check.clone(), CreateInput::scope),
        policy::<EditInput, _, _>(EDIT, check.clone(), EditInput::scope),
        policy::<EditTextInput, _, _>(EDIT_TEXT, check.clone(), EditTextInput::scope),
        policy::<DeleteInput, _, _>(DELETE, check.clone(), DeleteInput::scope),
        policy_of_each(crate::reversals::REVERT, check, crate::reversals::scopes),
    ]
}

/// The policy of the operation `name`, whose input `I` reaches one scope.
fn policy<I, F, Fut>(
    name: &str,
    check: Arc<F>,
    scope: fn(&I) -> DocumentScope,
) -> (String, ResourcePolicy)
where
    I: JsonSchema + DeserializeOwned + Send + 'static,
    F: Fn(OAuthContext, DocumentScope) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<(), Forbidden>> + Send + 'static,
{
    policy_of_each(name, check, move |input: &I| vec![scope(input)])
}

/// The policy of the operation `name`, whose input `I` reaches each of
/// `scopes`: a call `check` refuses any of them is refused.
fn policy_of_each<I, F, Fut>(
    name: &str,
    check: Arc<F>,
    scopes: impl Fn(&I) -> Vec<DocumentScope> + Send + Sync + 'static,
) -> (String, ResourcePolicy)
where
    I: JsonSchema + DeserializeOwned + Send + 'static,
    F: Fn(OAuthContext, DocumentScope) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<(), Forbidden>> + Send + 'static,
{
    let policy = ResourcePolicy::typed(move |auth: OAuthContext, input: I| {
        let (check, scopes) = (check.clone(), scopes(&input));
        async move {
            for scope in scopes {
                check(auth.clone(), scope).await.map_err(forbidden)?;
            }
            Ok(())
        }
    });
    (name.to_owned(), policy)
}

fn forbidden(forbidden: Forbidden) -> Refusal {
    let mut refusal = Refusal::new("forbidden", Category::Refused, forbidden.message);
    refusal.details = forbidden.details;
    refusal
}
