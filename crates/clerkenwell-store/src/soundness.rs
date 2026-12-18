//! Whether a document's stored envelope or tombstone is whole: one the store
//! reads, with every journal block it reaches.
use super::*;
use history::{BlockFault, HistoryNode, Journals};

/// Why a stored document is not whole.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DocumentFault {
    /// The stored bytes are no envelope or tombstone of the document that
    /// the store reads.
    EnvelopeCorrupt,
    /// The storage does not hold a block the document's journal names.
    BlockMissing,
    /// The storage failed to read a block the document's journal names.
    BlockUnreadable,
    /// The storage holds other bytes than the block the document's journal
    /// names.
    BlockCorrupt,
}

impl DocumentFault {
    /// The failure code an inspection reports for the fault.
    pub(super) fn inspection_code(self) -> &'static str {
        match self {
            Self::BlockUnreadable => "collaboration_state_unreadable",
            Self::EnvelopeCorrupt | Self::BlockCorrupt => "collaboration_state_corrupt",
            Self::BlockMissing => "collaboration_history_missing",
        }
    }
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
        let (_, _, fault) = self.whole(doc, head).err()?;
        Some(match fault {
            BlockFault::Missing => DocumentFault::BlockMissing,
            BlockFault::Unreadable(_) => DocumentFault::BlockUnreadable,
            BlockFault::Corrupt(_) => DocumentFault::BlockCorrupt,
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
}
