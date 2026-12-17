//! Copyright (c) Scott A Dixon
//!
//! What a log store holds as one value, which of its documents cannot be read, and a copy of its
//! documents in another log store.
//!
//! A document's digest covers its format, head, next position and records, and neither its
//! revision nor its incarnation, which a store chooses. Two stores report one digest exactly
//! when they hold the same documents, whatever keeps them.

use crate::blobs::{BlobStore, BrokenBlob};
use crate::fault::LogFault;
use crate::reason_codes;
use crate::store::LogStore;
use crate::types::{
    BlobRef, Listed, LogImage, Position, Revision, StoredHead, StoredRecord, WriteId,
};
use clerkenwell_fs_kernel::hashing::Sha256Stream;
use clerkenwell_fs_kernel::leases::{LeaseHolder, Leases};
use clerkenwell_fs_kernel::{DocumentId, KernelError, KernelResult};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// A log document a store holds and cannot read, with why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnreadableLog {
    pub document: DocumentId,
    pub fault: LogFault,
}

/// What a copy left: for each document, the revision the store held it at and the revision the
/// copy's target then held it at. A copy given the cursor of the copy before it into the same
/// target reads only the documents either store holds at another revision since.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct LogCursor {
    taken: Vec<Taken>,
}

/// One document a copy took: the revision the store held it at, and the revision the target
/// held the copy at.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Taken {
    entity: String,
    resource: String,
    revision: Revision,
    copy: Revision,
}

/// The revision a store holds a document at, and the revision a target holds its copy at.
type Pair = (Revision, Revision);

/// Which of a store and its copy changed a document since a copy between them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogChanged {
    /// The store changed the document, and the copy holds it as the cursor names.
    Store,
    /// The copy changed the document, and the store holds it as the cursor names.
    Copy,
    /// Each changed the document, or the comparison was given no cursor that names it.
    Both,
}

/// A document a store and its copy hold differently, and which of them changed it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DifferingLog {
    pub document: DocumentId,
    pub changed: LogChanged,
}

impl LogCursor {
    /// This cursor as the cursor of a copy the other way: from the copy's target into the
    /// store.
    #[must_use]
    pub fn reversed(&self) -> Self {
        Self {
            taken: self
                .taken
                .iter()
                .cloned()
                .map(|taken| Taken {
                    revision: taken.copy,
                    copy: taken.revision,
                    ..taken
                })
                .collect(),
        }
    }

    fn of(taken: BTreeMap<DocumentId, Pair>) -> Self {
        Self {
            taken: taken
                .into_iter()
                .map(|(document, (revision, copy))| Taken {
                    entity: document.entity().to_owned(),
                    resource: document.resource().to_owned(),
                    revision,
                    copy,
                })
                .collect(),
        }
    }

    fn pairs(&self) -> BTreeMap<DocumentId, Pair> {
        self.taken
            .iter()
            .map(|taken| {
                (
                    DocumentId::new(&taken.entity, &taken.resource),
                    (taken.revision.clone(), taken.copy.clone()),
                )
            })
            .collect()
    }
}

/// A document read whole at one revision.
struct Whole {
    head: StoredHead,
    records: Vec<StoredRecord>,
}

impl Whole {
    /// The digest of what the document holds.
    fn digest(&self) -> String {
        let mut hash = Sha256Stream::new();
        hash.update(&self.head.format.to_le_bytes());
        hash.update(&self.head.next.get().to_le_bytes());
        part(&mut hash, &canonical(&self.head.head));
        for record in &self.records {
            let record = serde_json::to_value(record).expect("a record serialises");
            part(&mut hash, &canonical(&record));
        }
        hash.finish()
    }

    fn image(&self, id: WriteId) -> LogImage {
        LogImage {
            id,
            format: self.head.format,
            head: self.head.head.clone(),
            records: self.records.clone(),
            next: self.head.next,
        }
    }
}

