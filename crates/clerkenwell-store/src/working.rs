//! The storage a store is edited in on one machine, while a copy of the
//! store is kept in portable files.
use super::*;

/// The storage a store is edited in, which keeps beside the store's envelopes
/// an identity of its own and one record a portable workspace writes.
pub trait WorkingStorage: CollaborationStoragePort {
    /// The identity of this storage, which it was given when it was made and
    /// keeps for as long as it exists. No two storages have the same
    /// identity.
    fn identity(&self) -> StoreResult<String>;

    /// The record, or `None` when none was ever kept.
    fn record(&self) -> StoreResult<Option<Vec<u8>>>;

    /// Keeps `bytes` as the record when the record is `expected`, and returns
    /// whether it kept them. A record that is not `expected` is left as it
    /// is.
    fn compare_and_record(&self, expected: Option<&[u8]>, bytes: &[u8]) -> StoreResult<bool>;

    /// A working storage that holds nothing, kept apart from this one, in
    /// which a replacement of what this storage holds is built. Each call
    /// discards what the replacement given before it held.
    fn replacement(&self) -> StoreResult<Box<dyn WorkingStorage>>;

    /// Replaces this storage's envelopes, journal blocks and change log with
    /// those of the replacement [`Self::replacement`] last gave, and its
    /// record with `record`, in one step, when the record is `expected` and
    /// the last entry of this storage's change log has the sequence
    /// `log_end`, which is 0 for a change log without an entry. Returns
    /// whether it replaced them: a record that is not `expected`, or a
    /// change log that ends elsewhere, leaves this storage as it is. A
    /// version this storage gave an envelope before the adoption keeps no
    /// write of an adopted envelope that holds other bytes. This storage
    /// keeps its identity, its evidence and its audit, and the replacement
    /// is discarded.
    fn adopt(&self, expected: Option<&[u8]>, log_end: u64, record: &[u8]) -> StoreResult<bool>;
}
