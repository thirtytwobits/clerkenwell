//! Copyright (c) Scott A Dixon
//!
//! The blob section of the suite: each rule of the blob store's contract as a named test an
//! adapter runs through [`blob_store_conformance!`](crate::blob_store_conformance).
//!
//! An adapter's tests implement [`BlobHarness`] and invoke
//! `blob_store_conformance!(harness = ...)`. An adapter whose blobs can be broken from outside
//! also implements [`BlobBreaker`] and invokes `blob_store_conformance!(broken = ...)`. A harness
//! names the entity whose documents the suite keeps blobs under: a log document's, or a
//! collaborative document's, whose entity the layout holds no log files of.

use super::{is_invalid, locked, reason, TERM};
use crate::blobs::{BlobKinds, BlobStore, BrokenBlob, CHUNK};
use crate::fault::BlobFault;
use crate::reason_codes::BLOB_HELD;
use crate::types::{BlobKind, BlobRef};
use clerkenwell_fs_kernel::clock::Moment;
use clerkenwell_fs_kernel::hashing::sha256_hex;
use clerkenwell_fs_kernel::leases::{Lease, LeaseHolder, Leases, MemoryLeases};
use clerkenwell_fs_kernel::reason_codes::LEASE_LOST;
use clerkenwell_fs_kernel::{DocumentId, KernelResult};
use std::io::{self, Read};
use std::sync::{Arc, Mutex};

/// Builds the blob store under test.
pub trait BlobHarness {
    /// An empty store of `kinds` whose writes `leases` fence.
    fn store(&self, leases: Arc<dyn Leases>, kinds: BlobKinds) -> Box<dyn BlobStore>;

    /// The entity of every document the suite keeps blobs under.
    fn entity(&self) -> &str;
}

/// Breaks blobs from outside the store under test.
pub trait BlobBreaker: BlobHarness {
    /// Replaces the bytes of `blob` in `document`, in the store this harness built last, with as
    /// many bytes that do not match its digest. The suite corrupts blobs of at least one byte.
    fn corrupt(&self, document: &DocumentId, blob: &BlobRef);

    /// Deletes `blob` from `document`, in the store this harness built last.
    fn delete(&self, document: &DocumentId, blob: &BlobRef);
}

/// Runs the blob section of the suite as one test per rule.
///
/// `blob_store_conformance!(harness = expr)` runs every rule over the [`BlobHarness`] `expr`.
/// `blob_store_conformance!(broken = expr)` runs the broken-blob rules over the [`BlobBreaker`]
/// `expr`. Each test evaluates `expr` afresh.
#[macro_export]
macro_rules! blob_store_conformance {
    (harness = $harness:expr) => {
        $crate::blob_store_conformance!(@rules $harness;
            a_put_names_its_bytes_by_kind_and_digest,
            a_put_repeated_changes_nothing,
            the_same_bytes_under_two_kinds_are_two_blobs,
            a_put_or_removal_under_a_lost_lease_is_refused_and_changes_nothing,
            a_write_changes_only_the_leases_document,
            an_unregistered_kind_is_refused_on_every_operation,
            an_absent_blob_is_none_to_get_and_missing_to_check,
            list_pages_by_kind_then_digest,
            an_empty_page_is_invalid,
            a_removal_removes_the_blobs_it_names_and_nothing_else,
            reads_change_nothing,
            a_blob_put_from_a_reader_is_the_blob_put_whole,
            a_reader_gives_a_blobs_bytes_and_an_absent_blob_has_none,
            a_put_whose_source_fails_leaves_no_blob,
            a_put_whose_source_gives_other_than_its_size_leaves_no_blob,
            size_gives_a_blobs_size_and_none_for_an_absent_blob,
            documents_lists_each_document_that_holds_a_blob,
            documents_pages_after_the_document_it_is_given,
            settling_a_blob_changes_nothing,
        );
    };
    (broken = $harness:expr) => {
        $crate::blob_store_conformance!(@rules $harness;
            a_corrupt_blob_is_refused_by_get_and_reported_by_check,
            a_deleted_blob_is_reported_and_never_restored,
        );
    };
    (@rules $harness:expr; $($rule:ident),* $(,)?) => {
        $(
            #[test]
            fn $rule() {
                $crate::conformance::blobs::$rule(&$harness);
            }
        )*
    };
}

/// Runs the copy rules of the blob section as one test per rule.
///
/// `blob_copy_conformance!(from = expr, to = expr)` copies from the store of the first
/// [`BlobHarness`] to the store of the second, which name the same entity.
/// `blob_copy_conformance!(broken = expr, to = expr)` runs the broken-blob rule, whose first
/// harness is a [`BlobBreaker`]. Each test evaluates each `expr` afresh.
#[macro_export]
macro_rules! blob_copy_conformance {
    (from = $from:expr, to = $to:expr) => {
        $crate::blob_copy_conformance!(@rules $from, $to;
            a_copy_gives_the_target_each_blob_the_store_holds,
            a_copy_removes_nothing_and_a_prune_removes_what_the_store_does_not_hold,
            a_copy_refuses_a_document_another_holder_holds,
            every_change_to_the_blobs_a_store_holds_changes_its_digest,
        );
    };
    (broken = $from:expr, to = $to:expr) => {
        $crate::blob_copy_conformance!(@rules $from, $to;
            a_blob_that_does_not_match_its_name_is_reported_and_never_copied,
        );
    };
    (@rules $from:expr, $to:expr; $($rule:ident),* $(,)?) => {
        $(
            #[test]
            fn $rule() {
                $crate::conformance::blobs::$rule(&$from, &$to);
            }
        )*
    };
}