/// Adds `bytes` to `hash` after their length in bytes as a little-endian `u64`.
fn part(hash: &mut Sha256Stream, bytes: &[u8]) {
    hash.update(&(bytes.len() as u64).to_le_bytes());
    hash.update(bytes);
}

/// `value` as JSON without white space, the members of each object in order of their names.
fn canonical(value: &Value) -> Vec<u8> {
    fn write(value: &Value, bytes: &mut Vec<u8>) {
        match value {
            Value::Array(items) => {
                bytes.push(b'[');
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        bytes.push(b',');
                    }
                    write(item, bytes);
                }
                bytes.push(b']');
            }
            Value::Object(members) => {
                let mut members: Vec<_> = members.iter().collect();
                members.sort_by(|left, right| left.0.cmp(right.0));
                bytes.push(b'{');
                for (index, (name, member)) in members.into_iter().enumerate() {
                    if index > 0 {
                        bytes.push(b',');
                    }
                    bytes.extend(serde_json::to_vec(name).expect("a name serialises"));
                    bytes.push(b':');
                    write(member, bytes);
                }
                bytes.push(b'}');
            }
            scalar => bytes.extend(serde_json::to_vec(scalar).expect("a scalar serialises")),
        }
    }
    let mut bytes = Vec::new();
    write(value, &mut bytes);
    bytes
}

/// `document` as `store` holds it at one revision, or `None` when the store holds none. A
/// document that moves on between the read of its head and of its records is read again.
fn whole(store: &dyn LogStore, document: &DocumentId) -> KernelResult<Option<Whole>> {
    loop {
        let Some(head) = store.head(document)? else {
            return Ok(None);
        };
        match store.records(document, &head.revision, Position::FIRST, usize::MAX) {
            Ok(records) => return Ok(Some(Whole { head, records })),
            Err(error) if error.reason_code() == Some(reason_codes::LOG_STALE) => {}
            Err(error) => return Err(error),
        }
    }
}

/// Every document `store` lists, by entity and then resource.
fn listing(store: &dyn LogStore) -> KernelResult<Vec<Listed>> {
    let mut listed = Vec::new();
    for entity in store.entities()? {
        listed.extend(store.list(&entity, None, usize::MAX)?);
    }
    Ok(listed)
}

/// The revision of each document `store` lists. A document the store cannot read is refused
/// with its fault.
fn revisions(store: &dyn LogStore) -> KernelResult<BTreeMap<DocumentId, Revision>> {
    listing(store)?
        .into_iter()
        .map(|listed| match listed.state {
            Ok(revision) => Ok((listed.document, revision)),
            Err(fault) => Err(fault.error(&listed.document)),
        })
        .collect()
}

