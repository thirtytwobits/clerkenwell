//! The proposals resource of a document and its authorised operations.
use clerkenwell_store::{CollaborationDocumentId, Proposal, ProposalDraft};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const RESOURCE: &str = "clerkenwell://{entity}/{id}/proposals{?store*}";
pub const PROPOSE: &str = "document.propose";
pub const ACCEPT: &str = "document.accept";
pub const REJECT: &str = "document.reject";
pub const WITHDRAW: &str = "document.withdraw";
pub const GET: &str = "document.proposal";
pub const LIST: &str = "document.proposals";
pub const WATCH: &str = "document.proposals.watch";
pub const UPDATE: &str = "document.proposals.update";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProposalAccess {
    Read,
    Propose,
    Accept,
    Reject,
    Withdraw,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct ProposalTarget {
    pub entity: String,
    pub id: String,
    #[serde(default)]
    pub store: BTreeMap<String, String>,
}

impl ProposalTarget {
    pub fn document(&self) -> CollaborationDocumentId {
        CollaborationDocumentId::new(&self.entity, &self.id)
    }
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProposeRequest {
    #[serde(flatten)]
    pub target: ProposalTarget,
    pub draft: ProposalDraft,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProposalRequest {
    #[serde(flatten)]
    pub target: ProposalTarget,
    pub proposal_id: String,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RejectRequest {
    #[serde(flatten)]
    pub target: ProposalTarget,
    pub proposal_id: String,
    pub reason: String,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct ProposalSnapshot {
    pub subscription_id: u64,
    pub proposals: Vec<Proposal>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProposalUpdate {
    Snapshot(ProposalSnapshot),
    End {
        subscription_id: u64,
    },
    Error {
        subscription_id: u64,
        message: String,
        details: Option<serde_json::Value>,
    },
}