/// A [`BlobHarness`] over [`MemoryBlobStore`](crate::MemoryBlobStore), for an adapter's tests
/// to copy to and from.
#[derive(Debug)]
pub struct MemoryBlobHarness {
    /// The entity of every document the suite keeps blobs under.
    pub entity: &'static str,
}

impl BlobHarness for MemoryBlobHarness {
    fn store(&self, leases: Arc<dyn Leases>, kinds: BlobKinds) -> Box<dyn BlobStore> {
        Box::new(crate::MemoryBlobStore::new(leases, kinds))
    }

    fn entity(&self) -> &str {
        self.entity
    }
}

/// The kinds the suite registers: `capture`, whose files are `.png`, and `text`, `.txt`.
pub fn kinds() -> BlobKinds {
    BlobKinds::new([
        BlobKind::new("capture", "png").expect("a kind"),
        BlobKind::new("text", "txt").expect("a kind"),
    ])
    .expect("two kinds")
}

/// A store under test, the leases that fence its writes, and the clock the leases read, which
/// moves only when a test moves it.
struct Fixture {
    store: Box<dyn BlobStore>,
    leases: Arc<MemoryLeases>,
    moment: Arc<Mutex<Moment>>,
}

impl Fixture {
    fn new(harness: &dyn BlobHarness) -> Self {
        let moment = Arc::new(Mutex::new(Moment::ORIGIN));
        let leases = Arc::new(MemoryLeases::new(TERM, {
            let moment = moment.clone();
            move || *locked(&moment)
        }));
        Self {
            store: harness.store(leases.clone(), kinds()),
            leases,
            moment,
        }
    }

    /// The suite's lease over `document`, granted or renewed.
    fn lease(&self, document: &DocumentId) -> Lease {
        self.leases
            .acquire(document, &LeaseHolder::new("conformance"))
            .unwrap()
            .expect("the suite is the one holder")
    }

    /// Moves the leases' clock a term on, so every lease standing lapses.
    fn lapse(&self) {
        let mut moment = locked(&self.moment);
        *moment = *moment + TERM;
    }

    fn put(&self, document: &DocumentId, kind: &str, bytes: &[u8]) -> BlobRef {
        self.store.put(&self.lease(document), kind, bytes).unwrap()
    }

    /// Every blob of `document`, read in one page.
    fn all(&self, document: &DocumentId) -> Vec<BlobRef> {
        self.store.list(document, None, usize::MAX).unwrap()
    }
}

/// The document `resource` of the harness's entity.
fn document<H: BlobHarness + ?Sized>(harness: &H, resource: &str) -> DocumentId {
    DocumentId::new(harness.entity(), resource)
}

/// The reference the suite expects for `bytes` under `kind`.
fn named(kind: &str, bytes: &[u8]) -> BlobRef {
    BlobRef::new(kind, sha256_hex(bytes)).unwrap()
}

/// Bytes longer than three chunks, which no chunk divides evenly.
fn long_bytes() -> Vec<u8> {
    (0..3 * CHUNK + 17).map(|at| (at % 251) as u8).collect()
}

/// A source that gives `bytes` and then fails.
struct Failing<'a>(&'a [u8]);

impl Read for Failing<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.0.is_empty() {
            return Err(io::Error::other("the source failed"));
        }
        self.0.read(buffer)
    }
}

/// The bytes the store opens `blob` of `document` to, read whole.
fn read_open(store: &dyn BlobStore, document: &DocumentId, blob: &BlobRef) -> Option<Vec<u8>> {
    let mut reader = store.open(document, blob).unwrap()?;
    let mut bytes = Vec::new();
    reader.read_to_end(&mut bytes).unwrap();
    Some(bytes)
}

/// A put returns the blob's kind and the digest of its bytes, which `get` returns and `list`
/// names.
pub fn a_put_names_its_bytes_by_kind_and_digest(harness: &dyn BlobHarness) {
    let fixture = Fixture::new(harness);
    let document = document(harness, "a");
    let blob = fixture.put(&document, "capture", b"one");
    assert_eq!(blob, named("capture", b"one"));
    assert_eq!(
        fixture.store.get(&document, &blob).unwrap().as_deref(),
        Some(&b"one"[..])
    );
    assert_eq!(fixture.all(&document), [blob]);
}

