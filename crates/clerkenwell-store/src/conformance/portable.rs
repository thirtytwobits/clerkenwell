//! Each rule of the contracts of [`WorkingStorage`] and [`PortableStorage`],
//! as a test an adapter runs through
//! [`working_storage_conformance!`](crate::working_storage_conformance) or
//! [`portable_storage_conformance!`](crate::portable_storage_conformance).

use super::{note, NOTE};
use crate::{CollaborationStoragePort, PortableStorage, WorkingStorage};

/// Builds the working storage under test.
pub trait WorkingHarness {
    /// A working storage that keeps nothing.
    fn working(&self) -> Box<dyn WorkingStorage>;
}

/// Builds the portable storage under test.
pub trait PortableHarness {
    /// A portable storage that keeps nothing.
    fn portable(&self) -> Box<dyn PortableStorage>;
}

/// Keeps the second bytes over the first, and returns whether it kept them.
type Swap<'a> = &'a dyn Fn(Option<&[u8]>, &[u8]) -> bool;

/// What a storage reads and conditionally keeps one piece of metadata
/// through.
struct Kept<'a> {
    read: &'a dyn Fn() -> Option<Vec<u8>>,
    swap: Swap<'a>,
}

/// The metadata is kept over nothing once, and after that only over the
/// bytes its writer read: a swap that expects other bytes, or none, keeps
/// nothing.
fn kept_only_over_what_the_writer_read(kept: Kept<'_>) {
    assert_eq!((kept.read)(), None);
    assert!(!(kept.swap)(Some(b"never kept"), b"first"));
    assert_eq!((kept.read)(), None);

    assert!((kept.swap)(None, b"first"));
    assert_eq!((kept.read)(), Some(b"first".to_vec()));
    assert!(!(kept.swap)(None, b"second"));
    assert!(!(kept.swap)(Some(b"second"), b"third"));
    assert_eq!((kept.read)(), Some(b"first".to_vec()));

    assert!((kept.swap)(Some(b"first"), b"second"));
    assert!(!(kept.swap)(Some(b"first"), b"third"));
    assert_eq!((kept.read)(), Some(b"second".to_vec()));
}

/// The storage holds no envelope of the suite's and no entry in its change
/// log.
fn holds_no_document(storage: &dyn CollaborationStoragePort) {
    assert!(storage.sources(NOTE).unwrap().is_empty());
    assert!(storage.change_log(0, usize::MAX).unwrap().is_empty());
}

/// A working storage given nothing keeps no record.
pub fn a_working_storage_given_nothing_keeps_no_record(harness: &dyn WorkingHarness) {
    assert_eq!(harness.working().record().unwrap(), None);
}

/// A working storage reports one identity however often it is asked, and
/// two storages report different identities.
pub fn each_working_storage_keeps_one_identity_of_its_own(harness: &dyn WorkingHarness) {
    let (first, second) = (harness.working(), harness.working());
    let identity = first.identity().unwrap();
    assert_eq!(first.identity().unwrap(), identity);
    assert_ne!(second.identity().unwrap(), identity);
}

/// The record is kept only over the record its writer read.
pub fn a_record_is_kept_only_over_the_record_the_writer_read(harness: &dyn WorkingHarness) {
    let storage = harness.working();
    kept_only_over_what_the_writer_read(Kept {
        read: &|| storage.record().unwrap(),
        swap: &|expected, bytes| storage.compare_and_record(expected, bytes).unwrap(),
    });
}

/// Keeping a record adds no envelope and no entry to the change log, and
/// keeping an envelope leaves the record and the identity as they were.
pub fn the_record_is_kept_apart_from_the_envelopes(harness: &dyn WorkingHarness) {
    let storage = harness.working();
    let identity = storage.identity().unwrap();
    assert!(storage.compare_and_record(None, b"record").unwrap());
    holds_no_document(storage.as_ref());

    storage
        .compare_and_swap(&note("a"), None, b"envelope", &[])
        .unwrap()
        .expect("a swap over no envelope is kept");
    assert_eq!(storage.record().unwrap(), Some(b"record".to_vec()));
    assert_eq!(storage.identity().unwrap(), identity);
}

/// A portable storage given nothing keeps no seal and no mark.
pub fn a_portable_storage_given_nothing_keeps_no_seal_and_no_mark(harness: &dyn PortableHarness) {
    let storage = harness.portable();
    assert_eq!(storage.seal().unwrap(), None);
    assert_eq!(storage.mark().unwrap(), None);
}

/// The seal is kept only over the seal its writer read.
pub fn a_seal_is_kept_only_over_the_seal_the_writer_read(harness: &dyn PortableHarness) {
    let storage = harness.portable();
    kept_only_over_what_the_writer_read(Kept {
        read: &|| storage.seal().unwrap(),
        swap: &|expected, bytes| storage.compare_and_seal(expected, bytes).unwrap(),
    });
}

/// The mark is kept only over the mark its writer read.
pub fn a_mark_is_kept_only_over_the_mark_the_writer_read(harness: &dyn PortableHarness) {
    let storage = harness.portable();
    kept_only_over_what_the_writer_read(Kept {
        read: &|| storage.mark().unwrap(),
        swap: &|expected, bytes| storage.compare_and_mark(expected, bytes).unwrap(),
    });
}

/// Keeping a seal keeps no mark and keeping a mark leaves the seal. Neither
/// adds an envelope or an entry to the change log, and keeping an envelope
/// leaves both as they were.
pub fn the_seal_and_the_mark_are_kept_apart_from_each_other_and_the_envelopes(
    harness: &dyn PortableHarness,
) {
    let storage = harness.portable();
    assert!(storage.compare_and_seal(None, b"seal").unwrap());
    assert_eq!(storage.mark().unwrap(), None);
    assert!(storage.compare_and_mark(None, b"mark").unwrap());
    assert_eq!(storage.seal().unwrap(), Some(b"seal".to_vec()));
    holds_no_document(storage.as_ref());

    storage
        .compare_and_swap(&note("a"), None, b"envelope", &[])
        .unwrap()
        .expect("a swap over no envelope is kept");
    assert_eq!(storage.seal().unwrap(), Some(b"seal".to_vec()));
    assert_eq!(storage.mark().unwrap(), Some(b"mark".to_vec()));
    assert_eq!(storage.sources(NOTE).unwrap().len(), 1);
}
