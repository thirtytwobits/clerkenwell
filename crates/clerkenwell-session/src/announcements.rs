//! Changes announced by a host or its stores.

use std::fmt;
use std::sync::{Arc, RwLock};

/// The entities touched by a change, its modification number and the
/// description from which the host builds each subscription's patch.
#[derive(Debug, Clone, PartialEq)]
pub struct Announced<N> {
    pub touches: &'static [&'static str],
    pub modification: u64,
    pub announcement: N,
}

type Listener<N> = Arc<dyn Fn(&Arc<Announced<N>>) + Send + Sync>;

/// An in-process feed of numbered changes. Every listener hears every
/// announcement. Each thread delivers its announcements in the order it makes them.
pub struct AnnouncementFeed<N> {
    listeners: RwLock<Vec<Listener<N>>>,
}

impl<N> Default for AnnouncementFeed<N> {
    fn default() -> Self {
        Self {
            listeners: RwLock::new(Vec::new()),
        }
    }
}

impl<N> AnnouncementFeed<N> {
    /// Adds `listener`, which hears every announcement made from now on. A
    /// listener runs on the announcing thread, so it hands work off rather
    /// than doing it.
    pub fn listen(&self, listener: impl Fn(&Arc<Announced<N>>) + Send + Sync + 'static) {
        self.listeners
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(Arc::new(listener));
    }

    /// Tells every listener that the application changed the entities
    /// `touches` names, saving the modification numbered `modification`, as
    /// `announcement` describes.
    pub fn announce(&self, touches: &'static [&'static str], modification: u64, announcement: N) {
        let announced = Arc::new(Announced {
            touches,
            modification,
            announcement,
        });
        let listeners = self
            .listeners
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        for listener in listeners {
            listener(&announced);
        }
    }
}

impl<N> fmt::Debug for AnnouncementFeed<N> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AnnouncementFeed")
            .field(
                "listeners",
                &self
                    .listeners
                    .read()
                    .map(|listeners| listeners.len())
                    .unwrap_or_default(),
            )
            .finish()
    }
}