/// Putting bytes the store already holds changes nothing.
pub fn a_put_repeated_changes_nothing(harness: &dyn BlobHarness) {
    let fixture = Fixture::new(harness);
    let document = document(harness, "a");
    let first = fixture.put(&document, "capture", b"one");
    let again = fixture.put(&document, "capture", b"one");
    assert_eq!(again, first);
    assert_eq!(fixture.all(&document), std::slice::from_ref(&first));
    assert_eq!(
        fixture.store.get(&document, &first).unwrap().as_deref(),
        Some(&b"one"[..])
    );
}

/// A blob is named within its kind: the same bytes under two kinds are two blobs.
pub fn the_same_bytes_under_two_kinds_are_two_blobs(harness: &dyn BlobHarness) {
    let fixture = Fixture::new(harness);
    let document = document(harness, "a");
    let capture = fixture.put(&document, "capture", b"same");
    let text = fixture.put(&document, "text", b"same");
    assert_ne!(capture, text);
    assert_eq!(capture.sha256(), text.sha256());
    assert_eq!(fixture.all(&document), [capture, text]);
}

/// A put or a removal under a lease that was released or has lapsed is refused with
/// `lease_lost`, and changes nothing.
pub fn a_put_or_removal_under_a_lost_lease_is_refused_and_changes_nothing(
    harness: &dyn BlobHarness,
) {
    let fixture = Fixture::new(harness);
    let document = document(harness, "a");
    let released = fixture.lease(&document);
    let kept = fixture.store.put(&released, "capture", b"kept").unwrap();
    fixture.leases.release(&released).unwrap();
    let refused = fixture.store.put(&released, "capture", b"refused");
    assert_eq!(reason(&refused), Some(LEASE_LOST), "{refused:?}");
    let refused = fixture
        .store
        .put_from(&released, "capture", 7, &mut &b"refused"[..]);
    assert_eq!(reason(&refused), Some(LEASE_LOST), "{refused:?}");
    let removed = fixture.store.remove(&released, std::slice::from_ref(&kept));
    assert_eq!(reason(&removed), Some(LEASE_LOST), "{removed:?}");

    let lapsed = fixture.lease(&document);
    fixture.lapse();
    let refused = fixture.store.put(&lapsed, "capture", b"refused");
    assert_eq!(reason(&refused), Some(LEASE_LOST), "{refused:?}");
    let removed = fixture.store.remove(&lapsed, std::slice::from_ref(&kept));
    assert_eq!(reason(&removed), Some(LEASE_LOST), "{removed:?}");

    assert_eq!(fixture.all(&document), [kept]);
}

/// A write reaches the lease's document alone.
pub fn a_write_changes_only_the_leases_document(harness: &dyn BlobHarness) {
    let fixture = Fixture::new(harness);
    let (a, b) = (document(harness, "a"), document(harness, "b"));
    let blob = fixture.put(&a, "capture", b"one");
    assert_eq!(fixture.all(&b), []);
    assert_eq!(fixture.store.get(&b, &blob).unwrap(), None);
    fixture
        .store
        .remove(&fixture.lease(&b), std::slice::from_ref(&blob))
        .unwrap();
    assert_eq!(fixture.all(&a), [blob]);
}

/// A blob of a kind the store does not register is refused as an invalid request, on a read as
/// on a write.
pub fn an_unregistered_kind_is_refused_on_every_operation(harness: &dyn BlobHarness) {
    let fixture = Fixture::new(harness);
    let document = document(harness, "a");
    let lease = fixture.lease(&document);
    let other = BlobRef::new("other", sha256_hex(b"one")).unwrap();
    assert!(is_invalid(&fixture.store.put(&lease, "other", b"one")));
    assert!(is_invalid(&fixture.store.put_from(
        &lease,
        "other",
        3,
        &mut &b"one"[..]
    )));
    assert!(is_invalid(&fixture.store.get(&document, &other)));
    assert!(is_invalid(&fixture.store.open(&document, &other)));
    assert!(is_invalid(&fixture.store.size(&document, &other)));
    assert!(is_invalid(
        &fixture.store.check(&document, std::slice::from_ref(&other))
    ));
    assert!(is_invalid(&fixture.store.settle(&document, &other)));
    assert!(is_invalid(&fixture.store.remove(&lease, &[other])));
    assert_eq!(fixture.all(&document), []);
}

/// An absent blob is `None` to `get`, and `check` reports it as missing, in the order the blobs
/// were given, passing over those present.
pub fn an_absent_blob_is_none_to_get_and_missing_to_check(harness: &dyn BlobHarness) {
    let fixture = Fixture::new(harness);
    let document = document(harness, "a");
    let present = fixture.put(&document, "capture", b"present");
    let absent = named("capture", b"absent");
    let other = named("text", b"absent");
    assert_eq!(fixture.store.get(&document, &absent).unwrap(), None);
    assert_eq!(
        fixture
            .store
            .check(&document, &[other.clone(), present.clone(), absent.clone()])
            .unwrap(),
        [BlobFault::Missing(other), BlobFault::Missing(absent)]
    );
    assert_eq!(fixture.store.check(&document, &[present]).unwrap(), []);
}

