//! `FileBlobStore` holds a bounded part of a blob in memory while it puts the blob from a reader,
//! reads it through a reader and checks it.
//!
//! This binary holds one test, so the allocator it counts serves that test alone.

use std::alloc::{GlobalAlloc, Layout, System};
use std::io::{self, Read};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use clerkenwell_fs_kernel::clock::Moment;
use clerkenwell_fs_kernel::durability::WriteDurability;
use clerkenwell_fs_kernel::leases::{LeaseHolder, Leases, MemoryLeases};
use clerkenwell_fs_kernel::DocumentId;
use clerkenwell_fs_logs::{BlobKind, BlobKinds, BlobStore, DocumentLayout, FileBlobStore, CHUNK};

/// The bytes the process holds allocated, and the most it has held since the count was last
/// reset.
static HELD: AtomicUsize = AtomicUsize::new(0);
static MOST: AtomicUsize = AtomicUsize::new(0);

/// The system allocator, counting the bytes it holds.
struct Counting;

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the layout is the caller's, passed to the system allocator unchanged.
        let allocated = unsafe { System.alloc(layout) };
        if !allocated.is_null() {
            let held = HELD.fetch_add(layout.size(), Ordering::SeqCst) + layout.size();
            MOST.fetch_max(held, Ordering::SeqCst);
        }
        allocated
    }

    unsafe fn dealloc(&self, allocated: *mut u8, layout: Layout) {
        // SAFETY: the pointer and layout are the caller's, from an allocation this allocator made.
        unsafe { System.dealloc(allocated, layout) };
        HELD.fetch_sub(layout.size(), Ordering::SeqCst);
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// The most bytes held at once while `run` runs, beyond what was held when it began.
fn most_held_during<T>(run: impl FnOnce() -> T) -> (T, usize) {
    let before = HELD.load(Ordering::SeqCst);
    MOST.store(before, Ordering::SeqCst);
    let ran = run();
    (ran, MOST.load(Ordering::SeqCst) - before)
}

/// A source of `left` bytes, which it makes as it gives them.
struct Generated {
    left: u64,
}

impl Read for Generated {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let given = buffer
            .len()
            .min(usize::try_from(self.left).unwrap_or(usize::MAX));
        for (at, byte) in buffer[..given].iter_mut().enumerate() {
            *byte = ((self.left as usize + at) % 251) as u8;
        }
        self.left -= given as u64;
        Ok(given)
    }
}

/// The size of the blob the test writes, 32 MiB.
const SIZE: u64 = 32 * 1024 * 1024;

/// The most the test allows the store to hold at once, beyond what was held before: less than two
/// of the store's chunks, so the store holds no more than one chunk of the blob. The rest of the
/// bound covers the paths, names and file handles an operation allocates.
const BOUND: usize = 2 * CHUNK;

// A put of a 32 MiB blob from a reader that makes its bytes as it gives them, a read of it through
// a reader into a sink, and a check of it, each hold no more than one chunk of the blob in memory.
// The test measures the most bytes the process holds allocated during each operation, beyond what
// it held when the operation began, through a counting global allocator.
#[test]
fn a_file_store_holds_a_bounded_part_of_a_blob_it_puts_reads_and_checks() {
    let root = tempfile::tempdir().unwrap();
    let layout = Arc::new(
        DocumentLayout::open(root.path())
            .unwrap()
            .with_entity("Note", std::iter::empty::<&str>())
            .unwrap(),
    );
    let leases = Arc::new(MemoryLeases::new(Duration::from_secs(60), || {
        Moment::ORIGIN
    }));
    let kinds = BlobKinds::new([BlobKind::new("recording", "wav").unwrap()]).unwrap();
    let store = FileBlobStore::new(layout, WriteDurability::System, leases.clone(), kinds).unwrap();
    let document = DocumentId::new("Note", "a");
    let lease = leases
        .acquire(&document, &LeaseHolder::new("test"))
        .unwrap()
        .unwrap();

    let (blob, putting) = most_held_during(|| {
        store
            .put_from(&lease, "recording", SIZE, &mut Generated { left: SIZE })
            .unwrap()
    });
    let (copied, reading) = most_held_during(|| {
        let mut reader = store.open(&document, &blob).unwrap().unwrap();
        io::copy(&mut reader, &mut io::sink()).unwrap()
    });
    let (faults, checking) = most_held_during(|| store.check(&document, &[blob]).unwrap());

    assert_eq!(copied, SIZE);
    assert_eq!(faults, []);
    assert!(putting < BOUND, "a put held {putting} bytes");
    assert!(reading < BOUND, "a read held {reading} bytes");
    assert!(checking < BOUND, "a check held {checking} bytes");
}
