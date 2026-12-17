//! Copyright (c) Scott A Dixon
//!
//! What a log store holds as one value, which of its documents cannot be read, and a copy of its
//! documents in another log store.
//!
//! A document's digest covers its format, head, next position and records, and neither its
//! revision nor its incarnation, which a store chooses. Two stores report one digest exactly
//! when they hold the same documents, whatever keeps them.

use crate::fault::LogFault;
use crate::reason_codes;
use crate::store::LogStore;
use crate::types::{Listed, LogImage, Position, Revision, StoredHead, StoredRecord, WriteId};
use clerkenwell_fs_kernel::hashing::Sha256Stream;
use clerkenwell_fs_kernel::leases::{LeaseHolder, Leases};
use clerkenwell_fs_kernel::{DocumentId, KernelError, KernelResult};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// How many documents or records a read takes at once.
const PAGE: usize = 256;

/// A log document a store holds and cannot read, with why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnreadableLog {
    pub document: DocumentId,
    pub fault: LogFault,
}

/// The revision each document of a store was at when a copy took it. A copy given the cursor
/// of the copy before it reads only the documents that are at another revision since.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct LogCursor {
    taken: Vec<Taken>,
}

/// One document a copy took, and the revision it was at.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Taken {
    entity: String,
    resource: String,
    revision: Revision,
}

impl LogCursor {
    fn of(taken: BTreeMap<DocumentId, Revision>) -> Self {
        Self {
            taken: taken
                .into_iter()
                .map(|(document, revision)| Taken {
                    entity: document.entity().to_owned(),
                    resource: document.resource().to_owned(),
                    revision,
                })
                .collect(),
        }
    }

    fn revisions(&self) -> BTreeMap<DocumentId, Revision> {
        self.taken
            .iter()
            .map(|taken| {
                (
                    DocumentId::new(&taken.entity, &taken.resource),
                    taken.revision.clone(),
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
    'document: loop {
        let Some(head) = store.head(document)? else {
            return Ok(None);
        };
        let mut records = Vec::new();
        let mut from = Position::FIRST;
        loop {
            let page = match store.records(document, &head.revision, from, PAGE) {
                Ok(page) => page,
                Err(error) if error.reason_code() == Some(reason_codes::LOG_STALE) => {
                    continue 'document
                }
                Err(error) => return Err(error),
            };
            let last = page.last().map(|record| record.position);
            let full = page.len() == PAGE;
            records.extend(page);
            match last {
                Some(last) if full => from = last.next()?,
                _ => return Ok(Some(Whole { head, records })),
            }
        }
    }
}

/// Every document `store` lists, by entity and then resource.
fn listing(store: &dyn LogStore) -> KernelResult<Vec<Listed>> {
    let mut listed = Vec::new();
    for entity in store.entities()? {
        let mut after: Option<String> = None;
        loop {
            let page = store.list(&entity, after.as_deref(), PAGE)?;
            let full = page.len() == PAGE;
            after = page.last().map(|last| last.document.resource().to_owned());
            listed.extend(page);
            if !full {
                break;
            }
        }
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

    /// Brings `target` to the log documents this store holds, and returns the revision each
    /// document of this store was at when the copy took it.
    ///
    /// Given the cursor an earlier copy into `target` returned, the copy reads the documents
    /// that are at another revision since, and removes from `target` each document this store
    /// held then and holds no longer. Given none, it reads every document, and removes from
    /// `target` each document this store does not hold.
    ///
    /// A document is written to `target` whole: its format, head and records with their
    /// positions, authors and times, and its next position. A document `target` already
    /// holds as this store does is left unwritten. The copy writes each document under a lease
    /// `leases` grants `holder`, and gives the lease back. `leases` are the leases that fence
    /// `target`'s writes. A document another holder holds is refused with `log_held`.
    /// A document either store cannot read is refused with its fault. A copy that fails is run
    /// again with the cursor it was given. `target` has no other writer while the copy runs.
    pub fn copy_to(
        &self,
        target: &dyn LogStore,
        leases: &dyn Leases,
        holder: &LeaseHolder,
        after: Option<&LogCursor>,
    ) -> KernelResult<LogCursor> {
        let held = revisions(self)?;
        let mut taken = after.map(LogCursor::revisions).unwrap_or_default();
        let mut changed: Vec<DocumentId> = held
            .iter()
            .filter(|(document, revision)| taken.get(document) != Some(revision))
            .map(|(document, _)| document.clone())
            .collect();
        let removed = match after {
            Some(_) => taken.keys().cloned().collect(),
            None => revisions(target)?.into_keys().collect::<Vec<_>>(),
        };
        changed.extend(
            removed
                .into_iter()
                .filter(|document| !held.contains_key(document)),
        );
        for document in changed {
            match copy_document(self, target, leases, holder, &document)? {
                Some(revision) => taken.insert(document, revision),
                None => taken.remove(&document),
            };
        }
        Ok(LogCursor::of(taken))
    }
}

/// Brings `document` in `target` to what `source` holds for it, and returns the revision
/// `source` held it at, or `None` when `source` holds none.
fn copy_document(
    source: &dyn LogStore,
    target: &dyn LogStore,
    leases: &dyn Leases,
    holder: &LeaseHolder,
    document: &DocumentId,
) -> KernelResult<Option<Revision>> {
    let from = whole(source, document)?;
    let to = whole(target, document)?;
    let digest = from.as_ref().map(Whole::digest);
    if digest == to.as_ref().map(Whole::digest) {
        return Ok(from.map(|from| from.head.revision));
    }
    let lease = leases.acquire(document, holder)?.ok_or_else(|| {
        KernelError::conflict(format!(
            "Another holder holds the log document {document}, so it is not copied."
        ))
        .with_reason(reason_codes::LOG_HELD)
    })?;
    let written: KernelResult<()> = (|| {
        let image = from
            .as_ref()
            .zip(digest.as_ref())
            .map(|(from, digest)| from.image(WriteId::new(format!("copy {digest}"))));
        match (image, &to) {
            (None, None) => {}
            (Some(image), None) => {
                target.create(&lease, &image)?;
            }
            // A replacement keeps a next position beyond the image's, so a document that
            // is ahead of the image is removed and created.
            (Some(image), Some(to)) if to.head.next <= image.next => {
                target.replace(&lease, &to.head.revision, &image)?;
            }
            (image, Some(to)) => {
                let id = WriteId::new(format!("copy over {}", to.head.revision));
                target.remove(&lease, &to.head.revision, &id)?;
                if let Some(image) = image {
                    target.create(&lease, &image)?;
                }
            }
        }
        Ok(())
    })();
    let released = leases.release(&lease);
    written.and(released)?;
    Ok(from.map(|from| from.head.revision))
}