/// `documents` lists each document the store holds a blob for, and passes over a document whose
/// blobs the store removed and a document whose only put failed.
pub fn documents_lists_each_document_that_holds_a_blob(harness: &dyn BlobHarness) {
    let fixture = Fixture::new(harness);
    let held = document(harness, "held");
    let emptied = document(harness, "emptied");
    let failed = document(harness, "failed");
    assert_eq!(fixture.store.documents(None, usize::MAX).unwrap(), []);
    fixture.put(&held, "capture", b"one");
    fixture.put(&held, "text", b"two");
    let removed = fixture.put(&emptied, "capture", b"removed");
    fixture
        .store
        .remove(&fixture.lease(&emptied), &[removed])
        .unwrap();
    assert!(fixture
        .store
        .put_from(&fixture.lease(&failed), "capture", 3, &mut Failing(b"one"))
        .is_err());
    assert_eq!(fixture.store.documents(None, usize::MAX).unwrap(), [held]);
}

/// `documents` pages the documents in document order, after the document it is given, whether
/// or not the store holds a blob for that document.
pub fn documents_pages_after_the_document_it_is_given(harness: &dyn BlobHarness) {
    let fixture = Fixture::new(harness);
    let [a, b, c] = ["a", "b", "c"].map(|resource| document(harness, resource));
    for document in [&c, &a, &b] {
        fixture.put(document, "capture", b"one");
    }
    assert_eq!(
        fixture.store.documents(None, 2).unwrap(),
        [a.clone(), b.clone()]
    );
    assert_eq!(
        fixture.store.documents(Some(&b), 2).unwrap(),
        std::slice::from_ref(&c)
    );
    assert_eq!(fixture.store.documents(Some(&c), 2).unwrap(), []);
    let between = document(harness, "aa");
    assert_eq!(
        fixture.store.documents(Some(&between), 1).unwrap(),
        std::slice::from_ref(&b)
    );
}

/// `list` pages a document's blobs by kind, then digest, after the blob it is given.
pub fn list_pages_by_kind_then_digest(harness: &dyn BlobHarness) {
    let fixture = Fixture::new(harness);
    let document = document(harness, "a");
    let mut expected = Vec::new();
    for (kind, bytes) in [
        ("text", &b"one"[..]),
        ("capture", b"two"),
        ("capture", b"three"),
        ("text", b"four"),
        ("capture", b"five"),
    ] {
        expected.push(fixture.put(&document, kind, bytes));
    }
    expected.sort();
    assert_eq!(fixture.all(&document), expected);

    let mut paged = Vec::new();
    let mut after = None;
    loop {
        let page = fixture.store.list(&document, after.as_ref(), 2).unwrap();
        assert!(page.len() <= 2);
        if page.is_empty() {
            break;
        }
        after = page.last().cloned();
        paged.extend(page);
    }
    assert_eq!(paged, expected);
    assert_eq!(
        fixture
            .store
            .list(&document, expected.last(), usize::MAX)
            .unwrap(),
        []
    );
}

/// A page of none is refused as an invalid request.
pub fn an_empty_page_is_invalid(harness: &dyn BlobHarness) {
    let fixture = Fixture::new(harness);
    let document = document(harness, "a");
    assert!(is_invalid(&fixture.store.list(&document, None, 0)));
    assert!(is_invalid(&fixture.store.documents(None, 0)));
}

/// A removal removes the blobs it names, whether or not each is present, and no other.
pub fn a_removal_removes_the_blobs_it_names_and_nothing_else(harness: &dyn BlobHarness) {
    let fixture = Fixture::new(harness);
    let document = document(harness, "a");
    let one = fixture.put(&document, "capture", b"one");
    let two = fixture.put(&document, "text", b"two");
    let three = fixture.put(&document, "capture", b"three");
    let absent = named("text", b"absent");
    fixture
        .store
        .remove(
            &fixture.lease(&document),
            &[one.clone(), absent, three.clone(), one.clone()],
        )
        .unwrap();
    assert_eq!(fixture.all(&document), std::slice::from_ref(&two));
    assert_eq!(fixture.store.get(&document, &one).unwrap(), None);
    assert_eq!(
        fixture.store.get(&document, &two).unwrap().as_deref(),
        Some(&b"two"[..])
    );
    fixture
        .store
        .remove(&fixture.lease(&document), &[one, three])
        .unwrap();
    assert_eq!(fixture.all(&document), [two]);
}

/// A read leaves the store as it found it.
pub fn reads_change_nothing(harness: &dyn BlobHarness) {
    let fixture = Fixture::new(harness);
    let document = document(harness, "a");
    let blob = fixture.put(&document, "capture", b"one");
    let before = fixture.all(&document);
    fixture.store.get(&document, &blob).unwrap();
    fixture.store.get(&document, &named("text", b"x")).unwrap();
    read_open(fixture.store.as_ref(), &document, &blob);
    fixture.store.size(&document, &blob).unwrap();
    fixture
        .store
        .check(&document, &[blob, named("text", b"x")])
        .unwrap();
    fixture.store.list(&document, None, 1).unwrap();
    fixture.store.documents(None, 1).unwrap();
    assert_eq!(fixture.all(&document), before);
}

