//! The documents a call reaches.

use std::collections::BTreeMap;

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

/// The input of a [`Kind::Document`](crate::Kind::Document) operation.
pub trait DocumentInput {
    /// The documents a call with this input reaches.
    fn documents(&self) -> Vec<DocumentScope>;
}

/// Takes the name and the input type of each document operation, for a
/// front end that builds its access checks apart from the operations.
pub trait VisitInputs {
    fn input<I>(&mut self, operation: &'static str)
    where
        I: DocumentInput + schemars::JsonSchema + serde::de::DeserializeOwned + Send + 'static;
}
