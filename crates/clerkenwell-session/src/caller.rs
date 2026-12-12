//! Who makes a request of a host, and the connection that carries it.

use std::sync::atomic::{AtomicU64, Ordering};

use clerkenwell_events::Principal;
use serde::{Deserialize, Serialize};

/// A connection that carries requests to a host: a session, or a connection
/// of the application's own that calls the host outside any session. An id
/// serialises as a number, so an application can carry it in a grant's claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ConnectionId(u64);

impl ConnectionId {
    /// An id no other connection in the process has.
    pub fn allocate() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

/// Who makes a request: the principal the host authenticated, and the
/// connection that carries the request, where one does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Caller {
    principal: Principal,
    connection: Option<ConnectionId>,
}

impl Caller {
    /// `principal`, making requests on `connection`.
    pub fn new(principal: Principal, connection: Option<ConnectionId>) -> Self {
        Self {
            principal,
            connection,
        }
    }

    /// The principal every request of the caller is made by.
    pub fn principal(&self) -> &Principal {
        &self.principal
    }

    /// The connection that carries the caller's requests, or `None` when no
    /// connection does.
    pub fn connection(&self) -> Option<ConnectionId> {
        self.connection
    }
}