/// A blob put from a reader and the same bytes put whole are one blob, under one name.
pub fn a_blob_put_from_a_reader_is_the_blob_put_whole(harness: &dyn BlobHarness) {
    let fixture = Fixture::new(harness);
    let document = document(harness, "a");
    let bytes = long_bytes();
    let size = u64::try_from(bytes.len()).unwrap();
    let streamed = fixture
        .store
        .put_from(&fixture.lease(&document), "capture", size, &mut &bytes[..])
        .unwrap();
    let whole = fixture.put(&document, "capture", &bytes);
    assert_eq!(streamed, named("capture", &bytes));
    assert_eq!(whole, streamed);
    assert_eq!(fixture.all(&document), [streamed]);
}

/// A reader gives a blob's bytes, and `open` gives no reader for an absent blob.
pub fn a_reader_gives_a_blobs_bytes_and_an_absent_blob_has_none(harness: &dyn BlobHarness) {
    let fixture = Fixture::new(harness);
    let document = document(harness, "a");
    let bytes = long_bytes();
    let blob = fixture.put(&document, "capture", &bytes);
    assert_eq!(
        read_open(fixture.store.as_ref(), &document, &blob),
        Some(bytes)
    );
    assert!(fixture
        .store
        .open(&document, &named("capture", b"absent"))
        .unwrap()
        .is_none());
}

/// A put whose source fails is refused as an invalid request and leaves no blob, under the name
/// of the bytes it gave or any other.
pub fn a_put_whose_source_fails_leaves_no_blob(harness: &dyn BlobHarness) {
    let fixture = Fixture::new(harness);
    let document = document(harness, "a");
    let bytes = long_bytes();
    let given = &bytes[..CHUNK + 1];
    let size = u64::try_from(bytes.len()).unwrap();
    let refused = fixture.store.put_from(
        &fixture.lease(&document),
        "capture",
        size,
        &mut Failing(given),
    );
    assert!(is_invalid(&refused), "{refused:?}");
    assert_eq!(fixture.all(&document), []);
    assert_eq!(
        fixture
            .store
            .get(&document, &named("capture", given))
            .unwrap(),
        None
    );
}

/// A put whose source gives fewer bytes than its size, or more, is refused as an invalid request
/// and leaves no blob.
pub fn a_put_whose_source_gives_other_than_its_size_leaves_no_blob(harness: &dyn BlobHarness) {
    let fixture = Fixture::new(harness);
    let document = document(harness, "a");
    let bytes = long_bytes();
    let size = u64::try_from(bytes.len()).unwrap();
    for claimed in [size + 1, size - 1] {
        let refused = fixture.store.put_from(
            &fixture.lease(&document),
            "capture",
            claimed,
            &mut &bytes[..],
        );
        assert!(is_invalid(&refused), "{claimed}: {refused:?}");
    }
    assert_eq!(fixture.all(&document), []);
}

/// `size` gives the size of a blob's bytes, put whole or from a reader and empty or not, and
/// `None` for a blob the document lacks, a blob the store removed and a blob of a document the
/// store never wrote.
pub fn size_gives_a_blobs_size_and_none_for_an_absent_blob(harness: &dyn BlobHarness) {
    let fixture = Fixture::new(harness);
    let document = document(harness, "a");
    let whole = fixture.put(&document, "capture", b"one");
    let bytes = long_bytes();
    let size = u64::try_from(bytes.len()).unwrap();
    let streamed = fixture
        .store
        .put_from(&fixture.lease(&document), "text", size, &mut &bytes[..])
        .unwrap();
    let empty = fixture.put(&document, "capture", b"");
    let removed = fixture.put(&document, "capture", b"removed");
    fixture
        .store
        .remove(&fixture.lease(&document), std::slice::from_ref(&removed))
        .unwrap();
    let never = self::document(harness, "never");
    assert_eq!(fixture.store.size(&document, &whole).unwrap(), Some(3));
    assert_eq!(
        fixture.store.size(&document, &streamed).unwrap(),
        Some(size)
    );
    assert_eq!(fixture.store.size(&document, &empty).unwrap(), Some(0));
    assert_eq!(fixture.store.size(&document, &removed).unwrap(), None);
    let absent = named("capture", b"absent");
    assert_eq!(fixture.store.size(&document, &absent).unwrap(), None);
    assert_eq!(fixture.store.size(&never, &whole).unwrap(), None);
}

/// Bytes that do not match their digest are refused by `get` with `blob_corrupt`, never
/// returned, and reported by `check`. `size` gives the size of the bytes, which the corruption
/// keeps, without checking them. The blob stays listed, and a put of the right bytes restores it.
pub fn a_corrupt_blob_is_refused_by_get_and_reported_by_check(breaker: &dyn BlobBreaker) {
    let fixture = Fixture::new(breaker);
    let document = document(breaker, "a");
    let blob = fixture.put(&document, "capture", b"one");
    breaker.corrupt(&document, &blob);
    let refused = fixture.store.get(&document, &blob);
    assert_eq!(
        refused.as_ref().err().and_then(BlobFault::of),
        Some(BlobFault::Corrupt(blob.clone())),
        "{refused:?}"
    );
    let refused = fixture.store.open(&document, &blob);
    assert_eq!(
        refused.as_ref().err().and_then(BlobFault::of),
        Some(BlobFault::Corrupt(blob.clone())),
        "{refused:?}"
    );
    assert_eq!(
        fixture
            .store
            .check(&document, std::slice::from_ref(&blob))
            .unwrap(),
        [BlobFault::Corrupt(blob.clone())]
    );
    assert_eq!(fixture.store.size(&document, &blob).unwrap(), Some(3));
    assert_eq!(fixture.all(&document), std::slice::from_ref(&blob));
    assert_eq!(fixture.put(&document, "capture", b"one"), blob);
    assert_eq!(
        fixture.store.get(&document, &blob).unwrap().as_deref(),
        Some(&b"one"[..])
    );
}

