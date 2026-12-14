//! The blobs a store's documents name, in a field of the `blobRef` codec.
//!
//! A document's accepted state names a blob, or only its history does: an
//! earlier state of the document's incarnation, or of a deleted document
//! whose tombstone keeps what its deletion removed. A store holds the
//! operations of a document's present incarnation alone, so a blob only an
//! earlier incarnation named is named by none.
use super::*;
use clerkenwell_schema::{BlobRef, GeneratedCollaborationValueCodec};
use history::{HistoryNode, Journals};
use merge::State;

/// Whether a document's accepted state names a blob, or only its history does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlobNaming {
    /// The document's accepted state names the blob.
    Accepted,
    /// An earlier state of the document names the blob, and its accepted
    /// state does not; or the document is deleted and a state its tombstone
    /// keeps names the blob.
    History,
}

/// A blob a document of the store names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamedBlob {
    pub document: CollaborationDocumentId,
    pub blob: BlobRef,
    pub naming: BlobNaming,
}

/// The revision the report materialises each state at, which no state it
/// reads holds.
const REPORT_REVISION: &str = "";

impl CollaborationService {
    /// Up to `limit` of the blobs the store's documents name, by entity,
    /// resource id, then blob, after the document and blob `after` names.
    /// The report reads the store and writes nothing. A page of none is
    /// refused as an invalid request.
    pub fn named_blobs(
        &self,
        after: Option<(&CollaborationDocumentId, &BlobRef)>,
        limit: usize,
    ) -> StoreResult<Vec<NamedBlob>> {
        if limit == 0 {
            return Err(StoreError::invalid_request(
                "A page of named blobs holds at least one.",
            ));
        }
        let journals = Journals {
            pending: &[],
            storage: self.storage.as_ref(),
            source: &self.source,
        };
        let after = after.map(|(document, blob)| {
            (
                document.entity.as_str(),
                document.resource_id.as_str(),
                blob,
            )
        });
        let mut plans: Vec<_> = self
            .plans
            .iter()
            .filter(|plan| {
                plan.fields
                    .iter()
                    .any(|field| field.codec == GeneratedCollaborationValueCodec::BlobRef)
            })
            .collect();
        plans.sort_by_key(|plan| plan.name);
        let mut page = Vec::new();
        for plan in plans {
            if after.is_some_and(|(entity, _, _)| plan.name < entity) {
                continue;
            }
            let mut documents = Vec::new();
            for source in self.storage.sources(plan.name)? {
                if let Some(kept) = self.storage.read(&source)? {
                    let document = copy::named(self.storage.as_ref(), &source, &kept.bytes)?;
                    documents.push((document, kept));
                }
            }
            documents.sort_by(|(a, _), (b, _)| a.resource_id.cmp(&b.resource_id));
            for (document, kept) in documents {
                let place = (plan.name, document.resource_id.as_str());
                if after.is_some_and(|(entity, resource, _)| place < (entity, resource)) {
                    continue;
                }
                for named in document_blobs(journals, plan, &document, &kept)? {
                    if after.is_some_and(|(entity, resource, blob)| {
                        (place.0, place.1, &named.blob) <= (entity, resource, blob)
                    }) {
                        continue;
                    }
                    page.push(named);
                    if page.len() == limit {
                        return Ok(page);
                    }
                }
            }
        }
        Ok(page)
    }
}

/// The blobs `document`, kept as `kept`, names, by blob.
fn document_blobs(
    journals: Journals<'_>,
    plan: &'static GeneratedCollaborationEntitySpec,
    document: &CollaborationDocumentId,
    kept: &StoredEnvelope,
) -> StoreResult<Vec<NamedBlob>> {
    let state = State::read(journals, document, Some(kept))?;
    let Some(replica) = state.replica(plan, document)? else {
        return Ok(Vec::new());
    };
    let blobs_of = |materialised: Result<Value, CollaborationReplicaError>| {
        materialised
            .and_then(|state| clerkenwell_doc::named_blobs(plan, &state))
            .map_err(|error| replica_error(document, error))
    };
    let accepted = match &state {
        State::Live(_) => blobs_of(replica.materialized_document(REPORT_REVISION))?,
        _ => BTreeSet::new(),
    };
    let mut history = BTreeSet::new();
    for node in incarnation(journals, document, state.head())? {
        if let Some(frontier) = &node.event.data.frontier_after {
            history.extend(blobs_of(
                replica.materialized_document_at(frontier, REPORT_REVISION),
            )?);
        }
    }
    let named = |blob: &BlobRef, naming| NamedBlob {
        document: document.clone(),
        blob: blob.clone(),
        naming,
    };
    let mut blobs: Vec<NamedBlob> = accepted
        .iter()
        .map(|blob| named(blob, BlobNaming::Accepted))
        .chain(
            history
                .difference(&accepted)
                .map(|blob| named(blob, BlobNaming::History)),
        )
        .collect();
    blobs.sort_by(|a, b| a.blob.cmp(&b.blob));
    Ok(blobs)
}

/// The nodes of `document`'s journal from `head` back through the incarnation
/// `head` belongs to.
fn incarnation(
    journals: Journals<'_>,
    document: &CollaborationDocumentId,
    head: Option<&HistoryNode>,
) -> StoreResult<Vec<HistoryNode>> {
    let Some(head) = head else {
        return Ok(Vec::new());
    };
    let mut nodes = vec![head.clone()];
    while let Some(previous) = journals.previous(document, nodes.last().expect("a node"))? {
        if previous.event.data.incarnation != head.event.data.incarnation {
            break;
        }
        nodes.push(previous);
    }
    Ok(nodes)
}
