//! The store's change log: one entry for each event a document's journal
//! takes, numbered in the order the store accepted them, and one for each
//! other write to an envelope: a change to a document's proposals, or the
//! removal of an envelope without a journal to record the removal in.
use super::*;
use clerkenwell_events::{ChangeCursor, StoreCursor};
use schemars::JsonSchema;
use std::collections::VecDeque;
use std::num::NonZeroUsize;

/// How many entries a watch reads at once.
const PAGE: NonZeroUsize = NonZeroUsize::new(64).unwrap();

/// One entry of a store's change log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StoreChange {
    /// The position a reader resumes from to read the entries after this one.
    pub cursor: StoreCursor,
    pub document: CollaborationDocumentId,
    /// The change, as its cursor in `document`'s history, where
    /// [`CollaborationService::change`] reads it. `None` when the entry is of
    /// a write that `document`'s journal does not record: a change to its
    /// proposals, or the removal of an envelope without a journal to record
    /// the removal in. A reader of such an entry reads `document` again.
    pub change: Option<ChangeCursor>,
}

/// An ordered reader of a store's change log. Dropping it releases its subscription.
pub struct StoreWatch {
    service: CollaborationService,
    after: StoreCursor,
    pending: VecDeque<StoreChange>,
    wake: tokio::sync::watch::Receiver<()>,
}

impl StoreWatch {
    /// The position delivered through, or the starting position before the first delivery.
    pub fn cursor(&self) -> &StoreCursor {
        &self.after
    }

    /// The next entry, once the log holds one.
    pub async fn next(&mut self) -> StoreResult<StoreChange> {
        loop {
            if let Some(change) = self.pending.pop_front() {
                self.after = change.cursor.clone();
                return Ok(change);
            }
            self.wake.borrow_and_update();
            let service = self.service.clone();
            let after = self.after.clone();
            self.pending =
                tokio::task::spawn_blocking(move || service.change_log(Some(&after), PAGE))
                    .await
                    .map_err(|error| StoreError::internal(error.to_string()))??
                    .into();
            if !self.pending.is_empty() {
                continue;
            }
            tokio::select! {
                _ = self.wake.changed() => {},
                _ = tokio::time::sleep(Duration::from_secs(1)) => {},
            }
        }
    }
}

impl CollaborationService {
    /// The entries of the store's change log after `after`, oldest first, and
    /// at most `limit` of them. Without a cursor, reads from the first entry.
    /// A cursor past the log's last entry is refused: no reader of this log
    /// was given it.
    pub fn change_log(
        &self,
        after: Option<&StoreCursor>,
        limit: NonZeroUsize,
    ) -> StoreResult<Vec<StoreChange>> {
        let after = self.log_sequence(after)?;
        let logged = self.storage.change_log(after, limit.get())?;
        if logged.is_empty() && after > 0 && self.storage.change_log(after - 1, 1)?.is_empty() {
            return Err(
                StoreError::not_found("The change log holds no entry at this cursor.")
                    .with_data(serde_json::json!({"code": "change_log_unavailable"})),
            );
        }
        Ok(logged
            .into_iter()
            .map(|entry| StoreChange {
                cursor: self.log_cursor(entry.sequence),
                change: entry.position.map(|position| ChangeCursor {
                    store: self.source.to_string(),
                    entity: entry.document.entity.clone(),
                    resource_id: entry.document.resource_id.clone(),
                    incarnation: position.incarnation,
                    generation: position.generation,
                }),
                document: entry.document,
            })
            .collect())
    }

    /// Replays the store's change log after `after`, then follows the
    /// entries appended to it. Without a cursor, replays from the first
    /// entry.
    pub fn watch_store(&self, after: Option<&StoreCursor>) -> StoreResult<StoreWatch> {
        let wake = self.journal_wake.subscribe();
        let after = self.log_cursor(self.log_sequence(after)?);
        Ok(StoreWatch {
            pending: self.change_log(Some(&after), PAGE)?.into(),
            service: self.clone(),
            after,
            wake,
        })
    }

    /// The sequence of the change log's last entry, or 0 while the log holds
    /// none.
    pub(crate) fn log_end(&self) -> StoreResult<u64> {
        let followed =
            |sequence| Ok::<_, StoreError>(!self.storage.change_log(sequence, 1)?.is_empty());
        // An entry follows every sequence before `low`, and none follows
        // `high`.
        let (mut low, mut high) = (0, 1u64);
        while followed(high)? {
            low = high + 1;
            high = high.saturating_mul(2);
        }
        while low < high {
            let middle = low + (high - low) / 2;
            if followed(middle)? {
                low = middle + 1;
            } else {
                high = middle;
            }
        }
        Ok(low)
    }

    /// The cursor of this store at `sequence` of its change log, as a copy
    /// that reached that entry returns it.
    pub(crate) fn log_cursor(&self, sequence: u64) -> StoreCursor {
        StoreCursor {
            store: self.source.to_string(),
            sequence,
        }
    }

    /// The sequence `after` resumes from, refused when it names another store.
    fn log_sequence(&self, after: Option<&StoreCursor>) -> StoreResult<u64> {
        match after {
            Some(after) if after.store != self.source.as_ref() => Err(StoreError::invalid_request(
                "Store cursor names another store.",
            )),
            after => Ok(after.map_or(0, |after| after.sequence)),
        }
    }
}