/// A blob deleted outside the store is `None` to `get` and to `size` and missing to `check`, a
/// document whose every blob was deleted is not among the store's documents, and the blob stays
/// so until its bytes are put again: no read restores it.
pub fn a_deleted_blob_is_reported_and_never_restored(breaker: &dyn BlobBreaker) {
    let fixture = Fixture::new(breaker);
    let document = document(breaker, "a");
    let blob = fixture.put(&document, "capture", b"one");
    breaker.delete(&document, &blob);
    assert_eq!(
        fixture
            .store
            .check(&document, std::slice::from_ref(&blob))
            .unwrap(),
        [BlobFault::Missing(blob.clone())]
    );
    assert_eq!(fixture.store.get(&document, &blob).unwrap(), None);
    assert!(fixture.store.open(&document, &blob).unwrap().is_none());
    assert_eq!(fixture.store.size(&document, &blob).unwrap(), None);
    assert_eq!(fixture.store.documents(None, usize::MAX).unwrap(), []);
    assert_eq!(
        fixture
            .store
            .check(&document, std::slice::from_ref(&blob))
            .unwrap(),
        [BlobFault::Missing(blob.clone())]
    );
    assert_eq!(fixture.all(&document), []);
    assert_eq!(fixture.put(&document, "capture", b"one"), blob);
    assert_eq!(
        fixture.store.get(&document, &blob).unwrap().as_deref(),
        Some(&b"one"[..])
    );
}

/// Settling a blob changes nothing the store holds, whether or not the store holds the blob.
pub fn settling_a_blob_changes_nothing(harness: &dyn BlobHarness) {
    let fixture = Fixture::new(harness);
    let document = document(harness, "a");
    let blob = fixture.put(&document, "capture", b"one");
    let absent = named("text", b"absent");
    for _ in 0..2 {
        fixture.store.settle(&document, &blob).unwrap();
        fixture.store.settle(&document, &absent).unwrap();
        fixture
            .store
            .settle(&self::document(harness, "b"), &blob)
            .unwrap();
    }
    assert_eq!(fixture.all(&document), std::slice::from_ref(&blob));
    assert_eq!(
        fixture.store.get(&document, &blob).unwrap().as_deref(),
        Some(&b"one"[..])
    );
    assert_eq!(
        fixture.store.documents(None, usize::MAX).unwrap(),
        [document]
    );
}

/// Copies the blobs of `from` to `to` as the suite's holder.
fn copy(from: &Fixture, to: &Fixture) -> KernelResult<()> {
    from.store.copy_to(
        to.store.as_ref(),
        to.leases.as_ref(),
        &LeaseHolder::new("conformance"),
    )
}

/// Removes from `to` the blobs `from` does not hold, as the suite's holder.
fn prune(from: &Fixture, to: &Fixture) -> KernelResult<()> {
    from.store.prune(
        to.store.as_ref(),
        to.leases.as_ref(),
        &LeaseHolder::new("conformance"),
    )
}

/// Every blob `fixture` holds with its bytes, by document.
fn held(fixture: &Fixture) -> Vec<(DocumentId, BlobRef, Vec<u8>)> {
    let mut held = Vec::new();
    for document in fixture.store.documents(None, usize::MAX).unwrap() {
        for blob in fixture.all(&document) {
            let bytes = read_open(fixture.store.as_ref(), &document, &blob).expect("a blob");
            held.push((document.clone(), blob, bytes));
        }
    }
    held
}

/// A copy gives its target each blob the store holds, under the name and with the bytes the
/// store holds it by, and both then report one digest. A copy over a target that holds every
/// blob changes nothing.
pub fn a_copy_gives_the_target_each_blob_the_store_holds(
    from: &dyn BlobHarness,
    to: &dyn BlobHarness,
) {
    let (origin, target) = (Fixture::new(from), Fixture::new(to));
    let [a, b] = ["a", "b"].map(|resource| document(from, resource));
    origin.put(&a, "capture", b"one");
    origin.put(&a, "text", b"one");
    origin.put(&a, "capture", &long_bytes());
    origin.put(&b, "text", b"");
    copy(&origin, &target).unwrap();
    assert_eq!(held(&target), held(&origin));
    assert_eq!(
        target.store.digest().unwrap(),
        origin.store.digest().unwrap()
    );

    origin.put(&b, "capture", b"two");
    for _ in 0..2 {
        copy(&origin, &target).unwrap();
        assert_eq!(held(&target), held(&origin));
    }
    assert_eq!(target.store.broken().unwrap(), []);
}

