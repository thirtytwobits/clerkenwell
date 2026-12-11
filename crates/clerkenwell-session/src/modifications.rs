//! The order of the modifications behind an application's projections.
//!
//! A host takes a number from its [`ModificationCounter`] for each
//! modification it saves. Each snapshot reports the number through which
//! it covers those modifications. Later numbers are eligible for delivery.

use std::sync::atomic::{AtomicU64, Ordering};

/// Assigns successive numbers to modifications behind a host's projections.
///
/// The host takes a modification's number while holding whatever keeps a
/// snapshot from reading the data it saves, and reads [`Self::last`] for a
/// snapshot while holding the same, so that a snapshot holds every
/// modification numbered up to the number it reports and none after it.
/// Store-backed projections whose host describes its stores' changes, in
/// [`ProjectionHost::describe_stored`](crate::ProjectionHost::describe_stored),
/// can instead report a lower bound and refresh the value on each
/// announcement.
#[derive(Debug, Default)]
pub struct ModificationCounter {
    last: AtomicU64,
}

impl ModificationCounter {
    /// The next modification's number, which no other modification has.
    pub fn take(&self) -> u64 {
        self.last.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// The number of the last modification taken; 0 before any.
    pub fn last(&self) -> u64 {
        self.last.load(Ordering::SeqCst)
    }
}

/// A snapshot and the number through which it covers all modifications.
#[derive(Debug, Clone, PartialEq)]
pub struct NumberedSnapshot<S> {
    pub snapshot: S,
    pub through: u64,
}

/// A mutation's or command's result, and the number of the modification its
/// updates describe; `None` when they describe none.
#[derive(Debug, Clone, PartialEq)]
pub struct Modified<R> {
    pub result: R,
    pub modification: Option<u64>,
}
