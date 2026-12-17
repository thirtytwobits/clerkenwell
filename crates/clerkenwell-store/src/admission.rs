//! Whether a store admits writes. Every clone of a store's service shares
//! one admission, and each operation that writes to the store's storage
//! holds its admission from before its first write until after its last.

use crate::{StoreError, StoreResult};
use std::collections::HashMap;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::ThreadId;

/// Why a store does not admit a write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Closed {
    /// The store is being prepared for close, and may admit writes again.
    Closing,
    /// The store was released, and admits no write again.
    Released,
}

#[derive(Debug, Default)]
struct Admitting {
    closed: Option<Closed>,
    /// How many admissions each thread holds. A thread that holds one is
    /// given another whatever the store admits, so an operation that began
    /// before the store closed finishes.
    writing: HashMap<ThreadId, usize>,
}

/// Whether a store admits writes, and which threads are writing.
#[derive(Debug, Default)]
pub(crate) struct Admission {
    admitting: Mutex<Admitting>,
    idle: Condvar,
}

/// A write operation's admission to its store, held until the operation
/// ends.
#[derive(Debug)]
pub(crate) struct Admitted<'a>(&'a Admission);

impl Admission {
    fn admitting(&self) -> MutexGuard<'_, Admitting> {
        self.admitting
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Admits a write operation of the calling thread, or refuses it as
    /// `collaboration_store_closing` or `collaboration_store_released`.
    pub(crate) fn admit(&self) -> StoreResult<Admitted<'_>> {
        let mut admitting = self.admitting();
        let thread = std::thread::current().id();
        if let Some(held) = admitting.writing.get_mut(&thread) {
            *held += 1;
            return Ok(Admitted(self));
        }
        let refused = |code: &str, message: &str| {
            StoreError::conflict(message).with_data(serde_json::json!({ "code": code }))
        };
        match admitting.closed {
            None => {
                admitting.writing.insert(thread, 1);
                Ok(Admitted(self))
            }
            Some(Closed::Closing) => Err(refused(
                "collaboration_store_closing",
                "The store is being prepared for close and does not accept a write.",
            )),
            Some(Closed::Released) => Err(refused(
                "collaboration_store_released",
                "The store was released and does not accept a write.",
            )),
        }
    }

    /// Stops admitting writes, and returns once every operation admitted
    /// before has ended. The calling thread holds no admission.
    pub(crate) fn close(&self) {
        let mut admitting = self.admitting();
        admitting.closed = Some(Closed::Closing);
        let _idle = self
            .idle
            .wait_while(admitting, |admitting| !admitting.writing.is_empty())
            .unwrap_or_else(PoisonError::into_inner);
    }

    /// Admits writes again, unless the store was released.
    pub(crate) fn reopen(&self) {
        let mut admitting = self.admitting();
        if admitting.closed == Some(Closed::Closing) {
            admitting.closed = None;
        }
    }

    /// Admits no write again.
    pub(crate) fn release(&self) {
        self.admitting().closed = Some(Closed::Released);
    }
}

impl Drop for Admitted<'_> {
    fn drop(&mut self) {
        let mut admitting = self.0.admitting();
        let thread = std::thread::current().id();
        if let Some(held) = admitting.writing.get_mut(&thread) {
            *held -= 1;
            if *held == 0 {
                admitting.writing.remove(&thread);
                self.0.idle.notify_all();
            }
        }
    }
}
