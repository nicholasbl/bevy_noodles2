#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::path::PathBuf;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

/// Per-transport active-connection counter.
#[derive(Clone)]
pub(crate) struct ConnectionLimiter {
    active: Arc<AtomicUsize>,
    limit: usize,
}

impl ConnectionLimiter {
    pub(crate) fn new(limit: usize) -> Self {
        Self {
            active: Arc::new(AtomicUsize::new(0)),
            limit,
        }
    }

    pub(crate) fn try_acquire(&self) -> Option<ConnectionPermit> {
        self.active
            .try_update(Ordering::AcqRel, Ordering::Acquire, |active| {
                (active < self.limit).then_some(active + 1)
            })
            .ok()?;

        Some(ConnectionPermit {
            active: self.active.clone(),
        })
    }
}

/// RAII permit returned by [`ConnectionLimiter`].
pub(crate) struct ConnectionPermit {
    active: Arc<AtomicUsize>,
}

impl Drop for ConnectionPermit {
    fn drop(&mut self) {
        self.active.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Transport types
#[derive(Debug, Clone, Eq, PartialEq, Hash)]
pub enum Transport {
    /// Length-prefixed binary messages over TCP.
    Tcp {
        address: String,
        connection_limit: usize,
    },
    /// Binary WebSocket messages over plain TCP (no TLS termination).
    Websockets {
        address: String,
        connection_limit: usize,
    },
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    /// Length-prefixed binary messages over a Unix-domain socket.
    Unix {
        path: Option<PathBuf>,
        connection_limit: usize,
    },
}

/// Tracking for transport status
pub(crate) enum TransportStatus {
    Started(Transport),
    Available(Transport),
    Closed(Transport),
}