impl dyn LogStore + '_ {
    /// The digest of the log documents the store holds. A document the store cannot read is
    /// refused with its fault.
    ///
    /// The digest is the SHA-256, in lowercase hex, of a list of the store's documents in order
    /// of entity and then resource. A document's part of the list is its entity, its resource
    /// and the SHA-256 of what it holds, in lowercase hex, each after its length in bytes as a
    /// little-endian `u64`. What a document holds is hashed as its format as a little-endian
    /// `u32`, its next position as a little-endian `u64`, its head, and each record in order.
    /// The head and each record are JSON without white space, the members of each object in
    /// order of their names, each after its length in bytes as a little-endian `u64`. Two
    /// stores report the same digest exactly when they hold the same documents, whatever
    /// keeps them.
    pub fn digest(&self) -> KernelResult<String> {
        let mut hash = Sha256Stream::new();
        for (document, _) in revisions(self)? {
            let Some(held) = whole(self, &document)? else {
                continue;
            };
            part(&mut hash, document.entity().as_bytes());
            part(&mut hash, document.resource().as_bytes());
            part(&mut hash, held.digest().as_bytes());
        }
        Ok(hash.finish())
    }

    /// Each document the store holds and cannot read, by entity and then resource. Every
    /// document is read whole.
    pub fn unreadable(&self) -> KernelResult<Vec<UnreadableLog>> {
        let mut unreadable = Vec::new();
        for listed in listing(self)? {
            let fault = match listed.state {
                Err(fault) => fault,
                Ok(_) => match whole(self, &listed.document) {
                    Ok(_) => continue,
                    Err(error) => LogFault::of(&error).ok_or(error)?,
                },
            };
            unreadable.push(UnreadableLog {
                document: listed.document,
                fault,
            });
        }
        Ok(unreadable)
    }

    /// Each blob a record of the store's documents names that `blobs` lacks or holds with other
    /// bytes than its name promises, by document and then in the order the records name them.
    /// A blob several records of a document name is checked once. A document the store cannot
    /// read is refused with its fault.
    pub fn blob_faults(&self, blobs: &dyn BlobStore) -> KernelResult<Vec<BrokenBlob>> {
        let mut faults = Vec::new();
        for document in revisions(self)?.into_keys() {
            let Some(held) = whole(self, &document)? else {
                continue;
            };
            let mut named: Vec<BlobRef> = Vec::new();
            for blob in held.records.iter().flat_map(|record| &record.blobs) {
                if !named.contains(blob) {
                    named.push(blob.clone());
                }
            }
            for fault in blobs.check(&document, &named)? {
                faults.push(BrokenBlob {
                    document: document.clone(),
                    fault,
                });
            }
        }
        Ok(faults)
    }

    /// Each document this store and `copy` hold differently, by entity and then resource, and
    /// which of them changed it since the copy `after` is the cursor of. A document is held
    /// differently when one store lacks it or the two hold other content for it, whatever
    /// revisions they hold it at.
    ///
    /// A store changed a document when it holds the document at another revision than
    /// `after` names for it, holds a document `after` does not name, or lacks one `after`
    /// names. A document neither store changed by that rule, and every document when `after`
    /// is `None`, is reported as changed by both. A document either store cannot read is
    /// refused with its fault.
    pub fn compare(
        &self,
        copy: &dyn LogStore,
        after: Option<&LogCursor>,
    ) -> KernelResult<Vec<DifferingLog>> {
        let held = revisions(self)?;
        let kept = revisions(copy)?;
        let pairs = after.map(LogCursor::pairs).unwrap_or_default();
        let documents: std::collections::BTreeSet<&DocumentId> =
            held.keys().chain(kept.keys()).collect();
        let mut differing = Vec::new();
        for document in documents {
            let ours = whole(self, document)?.as_ref().map(Whole::digest);
            let theirs = whole(copy, document)?.as_ref().map(Whole::digest);
            if ours == theirs {
                continue;
            }
            let named = pairs.get(document);
            let store_changed = held.get(document) != named.map(|pair| &pair.0);
            let copy_changed = kept.get(document) != named.map(|pair| &pair.1);
            differing.push(DifferingLog {
                document: document.clone(),
                changed: match (after, store_changed, copy_changed) {
                    (Some(_), true, false) => LogChanged::Store,
                    (Some(_), false, true) => LogChanged::Copy,
                    _ => LogChanged::Both,
                },
            });
        }
        Ok(differing)
    }

    /// Whether the store holds each document at the revision `cursor` names for the store,
    /// and no document `cursor` does not name. A document the store cannot read is refused
    /// with its fault.
    pub fn stands_at(&self, cursor: &LogCursor) -> KernelResult<bool> {
        let named: BTreeMap<DocumentId, Revision> = cursor
            .pairs()
            .into_iter()
            .map(|(document, pair)| (document, pair.0))
            .collect();
        Ok(revisions(self)? == named)
    }

    /// Brings `target` to the log documents this store holds, and returns what the copy left.
    ///
    /// The copy reads each document that this store or `target` holds at a revision other than
    /// the one `after` names for it, and removes from `target` each document this store does
    /// not hold. Given no cursor, it reads every document. `after` is the cursor of the copy
    /// before this one into `target`, or of an earlier one when a copy since has failed: a
    /// document a failed copy wrote, or that anything else changed in `target`, is at
    /// another revision there, and is read again.
    ///
    /// A document is written to `target` whole: its format, head and records with their
    /// positions, authors and times, and its next position. A document `target` already
    /// holds as this store does is left unwritten and settled, so what a failed write left
    /// there is durable when the copy returns. The copy writes each document under a lease
    /// `leases` grants `holder`, and gives the lease back. `leases` are the leases that fence
    /// `target`'s writes. A document another holder holds is refused with `log_held`.
    /// A document either store cannot read is refused with its fault. `target` has no other
    /// writer while the copy runs.
    pub fn copy_to(
        &self,
        target: &dyn LogStore,
        leases: &dyn Leases,
        holder: &LeaseHolder,
        after: Option<&LogCursor>,
    ) -> KernelResult<LogCursor> {
        let held = revisions(self)?;
        let kept = revisions(target)?;
        let mut taken = after.map(LogCursor::pairs).unwrap_or_default();
        taken.retain(|document, _| held.contains_key(document));
        let changed: Vec<DocumentId> = held
            .iter()
            .filter(
                |(document, revision)| match (taken.get(*document), kept.get(*document)) {
                    (Some((left, copy)), Some(kept)) => left != *revision || copy != kept,
                    _ => true,
                },
            )
            .map(|(document, _)| document)
            .chain(kept.keys().filter(|document| !held.contains_key(document)))
            .cloned()
            .collect();
        for document in changed {
            match copy_document(self, target, leases, holder, &document)? {
                Some(pair) => taken.insert(document, pair),
                None => taken.remove(&document),
            };
        }
        Ok(LogCursor::of(taken))
    }
}

