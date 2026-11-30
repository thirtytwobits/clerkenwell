//! Session requests and notifications for authorised document watches.
use clerkenwell_events::{ChangeCursor, ChangeEvent};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const WATCH: &str = "document.watch";
pub const UNWATCH: &str = "document.unwatch";
pub const UPDATE: &str = "document.change";

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WatchRequest {
    pub entity: String,
    pub id: String,
    #[serde(default)]
    pub store: BTreeMap<String, String>,
    pub after: Option<ChangeCursor>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct WatchAccepted {
    pub subscription_id: u64,
    pub cursor: ChangeCursor,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WatchSubscription {
    pub subscription_id: u64,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WatchUpdate {
    Record {
        subscription_id: u64,
        event: Box<ChangeEvent>,
    },
    End {
        subscription_id: u64,
    },
    Error {
        subscription_id: u64,
        message: String,
        details: Option<serde_json::Value>,
    },
}