/// A copy removes nothing from its target, and a prune removes each blob the store does not
/// hold and nothing else.
pub fn a_copy_removes_nothing_and_a_prune_removes_what_the_store_does_not_hold(
    from: &dyn BlobHarness,
    to: &dyn BlobHarness,
) {
    let (origin, target) = (Fixture::new(from), Fixture::new(to));
    let [a, b, c] = ["a", "b", "c"].map(|resource| document(from, resource));
    let kept = origin.put(&a, "capture", b"kept");
    let removed = origin.put(&a, "capture", b"removed");
    origin.put(&b, "text", b"whole");
    copy(&origin, &target).unwrap();

    origin
        .store
        .remove(&origin.lease(&a), std::slice::from_ref(&removed))
        .unwrap();
    origin
        .store
        .remove(&origin.lease(&b), &origin.all(&b))
        .unwrap();
    let extra = target.put(&c, "text", b"extra");
    copy(&origin, &target).unwrap();
    assert_eq!(target.all(&a), origin_and(&[&kept, &removed]));
    assert_eq!(target.all(&c), std::slice::from_ref(&extra));
    assert_eq!(target.all(&b).len(), 1);

    prune(&origin, &target).unwrap();
    assert_eq!(held(&target), held(&origin));
    assert_eq!(target.all(&a), [kept]);
    assert_eq!(
        target.store.digest().unwrap(),
        origin.store.digest().unwrap()
    );
}

/// `blobs` in the order a store lists them.
fn origin_and(blobs: &[&BlobRef]) -> Vec<BlobRef> {
    let mut blobs: Vec<BlobRef> = blobs.iter().map(|blob| (*blob).clone()).collect();
    blobs.sort();
    blobs
}

/// A copy and a prune refuse a document another holder holds with `blob_held`, and leave the
/// document's blobs in the target as they were.
pub fn a_copy_refuses_a_document_another_holder_holds(
    from: &dyn BlobHarness,
    to: &dyn BlobHarness,
) {
    let (origin, target) = (Fixture::new(from), Fixture::new(to));
    let a = document(from, "a");
    let first = origin.put(&a, "capture", b"one");
    copy(&origin, &target).unwrap();
    origin.put(&a, "capture", b"two");

    let other = LeaseHolder::new("other");
    let lease = target.leases.acquire(&a, &other).unwrap().expect("a lease");
    let refused = copy(&origin, &target);
    assert_eq!(reason(&refused), Some(BLOB_HELD), "{refused:?}");
    assert_eq!(target.all(&a), std::slice::from_ref(&first));

    origin
        .store
        .remove(&origin.lease(&a), &origin.all(&a))
        .unwrap();
    let refused = prune(&origin, &target);
    assert_eq!(reason(&refused), Some(BLOB_HELD), "{refused:?}");
    assert_eq!(target.all(&a), std::slice::from_ref(&first));

    target.leases.release(&lease).unwrap();
    prune(&origin, &target).unwrap();
    assert_eq!(target.all(&a), []);
}

/// Every change to the blobs a store holds changes its digest: a blob put, the same bytes put
/// under another kind or for another document, and a blob removed. A store that holds the
/// blobs it held before reports the digest it reported before.
pub fn every_change_to_the_blobs_a_store_holds_changes_its_digest(
    from: &dyn BlobHarness,
    _to: &dyn BlobHarness,
) {
    let fixture = Fixture::new(from);
    let [a, b] = ["a", "b"].map(|resource| document(from, resource));
    let digest = || fixture.store.digest().unwrap();
    let mut seen = vec![digest()];
    let mut changed = |what: &str| {
        let now = fixture.store.digest().unwrap();
        assert!(!seen.contains(&now), "the digest after {what}");
        seen.push(now);
    };
    let one = fixture.put(&a, "capture", b"one");
    changed("a blob was put");
    let held = digest();
    let text = fixture.put(&a, "text", b"one");
    changed("the bytes were put under another kind");
    fixture.put(&b, "capture", b"one");
    changed("the bytes were put for another document");
    fixture
        .store
        .remove(&fixture.lease(&a), std::slice::from_ref(&one))
        .unwrap();
    changed("a blob was removed");

    fixture.put(&a, "capture", b"one");
    fixture
        .store
        .remove(&fixture.lease(&b), &fixture.all(&b))
        .unwrap();
    fixture.store.remove(&fixture.lease(&a), &[text]).unwrap();
    assert_eq!(digest(), held);
}

