//! Whether a storage holds each of its documents whole: an envelope or a
//! tombstone the store reads, and every journal block it reaches.
use super::*;
use history::{BlockFault, HistoryNode, Journals};

/// A journal block, by the digest and the sequence a link gives it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct JournalBlock {
    /// The SHA-256 the link names the block by, in lowercase hex.
    pub digest: String,
    /// The block's place in its document's journal, which starts at 1.
    pub sequence: u64,
}

/// Why a stored document is not whole.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DocumentFault {
    /// The storage failed to read the document's envelope.
    EnvelopeUnreadable,
    /// The stored bytes are no envelope or tombstone of the document that
    /// the store reads.
    EnvelopeCorrupt,
    /// The storage does not hold a block the document's journal names.
    BlockMissing(JournalBlock),
    /// The storage failed to read a block the document's journal names.
    BlockUnreadable(JournalBlock),
    /// The storage holds other bytes than the block the document's journal
    /// names.
    BlockCorrupt(JournalBlock),
}

impl DocumentFault {
    /// The failure code an inspection reports for the fault.
    pub(super) fn inspection_code(&self) -> &'static str {
        match self {
            Self::EnvelopeUnreadable | Self::BlockUnreadable(_) => "collaboration_state_unreadable",
            Self::EnvelopeCorrupt | Self::BlockCorrupt(_) => "collaboration_state_corrupt",
            Self::BlockMissing(_) => "collaboration_history_missing",
        }
    }
}

/// A stored document that is not whole.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UnsoundDocument {
    pub entity: String,
    /// The document's resource id, or `storage:` and a digest of the place
    /// its bytes are kept at when the bytes do not name it.
    pub resource_id: String,
    pub fault: DocumentFault,
}

/// The name an inspection gives a document whose bytes, kept at `source`, do
/// not name it.
pub(super) fn unnamed(source: &str) -> String {
    format!("storage:{}", &sha256_hex(source.as_bytes())[..16])
}

impl Journals<'_> {
    /// Checks `envelope` is `doc`'s and whole, with a journal head that
    /// agrees with the state it holds, and returns, for each peer its
    /// checkpoint holds operations of, the counter after its last one.
    pub(super) fn validate_envelope(
        self,
        doc: &CollaborationDocumentId,
        envelope: &DurableCollaborationEnvelope,
    ) -> StoreResult<BTreeMap<u64, u64>> {
        if let Some(head) = &envelope.history {
            let accepted = Some((envelope.incarnation.as_str(), envelope.generation));
            self.validate_live_head(doc, head, accepted)?;
        }
        validate_checkpoint(doc, envelope)
    }

    /// The fault in `doc`'s journal under `head`, which
    /// [`Self::validate_node`] accepts.
    pub(super) fn journal_fault(
        self,
        doc: &CollaborationDocumentId,
        head: &HistoryNode,
    ) -> Option<DocumentFault> {
        let (digest, sequence, fault) = self.whole(doc, head).err()?;
        let block = JournalBlock {
            digest: digest.iter().map(|byte| format!("{byte:02x}")).collect(),
            sequence,
        };
        Some(match fault {
            BlockFault::Missing => DocumentFault::BlockMissing(block),
            BlockFault::Unreadable(_) => DocumentFault::BlockUnreadable(block),
            BlockFault::Corrupt(_) => DocumentFault::BlockCorrupt(block),
        })
    }

    /// The fault in `envelope`, the stored envelope of `doc`, and in the
    /// journal it holds.
    pub(super) fn envelope_fault(
        self,
        doc: &CollaborationDocumentId,
        envelope: &DurableCollaborationEnvelope,
    ) -> Option<DocumentFault> {
        if self.validate_envelope(doc, envelope).is_err() {
            return Some(DocumentFault::EnvelopeCorrupt);
        }
        self.journal_fault(doc, envelope.history.as_ref()?)
    }

    /// The document that `bytes`, kept at `source`, are the envelope or the
    /// tombstone of, and the fault in them and in the journal they hold.
    /// `None` for the document when the bytes do not name one kept at
    /// `source`.
    fn stored_fault(
        self,
        source: &str,
        bytes: &[u8],
    ) -> (Option<CollaborationDocumentId>, Option<DocumentFault>) {
        let corrupt = Some(DocumentFault::EnvelopeCorrupt);
        let Some((doc, _)) = history::identify(bytes) else {
            return (None, corrupt);
        };
        if self.storage.source(&doc) != source {
            return (None, corrupt);
        }
        let fault = match self.deleted(source, bytes) {
            Ok(Some((head, _))) => self.journal_fault(&doc, &head),
            Ok(None) => match decode_envelope(bytes) {
                Ok(envelope) => self.envelope_fault(&doc, &envelope),
                Err(_) => corrupt,
            },
            Err(_) => corrupt,
        };
        (Some(doc), fault)
    }

    /// Each document the storage holds that is not whole, in order of entity
    /// and then of the place its bytes are kept at.
    pub(super) fn unsound(self) -> StoreResult<Vec<UnsoundDocument>> {
        let mut unsound = Vec::new();
        for entity in self.storage.entities()? {
            for source in self.storage.sources(&entity)? {
                let (doc, fault) = match self.storage.read(&source) {
                    Ok(Some(stored)) => self.stored_fault(&source, &stored.bytes),
                    Ok(None) => continue,
                    Err(_) => (None, Some(DocumentFault::EnvelopeUnreadable)),
                };
                if let Some(fault) = fault {
                    unsound.push(UnsoundDocument {
                        entity: entity.clone(),
                        resource_id: doc.map_or_else(|| unnamed(&source), |doc| doc.resource_id),
                        fault,
                    });
                }
            }
        }
        Ok(unsound)
    }
}

impl CollaborationService {
    /// Each document the store's storage holds that is not whole: one whose
    /// envelope or tombstone the store does not read, or whose journal names
    /// a block the storage does not hold, fails to read, or holds other
    /// bytes for. The check reads every envelope and tombstone of every
    /// entity the storage keeps, and every block each journal reaches, and
    /// writes nothing. A storage of whole documents gives an empty list.
    ///
    /// [`Self::digest_of_storage`] covers the envelopes alone: two storages
    /// of one digest can differ in the blocks they hold.
    pub fn verify_storage(&self) -> StoreResult<Vec<UnsoundDocument>> {
        self.journals().unsound()
    }
}
