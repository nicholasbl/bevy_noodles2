//! TCP and WebSocket adapters for symmetric peer edges.

/// Suggested first raw TCP listener port in the NOODLES2 specification.
pub const N2_TCP_PORT: u16 = 51000;

/// Suggested first WebSocket listener port in the NOODLES2 specification.
pub const N2_WEBSOCKET_PORT: u16 = 53000;

mod discovery;
pub use discovery::{
    N2_DNS_SD_SERVICE, N2DiscoveredPeer, N2DiscoverySettings, discover_tcp_peers, resolve_tcp_peer,
};

use std::{
    io::Cursor,
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use async_net::{TcpListener, TcpStream};
use bevy::{
    asset::{AssetApp, Assets},
    ecs::{
        error::{ContextExt, Result},
        schedule::IntoScheduleConfigs,
    },
    platform::collections::HashMap,
    prelude::{App, Component, Entity, First, Plugin, Resource, World},
    tasks::IoTaskPool,
};
use bytes::{Bytes, BytesMut};
use dashmap::DashMap;
use futures::{AsyncReadExt, AsyncWriteExt, FutureExt, StreamExt};
use futures_lite::future;
use sha2::{Digest, Sha256};
use tungstenite::protocol::WebSocketConfig;

use crate::{
    extension::N2ExtensionRegistry,
    generated::{self, JawRead, JawWrite},
    oob::{OOBAssetResource, OOBContentKey, OOBPayload},
    peer::{
        N2InboundQueue, N2OutboundQueue, N2ParentEndpoint, N2PeerIdentity, N2PeerSet, N2Route,
        N2SessionPhase, N2SessionRole, N2SessionStatus,
    },
};

use discovery::{Advertisement, DiscoveryEndpoint, DiscoveryScope, DiscoveryTransport};

include!("types.rs");
include!("runtime.rs");
include!("handshake.rs");
include!("listeners.rs");
include!("tcp.rs");
include!("websocket.rs");
include!("oob_link.rs");
include!("framing.rs");
include!("tests.rs");