/// A blob whose bytes do not match its name is reported as corrupt, and a copy is refused
/// with that fault and gives the target no blob under the name.
pub fn a_blob_that_does_not_match_its_name_is_reported_and_never_copied(
    from: &dyn BlobBreaker,
    to: &dyn BlobHarness,
) {
    let (origin, target) = (Fixture::new(from), Fixture::new(to));
    let a = document(from, "a");
    let whole = origin.put(&a, "capture", b"whole");
    let broken = origin.put(&a, "text", b"broken");
    assert_eq!(origin.store.broken().unwrap(), []);

    from.corrupt(&a, &broken);
    let fault = BlobFault::Corrupt(broken.clone());
    assert_eq!(
        origin.store.broken().unwrap(),
        [BrokenBlob {
            document: a.clone(),
            fault: fault.clone(),
        }]
    );
    let refused = copy(&origin, &target).unwrap_err();
    assert_eq!(BlobFault::of(&refused), Some(fault));
    assert!(!target.all(&a).contains(&broken));

    origin.put(&a, "text", b"broken");
    copy(&origin, &target).unwrap();
    assert_eq!(target.all(&a), origin_and(&[&whole, &broken]));
}

#[cfg(test)]
mod tests {
    //! The broken-blob rules over a memory store whose blobs a test breaks, so the suite's own
    //! rules are tested before an adapter that can be broken runs them.

    use super::*;
    use crate::blobs::{BlobReader, MemoryBlobStore};
    use clerkenwell_fs_kernel::KernelResult;
    use std::collections::BTreeMap;
    use std::io::Read;

    #[derive(Debug, Clone, Copy)]
    enum Broken {
        Corrupt,
        Deleted,
    }

    type Faults = Arc<Mutex<BTreeMap<(DocumentId, BlobRef), Broken>>>;

    #[derive(Debug)]
    struct Breakable {
        inner: MemoryBlobStore,
        faults: Faults,
    }

    impl Breakable {
        fn broken(&self, document: &DocumentId, blob: &BlobRef) -> Option<Broken> {
            locked(&self.faults)
                .get(&(document.clone(), blob.clone()))
                .copied()
        }
    }

    impl BlobStore for Breakable {
        fn put_from(
            &self,
            lease: &Lease,
            kind: &str,
            size: u64,
            source: &mut dyn Read,
        ) -> KernelResult<BlobRef> {
            let blob = self.inner.put_from(lease, kind, size, source)?;
            locked(&self.faults).remove(&(lease.document().clone(), blob.clone()));
            Ok(blob)
        }

        fn open(&self, document: &DocumentId, blob: &BlobRef) -> KernelResult<Option<BlobReader>> {
            match self.broken(document, blob) {
                Some(Broken::Corrupt) => Err(BlobFault::Corrupt(blob.clone()).error(document)),
                Some(Broken::Deleted) => {
                    self.inner.open(document, blob)?;
                    Ok(None)
                }
                None => self.inner.open(document, blob),
            }
        }

        fn size(&self, document: &DocumentId, blob: &BlobRef) -> KernelResult<Option<u64>> {
            let size = self.inner.size(document, blob)?;
            Ok(match self.broken(document, blob) {
                Some(Broken::Deleted) => None,
                Some(Broken::Corrupt) | None => size,
            })
        }

        fn list(
            &self,
            document: &DocumentId,
            after: Option<&BlobRef>,
            limit: usize,
        ) -> KernelResult<Vec<BlobRef>> {
            Ok(self
                .inner
                .list(document, after, limit)?
                .into_iter()
                .filter(|blob| !matches!(self.broken(document, blob), Some(Broken::Deleted)))
                .collect())
        }

        fn documents(
            &self,
            after: Option<&DocumentId>,
            limit: usize,
        ) -> KernelResult<Vec<DocumentId>> {
            if limit == 0 {
                return self.inner.documents(after, limit);
            }
            let mut documents = Vec::new();
            for document in self.inner.documents(after, usize::MAX)? {
                if !self.list(&document, None, usize::MAX)?.is_empty() {
                    documents.push(document);
                }
            }
            Ok(documents.into_iter().take(limit).collect())
        }

        fn remove(&self, lease: &Lease, blobs: &[BlobRef]) -> KernelResult<()> {
            self.inner.remove(lease, blobs)
        }

        fn settle(&self, document: &DocumentId, blob: &BlobRef) -> KernelResult<()> {
            self.inner.settle(document, blob)
        }
    }

    #[derive(Default)]
    struct BreakableHarness {
        faults: Faults,
    }

    impl BlobHarness for BreakableHarness {
        fn store(&self, leases: Arc<dyn Leases>, kinds: BlobKinds) -> Box<dyn BlobStore> {
            Box::new(Breakable {
                inner: MemoryBlobStore::new(leases, kinds),
                faults: self.faults.clone(),
            })
        }

        fn entity(&self) -> &str {
            "Log"
        }
    }

    impl BlobBreaker for BreakableHarness {
        fn corrupt(&self, document: &DocumentId, blob: &BlobRef) {
            locked(&self.faults).insert((document.clone(), blob.clone()), Broken::Corrupt);
        }

        fn delete(&self, document: &DocumentId, blob: &BlobRef) {
            locked(&self.faults).insert((document.clone(), blob.clone()), Broken::Deleted);
        }
    }

    crate::blob_store_conformance!(broken = BreakableHarness::default());
    crate::blob_copy_conformance!(
        broken = BreakableHarness::default(),
        to = MemoryBlobHarness { entity: "Log" }
    );
}
