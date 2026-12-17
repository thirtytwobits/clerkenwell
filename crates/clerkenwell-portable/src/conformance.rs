//! Copyright (c) Scott A Dixon
//!
//! Each rule of the contract of [`SealStorage`], as a test an adapter runs through
//! [`seal_storage_conformance!`](crate::seal_storage_conformance).

use crate::SealStorage;

/// Builds the seal storage under test.
pub trait SealHarness {
    /// A seal storage that keeps nothing.
    fn seals(&self) -> Box<dyn SealStorage>;
}

/// Runs the rules of [`SealStorage`] as one test per rule, over the [`SealHarness`] `expr`.
/// Each test evaluates `expr` afresh.
#[macro_export]
macro_rules! seal_storage_conformance {
    (harness = $harness:expr) => {
        $crate::seal_storage_conformance!(@rules $harness;
            a_seal_storage_given_nothing_keeps_no_seal_and_no_mark,
            a_seal_is_kept_only_over_the_seal_the_writer_read,
            a_mark_is_kept_only_over_the_mark_the_writer_read,
            a_mark_is_removed_only_when_it_is_the_mark_expected,
            the_seal_and_the_mark_are_kept_apart_from_each_other,
        );
    };
    (@rules $harness:expr; $($rule:ident),* $(,)?) => {
        $(
            #[test]
            fn $rule() {
                $crate::conformance::$rule(&$harness);
            }
        )*
    };
}

/// Keeps the second bytes over the first, and returns whether it kept them.
type Swap<'a> = &'a dyn Fn(Option<&[u8]>, &[u8]) -> bool;

/// What a storage reads and conditionally keeps one piece of metadata through.
struct Kept<'a> {
    read: &'a dyn Fn() -> Option<Vec<u8>>,
    swap: Swap<'a>,
}

/// The metadata is kept over nothing once, and after that only over the bytes its writer read:
/// a swap that expects other bytes, or none, keeps nothing.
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

/// The mark is removed only when it is the mark expected, and a mark is
/// then kept over none.
pub fn a_mark_is_removed_only_when_it_is_the_mark_expected(harness: &dyn SealHarness) {
    let storage = harness.seals();
    assert!(!storage.clear_mark(b"mark").unwrap());
    assert!(storage.compare_and_seal(None, b"seal").unwrap());
    assert!(storage.compare_and_mark(None, b"mark").unwrap());

    assert!(!storage.clear_mark(b"another mark").unwrap());
    assert_eq!(storage.mark().unwrap(), Some(b"mark".to_vec()));

    assert!(storage.clear_mark(b"mark").unwrap());
    assert_eq!(storage.mark().unwrap(), None);
    assert_eq!(storage.seal().unwrap(), Some(b"seal".to_vec()));
    assert!(storage.compare_and_mark(None, b"second").unwrap());
}

/// A seal storage given nothing keeps no seal and no mark.
pub fn a_seal_storage_given_nothing_keeps_no_seal_and_no_mark(harness: &dyn SealHarness) {
    let storage = harness.seals();
    assert_eq!(storage.seal().unwrap(), None);
    assert_eq!(storage.mark().unwrap(), None);
}

/// The seal is kept only over the seal its writer read.
pub fn a_seal_is_kept_only_over_the_seal_the_writer_read(harness: &dyn SealHarness) {
    let storage = harness.seals();
    kept_only_over_what_the_writer_read(Kept {
        read: &|| storage.seal().unwrap(),
        swap: &|expected, bytes| storage.compare_and_seal(expected, bytes).unwrap(),
    });
}

/// The mark is kept only over the mark its writer read.
pub fn a_mark_is_kept_only_over_the_mark_the_writer_read(harness: &dyn SealHarness) {
    let storage = harness.seals();
    kept_only_over_what_the_writer_read(Kept {
        read: &|| storage.mark().unwrap(),
        swap: &|expected, bytes| storage.compare_and_mark(expected, bytes).unwrap(),
    });
}

/// Keeping a seal keeps no mark, and keeping or removing a mark leaves the seal.
pub fn the_seal_and_the_mark_are_kept_apart_from_each_other(harness: &dyn SealHarness) {
    let storage = harness.seals();
    assert!(storage.compare_and_seal(None, b"seal").unwrap());
    assert_eq!(storage.mark().unwrap(), None);
    assert!(storage.compare_and_mark(None, b"mark").unwrap());
    assert_eq!(storage.seal().unwrap(), Some(b"seal".to_vec()));
    assert!(storage.compare_and_seal(Some(b"seal"), b"second").unwrap());
    assert_eq!(storage.mark().unwrap(), Some(b"mark".to_vec()));
}
