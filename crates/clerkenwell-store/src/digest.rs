//! The digest of a store's state: one value that two stores report exactly
//! when they hold the same envelopes.
use super::*;
use clerkenwell_events::StoreCursor;
use schemars::JsonSchema;
use std::collections::HashSet;

/// How many entries of the change log a service reads at once to bring the
/// digest it keeps up to the log.
const PAGE: usize = 256;

/// The digest of a store's state at a position in its change log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StoreDigest {
    /// The digest, as [`CollaborationService::digest_of_storage`] computes
    /// it.
    pub digest: String,
    /// The position whose state the digest is of.
    pub cursor: StoreCursor,
}

/// The digest of each envelope a store holds, by the entity and resource id
/// of the envelope's document.
type Envelopes = BTreeMap<(String, String), [u8; 32]>;

/// What a service keeps to report its store's digest without reading every
/// envelope: the digest of each envelope, as of a position in the change
/// log.
#[derive(Debug)]
pub(super) struct KeptDigests {
    reached: u64,
    envelopes: Envelopes,
}

/// The digest of a store that holds `envelopes`.
fn combined(envelopes: &Envelopes) -> String {
    let mut listed = Vec::new();
    for ((entity, resource_id), digest) in envelopes {
        for name in [entity, resource_id] {
            listed.extend((name.len() as u64).to_le_bytes());
            listed.extend(name.as_bytes());
        }
        listed.extend(digest);
    }
    sha256_hex(&listed)
}

impl CollaborationService {
    /// The digest of the store's state and the position in the change log
    /// that state is at. The service keeps the digest of each envelope and
    /// reads again only the documents the change log names since it last
    /// reported: its first report reads every envelope. An envelope that
    /// does not name its document is refused, as
    /// [`Self::digest_of_storage`] refuses it.
    pub fn digest(&self) -> StoreResult<StoreDigest> {
        let mut kept = self
            .digests
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let kept = match &mut *kept {
            Some(kept) => kept,
            none => {
                // Read before the envelopes are, so the service then reads
                // again every document changed while it read them.
                let reached = self.log_end()?;
                none.insert(KeptDigests {
                    reached,
                    envelopes: envelope_digests(self.storage.as_ref(), self.plans)?,
                })
            }
        };
        // An envelope is read after the entry that names it, so once a read
        // of the log finds no later entry, each digest kept is of the
        // envelope the store held at the last entry read.
        loop {
            let page = self.storage.change_log(kept.reached, PAGE)?;
            let Some(last) = page.last() else {
                break;
            };
            let mut read = HashSet::new();
            for entry in &page {
                let document = &entry.document;
                if !read.insert(document) {
                    continue;
                }
                let key = (document.entity.clone(), document.resource_id.clone());
                let source = self.storage.source(document);
                match self.storage.read(&source)? {
                    Some(stored) => {
                        copy::named(self.storage.as_ref(), &source, &stored.bytes)?;
                        kept.envelopes
                            .insert(key, Sha256::digest(&stored.bytes).into())
                    }
                    None => kept.envelopes.remove(&key),
                };
            }
            kept.reached = last.sequence;
        }
        Ok(StoreDigest {
            digest: combined(&kept.envelopes),
            cursor: self.log_cursor(kept.reached),
        })
    }

    /// The digest of the store's state, computed from every envelope its
    /// storage holds and from nothing the service keeps. An envelope that
    /// does not name its document is refused.
    ///
    /// The digest is the SHA-256, in lowercase hex, of a list of the store's
    /// documents in order of entity and then resource id, as bytes. A
    /// document's part of the list is its entity, its resource id and the
    /// SHA-256 of its stored envelope, each name after its length in bytes as
    /// a little-endian `u64`. An envelope names its journal by digest, so
    /// the digest covers every document's accepted state, journal and
    /// proposals. Two stores report the same digest exactly when they hold
    /// the same envelopes, whatever storage keeps them.
    pub fn digest_of_storage(&self) -> StoreResult<String> {
        of_storage(self.storage.as_ref(), self.plans)
    }
}

/// The digest of the state `storage` holds of documents of `plans`, as
/// [`CollaborationService::digest_of_storage`] computes it.
pub(super) fn of_storage(
    storage: &dyn CollaborationStoragePort,
    plans: &[GeneratedCollaborationEntitySpec],
) -> StoreResult<String> {
    Ok(combined(&envelope_digests(storage, plans)?))
}

/// The digest of each envelope `storage` holds of documents of `plans`.
fn envelope_digests(
    storage: &dyn CollaborationStoragePort,
    plans: &[GeneratedCollaborationEntitySpec],
) -> StoreResult<Envelopes> {
    let mut envelopes = Envelopes::new();
    for plan in plans {
        for source in storage.sources(plan.name)? {
            if let Some(stored) = storage.read(&source)? {
                let document = copy::named(storage, &source, &stored.bytes)?;
                envelopes.insert(
                    (document.entity, document.resource_id),
                    Sha256::digest(&stored.bytes).into(),
                );
            }
        }
    }
    Ok(envelopes)
}
