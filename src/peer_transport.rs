//! TCP and WebSocket adapters for symmetric peer edges.

use std::{
    io::Cursor,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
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
use tungstenite::protocol::WebSocketConfig;

use crate::{
    extension::N2ExtensionRegistry,
    generated::{self, JawRead, JawWrite},
    oob::{OOBAssetResource, OOBContentKey, OOBPayload},
    peer::{
        N2InboundQueue, N2OutboundQueue, N2ParentEndpoint, N2PeerIdentity, N2PeerSet,
        N2SessionRole, N2SessionStatus,
    },
};

const MAX_MAIN_MESSAGE: usize = 1 << 28;
const EDGE_QUEUE_CAPACITY: usize = 64;
const MAX_MESSAGES_PER_FRAME: usize = 256;

#[derive(Resource, Clone, Debug)]
pub struct N2OobSettings {
    pub max_payload_bytes: u64,
    pub max_fetched_cache_bytes: u64,
    pub max_pending_records_per_edge: usize,
    pub max_concurrent_fetches_per_edge: usize,
}

#[derive(Resource, Default)]
struct OobFetchRegistry {
    outstanding: HashMap<OOBContentKey, (Entity, u32)>,
    fetched_bytes: u64,
}

impl Default for N2OobSettings {
    fn default() -> Self {
        Self {
            max_payload_bytes: 512 * 1024 * 1024,
            max_fetched_cache_bytes: 2 * 1024 * 1024 * 1024,
            max_pending_records_per_edge: 64,
            max_concurrent_fetches_per_edge: 16,
        }
    }
}

#[derive(Clone, Debug)]
pub struct N2TcpListener {
    pub main_address: String,
    pub oob_address: String,
}

#[derive(Clone, Debug)]
pub struct N2WebSocketListener {
    pub main_address: String,
    pub oob_address: String,
    pub oob_path: String,
}

#[derive(Resource, Clone, Debug, Default, Eq, PartialEq)]
pub struct N2TransportStatus {
    pub connected_edges: usize,
    pub pending_oob_fetches: usize,
    pub pending_oob_records: usize,
    pub fetched_oob_bytes: u64,
    pub last_error: Option<String>,
}

/// Optional child listeners plus the always-available parent connector.
#[derive(Default)]
pub struct N2TransportPlugin {
    tcp: Vec<N2TcpListener>,
    websocket: Vec<N2WebSocketListener>,
}

impl N2TransportPlugin {
    pub fn with_tcp(mut self, main: impl Into<String>, oob: impl Into<String>) -> Self {
        self.tcp.push(N2TcpListener {
            main_address: main.into(),
            oob_address: oob.into(),
        });
        self
    }

    pub fn with_websocket(
        mut self,
        main: impl Into<String>,
        oob: impl Into<String>,
        oob_path: impl Into<String>,
    ) -> Self {
        let oob_path = oob_path.into();
        assert!(
            oob_path.starts_with('/') && !oob_path.as_bytes().contains(&0),
            "OOB WebSocket path must be an absolute, NUL-free path"
        );
        self.websocket.push(N2WebSocketListener {
            main_address: main.into(),
            oob_address: oob.into(),
            oob_path,
        });
        self
    }
}

#[derive(Component)]
struct TransportEdge {
    parent: bool,
    tx: async_channel::Sender<Bytes>,
    rx: async_channel::Receiver<Bytes>,
    oob_ready: bool,
    oob: Option<OobLink>,
    live: bool,
    held: std::collections::VecDeque<PendingMainRecord>,
    outstanding: HashMap<OOBContentKey, u32>,
    next_request_id: u32,
}

struct PendingMainRecord {
    bytes: Bytes,
    requirements: Vec<(generated::OOBContent, u64)>,
}

struct OobLink {
    tx: async_channel::Sender<OobOutgoing>,
    rx: async_channel::Receiver<OobIncoming>,
}

enum OobOutgoing {
    Control(generated::OOBMessage),
    Success(generated::OOBFetchSuccess, Bytes),
}

enum OobIncoming {
    Fetched(generated::OOBFetchSuccess, Bytes),
    Failed(generated::OOBFetchFailure),
}

enum TransportEvent {
    ServerEdge {
        id: u64,
        introduction: generated::Introduction,
        endpoints: generated::OOBEndpoints,
        token: [u8; 32],
        reply: async_channel::Sender<Result<generated::IntroductionReply>>,
        tx: async_channel::Sender<Bytes>,
        rx: async_channel::Receiver<Bytes>,
    },
    ParentEdge {
        id: u64,
        tx: async_channel::Sender<Bytes>,
        rx: async_channel::Receiver<Bytes>,
        oob: OobLink,
    },
    OobReady(u64, OobLink),
    Closed(u64),
    Failed(String),
}

#[derive(Resource)]
struct TransportBridge {
    events: async_channel::Receiver<TransportEvent>,
    event_tx: async_channel::Sender<TransportEvent>,
    edge_by_id: HashMap<u64, Entity>,
    client_endpoint: Option<N2ParentEndpoint>,
}

impl Plugin for N2TransportPlugin {
    fn build(&self, app: &mut App) {
        app.init_asset::<OOBPayload>()
            .init_resource::<OOBAssetResource>()
            .init_resource::<N2OobSettings>();
        let cache = app.world().resource::<OOBAssetResource>().shared();
        let (event_tx, events) = async_channel::bounded(EDGE_QUEUE_CAPACITY);
        let tokens = Arc::new(DashMap::new());
        let next_id = Arc::new(AtomicU64::new(1));

        for config in self.tcp.clone() {
            let tx = event_tx.clone();
            let tokens = tokens.clone();
            let next_id = next_id.clone();
            let cache = cache.clone();
            IoTaskPool::get()
                .spawn(async move {
                    if let Err(error) =
                        run_tcp_listeners(config, tx.clone(), tokens, next_id, cache).await
                    {
                        let _ = tx.send(TransportEvent::Failed(error.to_string())).await;
                    }
                })
                .detach();
        }
        for config in self.websocket.clone() {
            let tx = event_tx.clone();
            let tokens = tokens.clone();
            let next_id = next_id.clone();
            let cache = cache.clone();
            IoTaskPool::get()
                .spawn(async move {
                    if let Err(error) =
                        run_websocket_listeners(config, tx.clone(), tokens, next_id, cache).await
                    {
                        let _ = tx.send(TransportEvent::Failed(error.to_string())).await;
                    }
                })
                .detach();
        }

        app.insert_resource(TransportBridge {
            events,
            event_tx,
            edge_by_id: HashMap::default(),
            client_endpoint: None,
        })
        .init_resource::<N2TransportStatus>()
        .init_resource::<OobFetchRegistry>()
        .add_systems(First, pump_transport.in_set(N2PeerSet::Transport));
    }
}

fn pump_transport(world: &mut World) -> Result<()> {
    launch_parent_if_changed(world)?;
    for _ in 0..MAX_MESSAGES_PER_FRAME {
        let event = match world.resource::<TransportBridge>().events.try_recv() {
            Ok(event) => event,
            Err(_) => break,
        };
        match event {
            TransportEvent::ServerEdge {
                id,
                introduction,
                endpoints,
                token,
                reply,
                tx,
                rx,
            } => {
                let status = *world.resource::<N2SessionStatus>();
                let result = (|| -> Result<_> {
                    let parent_node = status
                        .local_node
                        .context("cannot accept a child before joining a session")?;
                    if introduction.header.protocol_version != generated::PROTOCOL_VERSION {
                        return Err("child protocol version does not match".into());
                    }
                    let capabilities = world
                        .resource::<N2ExtensionRegistry>()
                        .extensions()
                        .map(|id| generated::ExtensionID { id })
                        .collect::<Vec<_>>();
                    Ok(generated::IntroductionReply {
                        header: generated::IntroductionHeader {
                            protocol_version: generated::PROTOCOL_VERSION,
                            name: generated::PreambleName(b"bevy-noodles2".to_vec()),
                            capabilities: generated::PreambleCaps(capabilities.clone()),
                        },
                        parent_node: generated::NodeID { id: parent_node },
                        session_capabilities: generated::PreambleCaps(capabilities),
                        oob_assets: generated::OOBAssetChannel {
                            endpoints,
                            token: generated::OOBLinkToken {
                                bytes: generated::SHA256Digest(token),
                            },
                        },
                    })
                })();
                let accepted = result.is_ok();
                let _ = reply.try_send(result);
                if accepted {
                    let entity = world
                        .spawn(TransportEdge {
                            parent: false,
                            tx,
                            rx,
                            oob_ready: false,
                            oob: None,
                            live: false,
                            held: std::collections::VecDeque::new(),
                            outstanding: HashMap::default(),
                            next_request_id: 0,
                        })
                        .id();
                    world
                        .resource_mut::<TransportBridge>()
                        .edge_by_id
                        .insert(id, entity);
                    world.resource_mut::<N2TransportStatus>().connected_edges += 1;
                }
            }
            TransportEvent::ParentEdge { id, tx, rx, oob } => {
                let entity = world
                    .spawn(TransportEdge {
                        parent: true,
                        tx,
                        rx,
                        oob_ready: true,
                        oob: Some(oob),
                        live: true,
                        held: std::collections::VecDeque::new(),
                        outstanding: HashMap::default(),
                        next_request_id: 0,
                    })
                    .id();
                world
                    .resource_mut::<TransportBridge>()
                    .edge_by_id
                    .insert(id, entity);
                world.resource_mut::<N2TransportStatus>().connected_edges += 1;
            }
            TransportEvent::OobReady(id, link) => {
                if let Some(entity) = world
                    .resource::<TransportBridge>()
                    .edge_by_id
                    .get(&id)
                    .copied()
                {
                    if let Some(mut edge) = world.get_mut::<TransportEdge>(entity) {
                        edge.oob_ready = true;
                        edge.oob = Some(link);
                    }
                }
            }
            TransportEvent::Closed(id) => {
                if let Some(entity) = world
                    .resource_mut::<TransportBridge>()
                    .edge_by_id
                    .remove(&id)
                {
                    world
                        .resource_mut::<OobFetchRegistry>()
                        .outstanding
                        .retain(|_, (edge, _)| *edge != entity);
                    world.despawn(entity);
                    let mut status = world.resource_mut::<N2TransportStatus>();
                    status.connected_edges = status.connected_edges.saturating_sub(1);
                }
            }
            TransportEvent::Failed(error) => {
                bevy::log::warn!("NOODLES2 transport: {error}");
                world.resource_mut::<N2TransportStatus>().last_error = Some(error);
            }
        }
    }

    let entities: Vec<Entity> = world
        .query_filtered::<Entity, bevy::ecs::query::With<TransportEdge>>()
        .iter(world)
        .collect();
    for entity in entities {
        let mut oob_events = Vec::new();
        let mut received = Vec::new();
        {
            let edge = world.get::<TransportEdge>(entity).unwrap();
            if let Some(oob) = &edge.oob {
                for _ in 0..MAX_MESSAGES_PER_FRAME {
                    match oob.rx.try_recv() {
                        Ok(event) => oob_events.push(event),
                        Err(_) => break,
                    }
                }
            }
            for _ in 0..MAX_MESSAGES_PER_FRAME {
                match edge.rx.try_recv() {
                    Ok(bytes) => received.push(bytes),
                    Err(_) => break,
                }
            }
        }
        let mut failed = None;
        for event in oob_events {
            match event {
                OobIncoming::Fetched(success, bytes) => {
                    let content = success.content;
                    let key = OOBContentKey::from(&content);
                    let request_id = success.request_id;
                    let destination = success.destination.id;
                    let expected = world
                        .get::<TransportEdge>(entity)
                        .and_then(|edge| edge.outstanding.get(&key))
                        .copied();
                    if expected != Some(request_id)
                        || Some(destination) != world.resource::<N2SessionStatus>().local_node
                    {
                        failed = Some("unsolicited or misrouted OOB success".into());
                        continue;
                    }
                    let cache_limit = world.resource::<N2OobSettings>().max_fetched_cache_bytes;
                    let fetched = world.resource::<OobFetchRegistry>().fetched_bytes;
                    if fetched.saturating_add(content.byte_size) > cache_limit {
                        failed = Some("OOB fetched-content cache limit exceeded".into());
                        continue;
                    }
                    let verified = world.resource_scope(
                        |world, mut cache: bevy::prelude::Mut<OOBAssetResource>| {
                            let mut payloads = world.resource_mut::<Assets<OOBPayload>>();
                            cache.insert_verified(&mut payloads, &content, bytes)
                        },
                    );
                    if let Err(error) = verified {
                        failed = Some(error.to_string());
                        continue;
                    }
                    world
                        .get_mut::<TransportEdge>(entity)
                        .unwrap()
                        .outstanding
                        .remove(&key);
                    world
                        .resource_mut::<OobFetchRegistry>()
                        .outstanding
                        .remove(&key);
                    world.resource_mut::<OobFetchRegistry>().fetched_bytes =
                        fetched.saturating_add(content.byte_size);
                }
                OobIncoming::Failed(failure) => {
                    let key = OOBContentKey::from(&failure.content);
                    let expected = world
                        .get::<TransportEdge>(entity)
                        .and_then(|edge| edge.outstanding.get(&key))
                        .copied();
                    if expected != Some(failure.request_id) {
                        failed = Some("unsolicited OOB failure".into());
                    } else {
                        failed = Some(String::from_utf8_lossy(&failure.reason.0).into_owned());
                    }
                    world
                        .resource_mut::<OobFetchRegistry>()
                        .outstanding
                        .remove(&key);
                }
            }
        }
        if let Some(reason) = failed {
            world.resource_mut::<N2TransportStatus>().last_error = Some(format!(
                "required OOB fetch failed on edge {entity}: {reason}"
            ));
            world
                .resource_mut::<OobFetchRegistry>()
                .outstanding
                .retain(|_, (edge, _)| *edge != entity);
            world.despawn(entity);
            continue;
        }
        for bytes in received {
            let requirements = main_oob_requirements(&bytes)?;
            let limit = world
                .resource::<N2OobSettings>()
                .max_pending_records_per_edge;
            let edge = &mut *world.get_mut::<TransportEdge>(entity).unwrap();
            if edge.held.len() >= limit {
                return Err("OOB pending main-record limit exceeded".into());
            }
            edge.held.push_back(PendingMainRecord {
                bytes,
                requirements,
            });
        }
        drive_edge_queue(world, entity)?;
    }

    let frames: Vec<_> = world.resource_mut::<N2OutboundQueue>().drain().collect();
    for frame in frames {
        let targets: Vec<Entity> = world
            .query_filtered::<Entity, bevy::ecs::query::With<TransportEdge>>()
            .iter(world)
            .filter(|entity| frame.target_edge.is_none_or(|target| target == *entity))
            .filter(|entity| frame.exclude_edge != Some(*entity))
            .collect();
        for entity in targets {
            let edge_live = world.get::<TransportEdge>(entity).unwrap().live;
            let tag = frame.bytes.first().copied();
            let membership_message = matches!(tag, Some(2 | 3 | 5));
            if frame.target_edge.is_none() && !edge_live && !membership_message {
                continue;
            }
            if world
                .get::<TransportEdge>(entity)
                .unwrap()
                .tx
                .try_send(Bytes::copy_from_slice(&frame.bytes))
                .is_err()
            {
                world.despawn(entity);
            } else if frame.target_edge == Some(entity) && tag == Some(8) {
                world.get_mut::<TransportEdge>(entity).unwrap().live = true;
            }
        }
    }
    let pending_oob_records = world
        .query::<&TransportEdge>()
        .iter(world)
        .map(|edge| {
            edge.held
                .iter()
                .filter(|record| !record.requirements.is_empty())
                .count()
        })
        .sum();
    let (pending_oob_fetches, fetched_oob_bytes) = {
        let fetches = world.resource::<OobFetchRegistry>();
        (fetches.outstanding.len(), fetches.fetched_bytes)
    };
    let mut status = world.resource_mut::<N2TransportStatus>();
    status.pending_oob_fetches = pending_oob_fetches;
    status.pending_oob_records = pending_oob_records;
    status.fetched_oob_bytes = fetched_oob_bytes;
    Ok(())
}

fn is_join_request(bytes: &[u8]) -> Result<bool> {
    let mut cursor = Cursor::new(bytes);
    Ok(matches!(
        generated::MainSequenceMessage::jaw_read(&mut cursor)?,
        generated::MainSequenceMessage::JoinRequest(_)
    ))
}

fn main_oob_requirements(bytes: &[u8]) -> Result<Vec<(generated::OOBContent, u64)>> {
    let mut cursor = Cursor::new(bytes);
    let message = generated::MainSequenceMessage::jaw_read(&mut cursor)?;
    if cursor.position() != bytes.len() as u64 {
        return Err("trailing main-sequence bytes while scanning OOB dependencies".into());
    }
    let content = match message {
        generated::MainSequenceMessage::ContentBatch(batch) => batch.content.0,
        generated::MainSequenceMessage::SnapshotBatch(batch) => batch.content.0,
        _ => return Ok(Vec::new()),
    };
    let mut requirements = Vec::new();
    for operation in content {
        let generated::ContentMessage::ModifyAsset(modify) = operation else {
            continue;
        };
        let asset_type = modify.an_asset.asset_type;
        if asset_type.extension.id != generated::EXTENSION_CORE
            || asset_type.identifier != generated::CORE_ASSET_BUFFER
        {
            continue;
        }
        let mut reader = Cursor::new(modify.content.0.as_slice());
        let buffer = generated::BufferAsset::jaw_read(&mut reader)?;
        if reader.position() != modify.content.0.len() as u64 {
            return Err("trailing bytes in OOB-backed BufferAsset".into());
        }
        if let generated::BufferSource::OOB(content) = buffer.source {
            requirements.push((content, modify.an_asset.asset_id.id));
        }
    }
    requirements.sort_by_key(|(content, _)| (content.byte_size, content.sha256.0));
    requirements.dedup_by_key(|(content, _)| (content.byte_size, content.sha256.0));
    Ok(requirements)
}

fn oob_is_cached(world: &World, content: &generated::OOBContent) -> bool {
    world
        .resource::<OOBAssetResource>()
        .contains(world.resource::<Assets<OOBPayload>>(), content)
}

fn drive_edge_queue(world: &mut World, entity: Entity) -> Result<()> {
    loop {
        let Some(front) = world
            .get::<TransportEdge>(entity)
            .and_then(|edge| edge.held.front())
        else {
            return Ok(());
        };
        let is_join = is_join_request(&front.bytes)?;
        let ready = world.get::<TransportEdge>(entity).unwrap().oob_ready;
        if is_join && !ready {
            return Ok(());
        }

        let missing: Vec<_> = front
            .requirements
            .iter()
            .filter(|(content, _)| !oob_is_cached(world, content))
            .cloned()
            .collect();
        if missing.is_empty() {
            let record = world
                .get_mut::<TransportEdge>(entity)
                .unwrap()
                .held
                .pop_front()
                .unwrap();
            world
                .resource_mut::<N2InboundQueue>()
                .push(entity, record.bytes.to_vec());
            continue;
        }

        let settings = world.resource::<N2OobSettings>().clone();
        let Some(local) = world.resource::<N2SessionStatus>().local_node else {
            // A preceding PeerJoined record may be waiting in the peer apply
            // stage of this same frame. Preserve the FIFO and retry next frame.
            return Ok(());
        };
        for (content, asset_id) in missing {
            if content.byte_size > settings.max_payload_bytes {
                return Err("OOB payload exceeds the configured size limit".into());
            }
            let key = OOBContentKey::from(&content);
            if world
                .resource::<OobFetchRegistry>()
                .outstanding
                .contains_key(&key)
            {
                continue;
            }
            let already = world
                .get::<TransportEdge>(entity)
                .unwrap()
                .outstanding
                .contains_key(&key);
            if already {
                continue;
            }
            if world
                .get::<TransportEdge>(entity)
                .unwrap()
                .outstanding
                .len()
                >= settings.max_concurrent_fetches_per_edge
            {
                return Ok(());
            }
            let allocator = (asset_id >> 32) as u32;
            let destination = world
                .resource::<crate::peer::N2Ownership>()
                .current_owner(allocator, world.resource::<crate::peer::N2SessionRoster>())
                .unwrap_or(allocator);
            let edge = &mut *world.get_mut::<TransportEdge>(entity).unwrap();
            let request_id = edge.next_request_id;
            edge.next_request_id = edge.next_request_id.wrapping_add(1);
            let oob = edge.oob.as_ref().context("OOB link is not available")?;
            oob.tx
                .try_send(OobOutgoing::Control(generated::OOBMessage::FetchRequest(
                    generated::OOBFetchRequest {
                        source: generated::NodeID { id: local },
                        destination: generated::NodeID { id: destination },
                        request_id,
                        content: content.clone(),
                    },
                )))?;
            edge.outstanding.insert(key, request_id);
            world
                .resource_mut::<OobFetchRegistry>()
                .outstanding
                .insert(key, (entity, request_id));
        }
        return Ok(());
    }
}

fn launch_parent_if_changed(world: &mut World) -> Result<()> {
    let endpoint = match world.resource::<N2SessionRole>() {
        N2SessionRole::Bookkeeper => None,
        N2SessionRole::Join { parent } => Some(parent.clone()),
    };
    if world.resource::<TransportBridge>().client_endpoint == endpoint {
        return Ok(());
    }
    let old_parent_edges: Vec<Entity> = world
        .query_filtered::<Entity, bevy::ecs::query::With<TransportEdge>>()
        .iter(world)
        .filter(|entity| {
            world
                .get::<TransportEdge>(*entity)
                .is_some_and(|edge| edge.parent)
        })
        .collect();
    for entity in old_parent_edges {
        world
            .resource_mut::<OobFetchRegistry>()
            .outstanding
            .retain(|_, (edge, _)| *edge != entity);
        world.despawn(entity);
        world
            .resource_mut::<TransportBridge>()
            .edge_by_id
            .retain(|_, mapped| *mapped != entity);
        let mut status = world.resource_mut::<N2TransportStatus>();
        status.connected_edges = status.connected_edges.saturating_sub(1);
    }
    world.resource_mut::<TransportBridge>().client_endpoint = endpoint.clone();
    let Some(endpoint) = endpoint else {
        return Ok(());
    };
    let identity = world.resource::<N2PeerIdentity>().clone();
    let capabilities = world
        .resource::<N2ExtensionRegistry>()
        .extensions()
        .collect::<Vec<_>>();
    let cache = world.resource::<OOBAssetResource>().shared();
    let events = world.resource::<TransportBridge>().event_tx.clone();
    IoTaskPool::get()
        .spawn(async move {
            if let Err(error) =
                run_parent(endpoint, identity, capabilities, events.clone(), cache).await
            {
                let _ = events.send(TransportEvent::Failed(error.to_string())).await;
            }
        })
        .detach();
    Ok(())
}

fn introduction(name: &str, capabilities: &[u16]) -> generated::PreMessage {
    generated::PreMessage::Introduction(generated::Introduction {
        header: generated::IntroductionHeader {
            protocol_version: generated::PROTOCOL_VERSION,
            name: generated::PreambleName(name.as_bytes().to_vec()),
            capabilities: generated::PreambleCaps(
                capabilities
                    .iter()
                    .map(|id| generated::ExtensionID { id: *id })
                    .collect(),
            ),
        },
    })
}

fn join_request(
    identity: &N2PeerIdentity,
    parent: u32,
    capabilities: &[u16],
) -> generated::MainSequenceMessage {
    let bytes = identity.uuid;
    generated::MainSequenceMessage::JoinRequest(generated::JoinRequest {
        uuid: generated::UUID {
            a: u32::from_le_bytes(bytes[0..4].try_into().unwrap()),
            b: u32::from_le_bytes(bytes[4..8].try_into().unwrap()),
            c: u32::from_le_bytes(bytes[8..12].try_into().unwrap()),
            d: u32::from_le_bytes(bytes[12..16].try_into().unwrap()),
        },
        parent_node: generated::NodeID { id: parent },
        name: generated::PeerName(identity.name.as_bytes().to_vec()),
        capabilities: generated::SessionExtensionList(
            capabilities
                .iter()
                .map(|id| generated::ExtensionID { id: *id })
                .collect(),
        ),
    })
}

fn validate_parent_reply(reply: &generated::IntroductionReply, supported: &[u16]) -> Result<()> {
    if reply.header.protocol_version != generated::PROTOCOL_VERSION {
        return Err("parent protocol version does not match".into());
    }
    if reply.oob_assets.endpoints.0.is_empty() {
        return Err("parent advertised no mandatory OOB endpoint".into());
    }
    for required in &reply.session_capabilities.0 {
        let required = required.id;
        if !supported.contains(&required) {
            return Err("peer does not support the complete session extension set".into());
        }
    }
    Ok(())
}

async fn run_parent(
    endpoint: N2ParentEndpoint,
    identity: N2PeerIdentity,
    capabilities: Vec<u16>,
    events: async_channel::Sender<TransportEvent>,
    cache: Arc<DashMap<OOBContentKey, std::sync::Weak<Bytes>>>,
) -> Result<()> {
    match endpoint {
        N2ParentEndpoint::Tcp { address } => {
            run_parent_tcp(address, identity, capabilities, events, cache).await
        }
        N2ParentEndpoint::WebSocket { url } => {
            run_parent_websocket(url, identity, capabilities, events, cache).await
        }
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        N2ParentEndpoint::Unix { .. } => Err("Unix peer transport is not implemented yet".into()),
    }
}

async fn run_parent_tcp(
    address: String,
    identity: N2PeerIdentity,
    capabilities: Vec<u16>,
    events: async_channel::Sender<TransportEvent>,
    cache: Arc<DashMap<OOBContentKey, std::sync::Weak<Bytes>>>,
) -> Result<()> {
    let mut stream = TcpStream::connect(&address)
        .await
        .with_context(|| format!("connecting to parent {address}"))?;
    write_tcp_value(&mut stream, &introduction(&identity.name, &capabilities)).await?;
    let reply: generated::PreMessage = read_tcp_value(&mut stream)
        .await?
        .context("parent closed before introduction reply")?;
    let generated::PreMessage::IntroductionReply(reply) = reply else {
        return Err("parent sent an invalid introduction reply".into());
    };
    validate_parent_reply(&reply, &capabilities)?;
    let oob = connect_oob_tcp(&address, &reply.oob_assets, cache).await?;
    let mut join = Vec::new();
    join_request(&identity, reply.parent_node.id, &capabilities).jaw_write(&mut join)?;
    write_tcp_frame(&mut stream, &join).await?;
    register_tcp_edge(stream, events, oob).await
}

async fn connect_oob_tcp(
    main_address: &str,
    channel: &generated::OOBAssetChannel,
    cache: Arc<DashMap<OOBContentKey, std::sync::Weak<Bytes>>>,
) -> Result<OobLink> {
    let endpoint = channel
        .endpoints
        .0
        .iter()
        .find_map(|endpoint| match endpoint {
            generated::OOBEndpoint::TCP(value) => Some(value.port),
            _ => None,
        })
        .context("parent did not advertise a TCP OOB endpoint")?;
    let oob_address = if let Ok(main) = main_address.parse::<std::net::SocketAddr>() {
        std::net::SocketAddr::new(main.ip(), endpoint).to_string()
    } else {
        let host = main_address
            .rsplit_once(':')
            .map(|(host, _)| host)
            .context("TCP parent address has no port")?;
        format!("{host}:{endpoint}")
    };
    let mut stream = TcpStream::connect(oob_address).await?;
    write_tcp_value(
        &mut stream,
        &generated::OOBMessage::LinkIntroduction(generated::OOBLinkIntroduction {
            token: channel.token.clone(),
        }),
    )
    .await?;
    Ok(start_tcp_oob_link(stream, cache))
}

async fn register_tcp_edge(
    stream: TcpStream,
    events: async_channel::Sender<TransportEvent>,
    oob: OobLink,
) -> Result<()> {
    let id = u64::MAX;
    let (tx, outgoing) = async_channel::bounded(EDGE_QUEUE_CAPACITY);
    let (incoming, rx) = async_channel::bounded(EDGE_QUEUE_CAPACITY);
    events
        .send(TransportEvent::ParentEdge { id, tx, rx, oob })
        .await?;
    let reader = tcp_reader(stream.clone(), incoming);
    let writer = tcp_writer(stream, outgoing);
    let result = future::race(reader, writer).await;
    let _ = events.send(TransportEvent::Closed(id)).await;
    result
}

async fn run_tcp_listeners(
    config: N2TcpListener,
    events: async_channel::Sender<TransportEvent>,
    tokens: Arc<DashMap<[u8; 32], u64>>,
    next_id: Arc<AtomicU64>,
    cache: Arc<DashMap<OOBContentKey, std::sync::Weak<Bytes>>>,
) -> Result<()> {
    let main = TcpListener::bind(&config.main_address).await?;
    let oob = TcpListener::bind(&config.oob_address).await?;
    let port = oob.local_addr()?.port();
    let main_loop = async {
        loop {
            let (stream, _) = main.accept().await?;
            let events = events.clone();
            let tokens = tokens.clone();
            let next_id = next_id.clone();
            IoTaskPool::get()
                .spawn(async move {
                    let _ = serve_tcp_main(stream, port, events, tokens, next_id).await;
                })
                .detach();
        }
        #[allow(unreachable_code)]
        Ok::<(), bevy::ecs::error::BevyError>(())
    };
    let oob_loop = async {
        loop {
            let (stream, _) = oob.accept().await?;
            let events = events.clone();
            let tokens = tokens.clone();
            let cache = cache.clone();
            IoTaskPool::get()
                .spawn(async move {
                    let _ = serve_tcp_oob(stream, events, tokens, cache).await;
                })
                .detach();
        }
        #[allow(unreachable_code)]
        Ok::<(), bevy::ecs::error::BevyError>(())
    };
    future::race(main_loop, oob_loop).await
}

async fn serve_tcp_main(
    mut stream: TcpStream,
    oob_port: u16,
    events: async_channel::Sender<TransportEvent>,
    tokens: Arc<DashMap<[u8; 32], u64>>,
    next_id: Arc<AtomicU64>,
) -> Result<()> {
    let pre: generated::PreMessage = read_tcp_value(&mut stream)
        .await?
        .context("child closed before introduction")?;
    let generated::PreMessage::Introduction(introduction) = pre else {
        return Err("first main record is not Introduction".into());
    };
    let id = next_id.fetch_add(1, Ordering::Relaxed);
    let token = random_token();
    tokens.insert(token, id);
    let (tx, outgoing) = async_channel::bounded(EDGE_QUEUE_CAPACITY);
    let (incoming, rx) = async_channel::bounded(EDGE_QUEUE_CAPACITY);
    let (reply_tx, reply_rx) = async_channel::bounded(1);
    events
        .send(TransportEvent::ServerEdge {
            id,
            introduction,
            endpoints: generated::OOBEndpoints(vec![generated::OOBEndpoint::TCP(
                generated::OOBTCPEndpoint { port: oob_port },
            )]),
            token,
            reply: reply_tx,
            tx,
            rx,
        })
        .await?;
    let reply = reply_rx.recv().await??;
    write_tcp_value(
        &mut stream,
        &generated::PreMessage::IntroductionReply(reply),
    )
    .await?;
    let result = future::race(
        tcp_reader(stream.clone(), incoming),
        tcp_writer(stream, outgoing),
    )
    .await;
    tokens.remove(&token);
    let _ = events.send(TransportEvent::Closed(id)).await;
    result
}

async fn serve_tcp_oob(
    mut stream: TcpStream,
    events: async_channel::Sender<TransportEvent>,
    tokens: Arc<DashMap<[u8; 32], u64>>,
    cache: Arc<DashMap<OOBContentKey, std::sync::Weak<Bytes>>>,
) -> Result<()> {
    let message: generated::OOBMessage = read_tcp_value(&mut stream)
        .await?
        .context("OOB link closed before authentication")?;
    let generated::OOBMessage::LinkIntroduction(intro) = message else {
        return Err("first OOB record is not LinkIntroduction".into());
    };
    let id = *tokens
        .get(&intro.token.bytes.0)
        .context("unknown OOB link token")?;
    events
        .send(TransportEvent::OobReady(
            id,
            start_tcp_oob_link(stream, cache),
        ))
        .await?;
    Ok(())
}

// WebSocket main links use the same ECS bridge. OOB authentication is a
// distinct WebSocket connection and binary message as required by the spec.
async fn run_websocket_listeners(
    config: N2WebSocketListener,
    events: async_channel::Sender<TransportEvent>,
    tokens: Arc<DashMap<[u8; 32], u64>>,
    next_id: Arc<AtomicU64>,
    cache: Arc<DashMap<OOBContentKey, std::sync::Weak<Bytes>>>,
) -> Result<()> {
    let main = TcpListener::bind(&config.main_address).await?;
    let oob = TcpListener::bind(&config.oob_address).await?;
    let port = oob.local_addr()?.port();
    let path = config.oob_path.into_bytes();
    let main_loop = async {
        loop {
            let (stream, _) = main.accept().await?;
            let events = events.clone();
            let tokens = tokens.clone();
            let next_id = next_id.clone();
            let path = path.clone();
            IoTaskPool::get()
                .spawn(async move {
                    let _ = serve_ws_main(stream, port, path, events, tokens, next_id).await;
                })
                .detach();
        }
        #[allow(unreachable_code)]
        Ok::<(), bevy::ecs::error::BevyError>(())
    };
    let oob_loop = async {
        loop {
            let (stream, _) = oob.accept().await?;
            let events = events.clone();
            let tokens = tokens.clone();
            let cache = cache.clone();
            IoTaskPool::get()
                .spawn(async move {
                    let _ = serve_ws_oob(stream, events, tokens, cache).await;
                })
                .detach();
        }
        #[allow(unreachable_code)]
        Ok::<(), bevy::ecs::error::BevyError>(())
    };
    future::race(main_loop, oob_loop).await
}

async fn serve_ws_main(
    stream: TcpStream,
    oob_port: u16,
    path: Vec<u8>,
    events: async_channel::Sender<TransportEvent>,
    tokens: Arc<DashMap<[u8; 32], u64>>,
    next_id: Arc<AtomicU64>,
) -> Result<()> {
    let mut ws = async_tungstenite::accept_async_with_config(
        stream,
        Some(WebSocketConfig::default().max_message_size(Some(MAX_MAIN_MESSAGE))),
    )
    .await?;
    let bytes = next_ws_binary(&mut ws).await?;
    let mut cursor = Cursor::new(bytes.as_ref());
    let generated::PreMessage::Introduction(introduction) =
        generated::PreMessage::jaw_read(&mut cursor)?
    else {
        return Err("first WebSocket record is not Introduction".into());
    };
    if cursor.position() != bytes.len() as u64 {
        return Err("trailing WebSocket introduction bytes".into());
    }
    let id = next_id.fetch_add(1, Ordering::Relaxed);
    let token = random_token();
    tokens.insert(token, id);
    let (tx, outgoing) = async_channel::bounded(EDGE_QUEUE_CAPACITY);
    let (incoming, rx) = async_channel::bounded(EDGE_QUEUE_CAPACITY);
    let (reply_tx, reply_rx) = async_channel::bounded(1);
    events
        .send(TransportEvent::ServerEdge {
            id,
            introduction,
            endpoints: generated::OOBEndpoints(vec![generated::OOBEndpoint::WebSocket(
                generated::OOBWebSocketEndpoint {
                    port: oob_port,
                    path: generated::OOBWebSocketPath(path),
                },
            )]),
            token,
            reply: reply_tx,
            tx,
            rx,
        })
        .await?;
    let reply = reply_rx.recv().await??;
    let mut encoded = Vec::new();
    generated::PreMessage::IntroductionReply(reply).jaw_write(&mut encoded)?;
    ws.send(tungstenite::Message::Binary(encoded.into()))
        .await?;
    let result = ws_loop(ws, incoming, outgoing).await;
    tokens.remove(&token);
    let _ = events.send(TransportEvent::Closed(id)).await;
    result
}

async fn serve_ws_oob(
    stream: TcpStream,
    events: async_channel::Sender<TransportEvent>,
    tokens: Arc<DashMap<[u8; 32], u64>>,
    cache: Arc<DashMap<OOBContentKey, std::sync::Weak<Bytes>>>,
) -> Result<()> {
    let mut ws = async_tungstenite::accept_async(stream).await?;
    let bytes = next_ws_binary(&mut ws).await?;
    let mut cursor = Cursor::new(bytes.as_ref());
    let generated::OOBMessage::LinkIntroduction(intro) =
        generated::OOBMessage::jaw_read(&mut cursor)?
    else {
        return Err("first OOB WebSocket record is not LinkIntroduction".into());
    };
    if cursor.position() != bytes.len() as u64 {
        return Err("trailing OOB introduction bytes".into());
    }
    let id = *tokens
        .get(&intro.token.bytes.0)
        .context("unknown OOB link token")?;
    events
        .send(TransportEvent::OobReady(id, start_ws_oob_link(ws, cache)))
        .await?;
    Ok(())
}

async fn run_parent_websocket(
    url: String,
    identity: N2PeerIdentity,
    capabilities: Vec<u16>,
    events: async_channel::Sender<TransportEvent>,
    cache: Arc<DashMap<OOBContentKey, std::sync::Weak<Bytes>>>,
) -> Result<()> {
    let (mut ws, _) = async_tungstenite::smol::connect_async_with_config(
        &url,
        Some(WebSocketConfig::default().max_message_size(Some(MAX_MAIN_MESSAGE))),
    )
    .await?;
    let mut encoded = Vec::new();
    introduction(&identity.name, &capabilities).jaw_write(&mut encoded)?;
    ws.send(tungstenite::Message::Binary(encoded.into()))
        .await?;
    let bytes = next_ws_binary(&mut ws).await?;
    let mut cursor = Cursor::new(bytes.as_ref());
    let generated::PreMessage::IntroductionReply(reply) =
        generated::PreMessage::jaw_read(&mut cursor)?
    else {
        return Err("parent sent invalid introduction reply".into());
    };
    if cursor.position() != bytes.len() as u64 {
        return Err("trailing WebSocket introduction reply bytes".into());
    }
    validate_parent_reply(&reply, &capabilities)?;
    let oob = connect_oob_websocket(&url, &reply.oob_assets, cache).await?;
    let mut join = Vec::new();
    join_request(&identity, reply.parent_node.id, &capabilities).jaw_write(&mut join)?;
    ws.send(tungstenite::Message::Binary(join.into())).await?;
    let id = u64::MAX;
    let (tx, outgoing) = async_channel::bounded(EDGE_QUEUE_CAPACITY);
    let (incoming, rx) = async_channel::bounded(EDGE_QUEUE_CAPACITY);
    events
        .send(TransportEvent::ParentEdge { id, tx, rx, oob })
        .await?;
    let result = ws_loop(ws, incoming, outgoing).await;
    let _ = events.send(TransportEvent::Closed(id)).await;
    result
}

async fn connect_oob_websocket(
    main_url: &str,
    channel: &generated::OOBAssetChannel,
    cache: Arc<DashMap<OOBContentKey, std::sync::Weak<Bytes>>>,
) -> Result<OobLink> {
    let endpoint = channel
        .endpoints
        .0
        .iter()
        .find_map(|e| match e {
            generated::OOBEndpoint::WebSocket(v) => Some(v),
            _ => None,
        })
        .context("parent did not advertise WebSocket OOB")?;
    let mut url = url::Url::parse(main_url)?;
    url.set_port(Some(endpoint.port))
        .map_err(|_| "invalid OOB port")?;
    url.set_path(std::str::from_utf8(&endpoint.path.0)?);
    let (mut ws, _) = async_tungstenite::smol::connect_async(url.as_str()).await?;
    let mut encoded = Vec::new();
    generated::OOBMessage::LinkIntroduction(generated::OOBLinkIntroduction {
        token: channel.token.clone(),
    })
    .jaw_write(&mut encoded)?;
    ws.send(tungstenite::Message::Binary(encoded.into()))
        .await?;
    Ok(start_ws_oob_link(ws, cache))
}

async fn ws_loop<S>(
    mut ws: async_tungstenite::WebSocketStream<S>,
    incoming: async_channel::Sender<Bytes>,
    outgoing: async_channel::Receiver<Bytes>,
) -> Result<()>
where
    S: futures::AsyncRead + futures::AsyncWrite + Unpin,
{
    loop {
        futures::select! {
            message=ws.next().fuse()=>match message {Some(Ok(tungstenite::Message::Binary(bytes)))=>incoming.send(bytes).await?,Some(Ok(tungstenite::Message::Close(_)))|None=>return Ok(()),Some(Ok(_))=>{},Some(Err(e))=>return Err(e.into())},
            bytes=outgoing.recv().fuse()=>match bytes {Ok(bytes)=>ws.send(tungstenite::Message::Binary(bytes)).await?,Err(_)=>return Ok(())}
        }
    }
}

fn start_tcp_oob_link(
    stream: TcpStream,
    cache: Arc<DashMap<OOBContentKey, std::sync::Weak<Bytes>>>,
) -> OobLink {
    let (tx, outgoing) = async_channel::bounded(EDGE_QUEUE_CAPACITY);
    let (incoming, rx) = async_channel::bounded(EDGE_QUEUE_CAPACITY);
    let response_tx = tx.clone();
    IoTaskPool::get()
        .spawn(async move {
            let reader = tcp_oob_reader(stream.clone(), response_tx, incoming, cache);
            let writer = tcp_oob_writer(stream, outgoing);
            let _ = future::race(reader, writer).await;
        })
        .detach();
    OobLink { tx, rx }
}

async fn tcp_oob_reader(
    mut stream: TcpStream,
    responses: async_channel::Sender<OobOutgoing>,
    incoming: async_channel::Sender<OobIncoming>,
    cache: Arc<DashMap<OOBContentKey, std::sync::Weak<Bytes>>>,
) -> Result<()> {
    while let Some(message) = read_tcp_value::<generated::OOBMessage>(&mut stream).await? {
        match message {
            generated::OOBMessage::FetchRequest(request) => {
                responses.send(oob_response(request, &cache)).await?;
            }
            generated::OOBMessage::FetchSuccess(success) => {
                let mut length = [0u8; 8];
                stream.read_exact(&mut length).await?;
                let length = u64::from_le_bytes(length);
                if length != success.content.byte_size {
                    return Err("OOB TCP raw payload length does not match success control".into());
                }
                let mut bytes = BytesMut::zeroed(usize::try_from(length)?);
                stream.read_exact(&mut bytes).await?;
                incoming
                    .send(OobIncoming::Fetched(success, bytes.freeze()))
                    .await?;
            }
            generated::OOBMessage::FetchFailure(failure) => {
                incoming.send(OobIncoming::Failed(failure)).await?;
            }
            generated::OOBMessage::LinkIntroduction(_) => {
                return Err("duplicate OOB link introduction".into());
            }
        }
    }
    Ok(())
}

async fn tcp_oob_writer(
    mut stream: TcpStream,
    outgoing: async_channel::Receiver<OobOutgoing>,
) -> Result<()> {
    while let Ok(message) = outgoing.recv().await {
        match message {
            OobOutgoing::Control(control) => write_tcp_value(&mut stream, &control).await?,
            OobOutgoing::Success(success, bytes) => {
                write_tcp_value(&mut stream, &generated::OOBMessage::FetchSuccess(success)).await?;
                stream
                    .write_all(&u64::try_from(bytes.len())?.to_le_bytes())
                    .await?;
                stream.write_all(&bytes).await?;
            }
        }
    }
    Ok(())
}

fn start_ws_oob_link<S>(
    ws: async_tungstenite::WebSocketStream<S>,
    cache: Arc<DashMap<OOBContentKey, std::sync::Weak<Bytes>>>,
) -> OobLink
where
    S: futures::AsyncRead + futures::AsyncWrite + Unpin + Send + 'static,
{
    let (tx, outgoing) = async_channel::bounded(EDGE_QUEUE_CAPACITY);
    let (incoming, rx) = async_channel::bounded(EDGE_QUEUE_CAPACITY);
    IoTaskPool::get()
        .spawn(async move {
            let _ = run_ws_oob_link(ws, outgoing, incoming, cache).await;
        })
        .detach();
    OobLink { tx, rx }
}

async fn run_ws_oob_link<S>(
    mut ws: async_tungstenite::WebSocketStream<S>,
    outgoing: async_channel::Receiver<OobOutgoing>,
    incoming: async_channel::Sender<OobIncoming>,
    cache: Arc<DashMap<OOBContentKey, std::sync::Weak<Bytes>>>,
) -> Result<()>
where
    S: futures::AsyncRead + futures::AsyncWrite + Unpin,
{
    loop {
        futures::select! {
            socket = ws.next().fuse() => {
                let Some(message) = socket else { return Ok(()); };
                let message = message?;
                let tungstenite::Message::Binary(bytes) = message else {
                    if matches!(message, tungstenite::Message::Close(_)) { return Ok(()); }
                    continue;
                };
                let mut cursor = Cursor::new(bytes.as_ref());
                let control = generated::OOBMessage::jaw_read(&mut cursor)?;
                if cursor.position() != bytes.len() as u64 { return Err("trailing OOB WebSocket control bytes".into()); }
                match control {
                    generated::OOBMessage::FetchRequest(request) => {
                        write_ws_oob(&mut ws, oob_response(request, &cache)).await?;
                    }
                    generated::OOBMessage::FetchSuccess(success) => {
                        let payload = next_ws_binary(&mut ws).await?;
                        if payload.len() as u64 != success.content.byte_size {
                            return Err("OOB WebSocket payload length does not match success control".into());
                        }
                        incoming.send(OobIncoming::Fetched(success, payload)).await?;
                    }
                    generated::OOBMessage::FetchFailure(failure) => incoming.send(OobIncoming::Failed(failure)).await?,
                    generated::OOBMessage::LinkIntroduction(_) => return Err("duplicate OOB link introduction".into()),
                }
            },
            message = outgoing.recv().fuse() => {
                let Ok(message) = message else { return Ok(()); };
                write_ws_oob(&mut ws, message).await?;
            }
        }
    }
}

async fn write_ws_oob<S>(
    ws: &mut async_tungstenite::WebSocketStream<S>,
    outgoing: OobOutgoing,
) -> Result<()>
where
    S: futures::AsyncRead + futures::AsyncWrite + Unpin,
{
    let (control, payload) = match outgoing {
        OobOutgoing::Control(control) => (control, None),
        OobOutgoing::Success(success, bytes) => {
            (generated::OOBMessage::FetchSuccess(success), Some(bytes))
        }
    };
    let mut bytes = Vec::new();
    control.jaw_write(&mut bytes)?;
    ws.send(tungstenite::Message::Binary(bytes.into())).await?;
    if let Some(payload) = payload {
        ws.send(tungstenite::Message::Binary(payload)).await?;
    }
    Ok(())
}

fn oob_response(
    request: generated::OOBFetchRequest,
    cache: &DashMap<OOBContentKey, std::sync::Weak<Bytes>>,
) -> OobOutgoing {
    let source = request.source;
    let destination = request.destination;
    let request_id = request.request_id;
    let content = request.content;
    let bytes = cache
        .get(&OOBContentKey::from(&content))
        .and_then(|entry| entry.value().upgrade());
    if let Some(bytes) = bytes {
        OobOutgoing::Success(
            generated::OOBFetchSuccess {
                responder: destination,
                destination: source,
                request_id,
                content,
            },
            bytes.as_ref().clone(),
        )
    } else {
        OobOutgoing::Control(generated::OOBMessage::FetchFailure(
            generated::OOBFetchFailure {
                responder: destination,
                destination: source,
                request_id,
                content,
                reason: generated::OOBString(b"content unavailable".to_vec()),
            },
        ))
    }
}

async fn next_ws_binary<S>(ws: &mut async_tungstenite::WebSocketStream<S>) -> Result<Bytes>
where
    S: futures::AsyncRead + futures::AsyncWrite + Unpin,
{
    loop {
        match ws.next().await.context("WebSocket closed")?? {
            tungstenite::Message::Binary(bytes) => return Ok(bytes),
            tungstenite::Message::Close(_) => return Err("WebSocket closed".into()),
            _ => {}
        }
    }
}

async fn tcp_reader(mut stream: TcpStream, incoming: async_channel::Sender<Bytes>) -> Result<()> {
    while let Some(bytes) = read_tcp_frame(&mut stream).await? {
        incoming.send(bytes).await?;
    }
    Ok(())
}
async fn tcp_writer(mut stream: TcpStream, outgoing: async_channel::Receiver<Bytes>) -> Result<()> {
    while let Ok(bytes) = outgoing.recv().await {
        write_tcp_frame(&mut stream, &bytes).await?;
    }
    Ok(())
}
async fn read_tcp_frame(stream: &mut TcpStream) -> Result<Option<Bytes>> {
    let mut prefix = [0u8; 4];
    if stream.read(&mut prefix[..1]).await? == 0 {
        return Ok(None);
    }
    stream.read_exact(&mut prefix[1..]).await?;
    let len = u32::from_le_bytes(prefix) as usize;
    if len == 0 || len > MAX_MAIN_MESSAGE {
        return Err("invalid main record length".into());
    }
    let mut bytes = BytesMut::zeroed(len);
    stream.read_exact(&mut bytes).await?;
    Ok(Some(bytes.freeze()))
}
async fn write_tcp_frame(stream: &mut TcpStream, bytes: &[u8]) -> Result<()> {
    let len = u32::try_from(bytes.len())?;
    if len == 0 || bytes.len() > MAX_MAIN_MESSAGE {
        return Err("invalid main record length".into());
    }
    stream.write_all(&len.to_le_bytes()).await?;
    stream.write_all(bytes).await?;
    Ok(())
}
async fn read_tcp_value<T: JawRead>(stream: &mut TcpStream) -> Result<Option<T>> {
    let Some(bytes) = read_tcp_frame(stream).await? else {
        return Ok(None);
    };
    let mut cursor = Cursor::new(bytes.as_ref());
    let value = T::jaw_read(&mut cursor)?;
    if cursor.position() != bytes.len() as u64 {
        return Err("trailing record bytes".into());
    }
    Ok(Some(value))
}
async fn write_tcp_value<T: JawWrite>(stream: &mut TcpStream, value: &T) -> Result<()> {
    let mut bytes = Vec::new();
    value.jaw_write(&mut bytes)?;
    write_tcp_frame(stream, &bytes).await
}
fn random_token() -> [u8; 32] {
    let mut token = [0; 32];
    token[..16].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    token[16..].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    token
}

#[cfg(test)]
mod tests {
    use std::{net::TcpListener as StdTcpListener, time::Duration};

    use bevy::{
        asset::AssetPlugin,
        ecs::system::RunSystemOnce,
        prelude::{App, MinimalPlugins},
    };
    use sha2::{Digest, Sha256};

    use super::*;
    use crate::{
        component::N2ComponentPlugin,
        core::{BufferClass, BufferDelivery, CorePlugin, N2Buffer, N2BufferPublisher},
        peer::{N2PeerPlugin, N2SessionPhase},
        transaction::N2TransactionPlugin,
    };

    fn free_address() -> String {
        let listener = StdTcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().to_string()
    }

    fn app(role: N2SessionRole, transport: N2TransportPlugin) -> App {
        let mut app = App::new();
        app.insert_resource(role)
            .add_plugins((MinimalPlugins, AssetPlugin::default()))
            .add_plugins((
                N2ComponentPlugin,
                N2PeerPlugin,
                transport,
                N2TransactionPlugin,
                CorePlugin,
            ));
        app
    }

    fn drive_until_live(parent: &mut App, child: &mut App) {
        for _ in 0..400 {
            parent.update();
            child.update();
            if child.world().resource::<N2SessionStatus>().phase == N2SessionPhase::Live {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!(
            "child did not finish joining: {:?}",
            child.world().resource::<N2SessionStatus>()
        );
    }

    fn publish_large_buffer(parent: &mut App) -> (OOBContentKey, Bytes) {
        parent.update();
        let bytes = Bytes::from(vec![0x5a; 1024 * 1024]);
        let publish = bytes.clone();
        parent
            .world_mut()
            .run_system_once(move |mut publisher: N2BufferPublisher| {
                publisher
                    .provision(
                        N2Buffer::new(publish.clone(), BufferClass::Image)
                            .with_delivery(BufferDelivery::OutOfBand),
                    )
                    .unwrap();
            })
            .unwrap();
        let sha256: [u8; 32] = Sha256::digest(&bytes).into();
        (
            OOBContentKey {
                byte_size: bytes.len() as u64,
                sha256,
            },
            bytes,
        )
    }

    fn assert_fetched(child: &App, key: OOBContentKey, expected: &Bytes) {
        let shared = child.world().resource::<OOBAssetResource>().shared();
        let actual = shared
            .get(&key)
            .and_then(|entry| entry.value().upgrade())
            .expect("fetched OOB payload should remain owned by its buffer asset");
        assert_eq!(actual.as_ref(), expected);
    }

    #[test]
    fn tcp_main_and_oob_links_join_a_direct_child() {
        let main = free_address();
        let oob = free_address();
        let mut parent = app(
            N2SessionRole::Bookkeeper,
            N2TransportPlugin::default().with_tcp(main.clone(), oob),
        );
        let mut child = app(
            N2SessionRole::Join {
                parent: N2ParentEndpoint::Tcp { address: main },
            },
            N2TransportPlugin::default(),
        );
        let (key, bytes) = publish_large_buffer(&mut parent);
        drive_until_live(&mut parent, &mut child);
        assert_eq!(
            child.world().resource::<N2SessionStatus>().local_node,
            Some(1)
        );
        assert_fetched(&child, key, &bytes);
    }

    #[test]
    fn websocket_main_and_oob_links_join_a_direct_child() {
        let main = free_address();
        let oob = free_address();
        let url = format!("ws://{main}/main");
        let mut parent = app(
            N2SessionRole::Bookkeeper,
            N2TransportPlugin::default().with_websocket(main, oob, "/oob"),
        );
        let mut child = app(
            N2SessionRole::Join {
                parent: N2ParentEndpoint::WebSocket { url },
            },
            N2TransportPlugin::default(),
        );
        let (key, bytes) = publish_large_buffer(&mut parent);
        drive_until_live(&mut parent, &mut child);
        assert_eq!(
            child.world().resource::<N2SessionStatus>().local_node,
            Some(1)
        );
        assert_fetched(&child, key, &bytes);
    }
}