/// Brings `document` in `target` to what `source` holds for it, and returns the revision
/// each holds it at, or `None` when `source` holds none.
fn copy_document(
    source: &dyn LogStore,
    target: &dyn LogStore,
    leases: &dyn Leases,
    holder: &LeaseHolder,
    document: &DocumentId,
) -> KernelResult<Option<Pair>> {
    let from = whole(source, document)?;
    let to = whole(target, document)?;
    let digest = from.as_ref().map(Whole::digest);
    if digest == to.as_ref().map(Whole::digest) {
        target.settle(document)?;
        return Ok(from
            .zip(to)
            .map(|(from, to)| (from.head.revision, to.head.revision)));
    }
    let lease = leases.acquire(document, holder)?.ok_or_else(|| {
        KernelError::conflict(format!(
            "Another holder holds the log document {document}, so it is not copied."
        ))
        .with_reason(reason_codes::LOG_HELD)
    })?;
    let written: KernelResult<Option<Revision>> = (|| {
        let image = from
            .as_ref()
            .zip(digest.as_ref())
            .map(|(from, digest)| from.image(WriteId::new(format!("copy {digest}"))));
        Ok(match (image, &to) {
            (None, None) => None,
            (Some(image), None) => Some(target.create(&lease, &image)?),
            // A replacement keeps a next position beyond the image's, so a document that
            // is ahead of the image is removed and created.
            (Some(image), Some(to)) if to.head.next <= image.next => {
                Some(target.replace(&lease, &to.head.revision, &image)?)
            }
            (image, Some(to)) => {
                let id = WriteId::new(format!("copy over {}", to.head.revision));
                target.remove(&lease, &to.head.revision, &id)?;
                match image {
                    Some(image) => Some(target.create(&lease, &image)?),
                    None => None,
                }
            }
        })
    })();
    let released = leases.release(&lease);
    let copy = written?;
    released?;
    Ok(from.map(|from| from.head.revision).zip(copy))
}
