//! Copyright (c) Scott A Dixon
//!
//! A seal storage kept in memory, for Clerkenwell's own tests.

use crate::SealStorage;
use clerkenwell_store::StoreResult;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// The seal and the mark a [`MemorySeals`] keeps.
#[derive(Debug, Default)]
struct Kept {
    seal: Option<Vec<u8>>,
    mark: Option<Vec<u8>>,
}

/// A seal and a mark kept in memory. Clones share them.
#[derive(Debug, Clone, Default)]
pub struct MemorySeals {
    kept: Arc<Mutex<Kept>>,
}

impl MemorySeals {
    fn kept(&self) -> MutexGuard<'_, Kept> {
        self.kept.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Keeps `bytes` in `kept` when `kept` holds `expected`, and returns whether it kept them.
fn swap(kept: &mut Option<Vec<u8>>, expected: Option<&[u8]>, bytes: &[u8]) -> bool {
    let stands = kept.as_deref() == expected;
    if stands {
        *kept = Some(bytes.to_vec());
    }
    stands
}

impl SealStorage for MemorySeals {
    fn seal(&self) -> StoreResult<Option<Vec<u8>>> {
        Ok(self.kept().seal.clone())
    }

    fn compare_and_seal(&self, expected: Option<&[u8]>, bytes: &[u8]) -> StoreResult<bool> {
        Ok(swap(&mut self.kept().seal, expected, bytes))
    }

    fn mark(&self) -> StoreResult<Option<Vec<u8>>> {
        Ok(self.kept().mark.clone())
    }

    fn compare_and_mark(&self, expected: Option<&[u8]>, bytes: &[u8]) -> StoreResult<bool> {
        Ok(swap(&mut self.kept().mark, expected, bytes))
    }

    fn clear_mark(&self, expected: &[u8]) -> StoreResult<bool> {
        let mut kept = self.kept();
        let stands = kept.mark.as_deref() == Some(expected);
        if stands {
            kept.mark = None;
        }
        Ok(stands)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conformance::SealHarness;

    struct MemoryHarness;

    impl SealHarness for MemoryHarness {
        fn seals(&self) -> Box<dyn SealStorage> {
            Box::new(MemorySeals::default())
        }
    }

    crate::seal_storage_conformance!(harness = MemoryHarness);
}
