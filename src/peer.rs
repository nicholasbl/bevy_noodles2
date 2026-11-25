//! Symmetric peer-session state, ownership, and direct replication codecs.

use std::{any::type_name, io::Cursor, path::PathBuf, time::Instant};

use bevy::{
    asset::{Asset, AssetApp, Assets, Handle, UntypedAssetId, UntypedHandle},
    ecs::{
        error::{ContextExt, Result},
        schedule::{IntoScheduleConfigs, SystemSet},
    },
    platform::collections::{HashMap, HashSet},
    prelude::{App, Component, Entity, First, Plugin, Resource, World},
};

use crate::{
    asset::AssetTypeKey,
    component::{ComponentTypeKey, N2Publish},
    entity::{N2Entities, N2Entity},
    generated::{self, ContentMessage, EntityID, JawRead, JawWrite},
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum N2ParentEndpoint {
    Tcp {
        address: String,
    },
    WebSocket {
        url: String,
    },
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    Unix {
        path: PathBuf,
    },
}

#[derive(Resource, Clone, Debug, Eq, PartialEq)]
pub enum N2SessionRole {
    Bookkeeper,
    Join { parent: N2ParentEndpoint },
}

impl Default for N2SessionRole {
    fn default() -> Self {
        Self::Bookkeeper
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum N2SessionPhase {
    #[default]
    Disconnected,
    Joining,
    Snapshot,
    Live,
}

#[derive(Resource, Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct N2SessionStatus {
    pub phase: N2SessionPhase,
    pub local_node: Option<u32>,
}

#[derive(SystemSet, Clone, Debug, Eq, Hash, PartialEq)]
pub enum N2PeerSet {
    Transport,
    Apply,
}

#[derive(Resource, Clone, Debug)]
pub struct N2PeerIdentity {
    pub uuid: [u8; 16],
    pub name: String,
}

impl Default for N2PeerIdentity {
    fn default() -> Self {
        Self {
            uuid: *uuid::Uuid::now_v7().as_bytes(),
            name: "Bevy peer".into(),
        }
    }
}

/// A framed main-sequence message waiting for the transport/router.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct N2OutboundFrame {
    pub bytes: Vec<u8>,
    /// If present, send only to this directly connected edge.
    pub target_edge: Option<Entity>,
    /// The ingress edge to omit when forwarding a received message.
    pub exclude_edge: Option<Entity>,
}

impl N2OutboundFrame {
    pub fn broadcast(bytes: Vec<u8>) -> Self {
        Self {
            bytes,
            target_edge: None,
            exclude_edge: None,
        }
    }

    pub fn direct(edge: Entity, bytes: Vec<u8>) -> Self {
        Self {
            bytes,
            target_edge: Some(edge),
            exclude_edge: None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct N2InboundFrame {
    pub edge: Entity,
    pub bytes: Vec<u8>,
}

#[derive(Resource, Default)]
pub struct N2InboundQueue(Vec<N2InboundFrame>);

impl N2InboundQueue {
    pub fn push(&mut self, edge: Entity, bytes: Vec<u8>) {
        self.0.push(N2InboundFrame { edge, bytes });
    }
}

#[derive(Resource, Default)]
pub struct N2OutboundQueue(Vec<N2OutboundFrame>);

impl N2OutboundQueue {
    pub fn push(&mut self, frame: N2OutboundFrame) {
        self.0.push(frame);
    }

    pub fn drain(&mut self) -> impl Iterator<Item = N2OutboundFrame> + '_ {
        self.0.drain(..)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct N2PeerRecord {
    pub uuid: [u8; 16],
    pub node: u32,
    pub parent: u32,
    pub name: String,
    pub connected: bool,
}

#[derive(Resource, Default)]
pub struct N2SessionRoster {
    records: HashMap<u32, N2PeerRecord>,
    assigned: HashSet<u32>,
    next_node: u64,
}

impl N2SessionRoster {
    pub fn get(&self, node: u32) -> Option<&N2PeerRecord> {
        self.records.get(&node)
    }

    pub fn records(&self) -> impl Iterator<Item = &N2PeerRecord> {
        self.records.values()
    }

    pub fn is_connected(&self, node: u32) -> bool {
        node == 0
            || self
                .records
                .get(&node)
                .is_some_and(|record| record.connected)
    }

    pub fn was_assigned(&self, node: u32) -> bool {
        node == 0 || self.assigned.contains(&node)
    }

    pub(crate) fn allocate_node(&mut self) -> Result<u32> {
        if self.next_node == 0 {
            self.next_node = 1;
        }
        let node = u32::try_from(self.next_node).context("allocating a peer NodeID")?;
        self.next_node = self
            .next_node
            .checked_add(1)
            .context("NodeID space exhausted")?;
        self.assigned.insert(node);
        Ok(node)
    }

    pub(crate) fn insert(&mut self, record: N2PeerRecord) {
        self.assigned.insert(record.node);
        self.records.insert(record.node, record);
    }

    fn replace(&mut self, records: impl IntoIterator<Item = N2PeerRecord>) {
        self.records.clear();
        for record in records {
            self.insert(record);
        }
    }

    pub(crate) fn disconnect(&mut self, nodes: &[u32]) {
        for node in nodes {
            if let Some(record) = self.records.get_mut(node) {
                record.connected = false;
            }
        }
    }
}

#[derive(Resource, Default)]
pub struct N2Ownership;

impl N2Ownership {
    pub fn current_owner(&self, allocator: u32, roster: &N2SessionRoster) -> Option<u32> {
        if roster.is_connected(allocator) {
            Some(allocator)
        } else if roster.was_assigned(allocator) {
            Some(0)
        } else {
            None
        }
    }

    pub fn is_locally_owned(
        &self,
        id: N2Entity,
        status: &N2SessionStatus,
        roster: &N2SessionRoster,
    ) -> bool {
        status
            .local_node
            .is_some_and(|local| self.current_owner(id.allocator(), roster) == Some(local))
    }

    pub(crate) fn validate_create(
        &self,
        origin: u32,
        raw: u64,
        roster: &N2SessionRoster,
    ) -> Result<()> {
        let allocator = (raw >> 32) as u32;
        if allocator != origin {
            return Err("content origin cannot allocate this entity ID".into());
        }
        if !roster.is_connected(origin) {
            return Err("content origin is not connected".into());
        }
        Ok(())
    }

    pub(crate) fn validate_write(
        &self,
        origin: u32,
        raw: u64,
        roster: &N2SessionRoster,
    ) -> Result<()> {
        let allocator = (raw >> 32) as u32;
        if self.current_owner(allocator, roster) != Some(origin) {
            return Err("content origin is not the identity's current owner".into());
        }
        Ok(())
    }
}

#[derive(Resource)]
pub(crate) struct N2SessionClock {
    pub(crate) started: Instant,
    pub(crate) last_published_second: u64,
    pub(crate) session_entity: Option<Entity>,
}

impl Default for N2SessionClock {
    fn default() -> Self {
        Self {
            started: Instant::now(),
            last_published_second: u64::MAX,
            session_entity: None,
        }
    }
}

#[derive(Clone)]
pub(crate) struct MirroredAsset {
    pub(crate) handle: UntypedHandle,
}

#[derive(Resource, Default)]
pub(crate) struct N2ReplicatedAssets {
    assets: HashMap<(AssetTypeKey, u64), MirroredAsset>,
}

pub struct IncomingAssetDecodeContext<'a> {
    world: &'a mut World,
    assets: &'a HashMap<(AssetTypeKey, u64), MirroredAsset>,
}

impl IncomingAssetDecodeContext<'_> {
    pub fn handle<T: Asset>(&self, key: AssetTypeKey, id: u64) -> Option<Handle<T>> {
        self.assets
            .get(&(key, id))
            .map(|asset| asset.handle.clone().typed::<T>())
    }

    pub fn asset<T: Asset>(&self, key: AssetTypeKey, id: u64) -> Option<&T> {
        let handle = self.handle::<T>(key, id)?;
        self.world.get_resource::<Assets<T>>()?.get(&handle)
    }

    pub(crate) fn oob(
        &mut self,
        content: &crate::generated::OOBContent,
    ) -> Option<(Handle<crate::oob::OOBPayload>, bytes::Bytes)> {
        self.world.resource_scope(
            |world, cache: bevy::prelude::Mut<crate::oob::OOBAssetResource>| {
                let mut payloads = world.resource_mut::<Assets<crate::oob::OOBPayload>>();
                cache.get(&mut payloads, content)
            },
        )
    }
}

pub struct IncomingDecodeContext<'a> {
    world: &'a World,
    assets: &'a HashMap<(AssetTypeKey, u64), MirroredAsset>,
}

impl IncomingDecodeContext<'_> {
    pub fn entity(&self, id: u64) -> Option<Entity> {
        self.world.resource::<N2Entities>().resolve(id)
    }

    pub fn asset<T: Asset>(&self, key: AssetTypeKey, id: u64) -> Option<Handle<T>> {
        self.assets
            .get(&(key, id))
            .map(|asset| asset.handle.clone().typed::<T>())
    }
}

pub struct IncomingMirrorContext<'a> {
    entities: &'a HashMap<Entity, Entity>,
    assets: &'a HashMap<UntypedAssetId, UntypedHandle>,
}

impl IncomingMirrorContext<'_> {
    pub fn entity(&self, entity: Entity) -> Option<Entity> {
        self.entities.get(&entity).copied().or(Some(entity))
    }

    pub fn asset<T: Asset>(&self, asset: &Handle<T>) -> Option<Handle<T>> {
        self.assets
            .get(&asset.id().untyped())
            .map(|handle| handle.clone().typed::<T>())
            .or_else(|| Some(asset.clone()))
    }
}

pub struct UpstreamEncodeContext<'a> {
    entity_ids: &'a HashMap<Entity, u64>,
    asset_ids: &'a HashMap<UntypedAssetId, (AssetTypeKey, u64)>,
}

impl UpstreamEncodeContext<'_> {
    pub fn entity(&self, entity: Entity) -> Option<u64> {
        self.entity_ids.get(&entity).copied()
    }

    pub fn asset<T: Asset>(&self, handle: &Handle<T>) -> Option<(AssetTypeKey, u64)> {
        self.asset_ids.get(&handle.id().untyped()).copied()
    }
}

pub trait N2IncomingComponent: Send + Sync + 'static {
    type Component: Component;
    const TYPE: ComponentTypeKey;

    fn decode(
        reader: &mut Cursor<&[u8]>,
        context: &IncomingDecodeContext<'_>,
    ) -> Result<Self::Component>;

    fn mirror(
        source: &Self::Component,
        context: &IncomingMirrorContext<'_>,
    ) -> Result<Self::Component>;

    fn encode_upstream(
        source: &Self::Component,
        context: &UpstreamEncodeContext<'_>,
        output: &mut Vec<u8>,
    ) -> Result<()>;
}

#[derive(Clone, Copy)]
struct IncomingComponentRegistration {
    key: ComponentTypeKey,
    name: &'static str,
    modify: fn(&mut World, Option<u32>, u32, &[u8]) -> Result<()>,
    delete: fn(&mut World, &[EntityID]) -> Result<()>,
}

#[derive(Resource, Default)]
pub struct N2IncomingComponentRegistry {
    registrations: Vec<IncomingComponentRegistration>,
}

impl N2IncomingComponentRegistry {
    pub fn registered_types(&self) -> impl Iterator<Item = ComponentTypeKey> + '_ {
        self.registrations.iter().map(|entry| entry.key)
    }
}

pub trait N2IncomingAppExt {
    fn register_n2_incoming_component<T: N2IncomingComponent>(&mut self) -> &mut Self;
}

impl N2IncomingAppExt for App {
    fn register_n2_incoming_component<T: N2IncomingComponent>(&mut self) -> &mut Self {
        self.init_resource::<N2IncomingComponentRegistry>();
        if self
            .world()
            .resource::<N2IncomingComponentRegistry>()
            .registrations
            .iter()
            .any(|entry| entry.key == T::TYPE)
        {
            panic!("duplicate incoming component codec for {:?}", T::TYPE);
        }
        self.world_mut()
            .resource_mut::<N2IncomingComponentRegistry>()
            .registrations
            .push(IncomingComponentRegistration {
                key: T::TYPE,
                name: type_name::<T>(),
                modify: modify_component::<T>,
                delete: delete_component::<T>,
            });
        self
    }
}

fn modify_component<T: N2IncomingComponent>(
    world: &mut World,
    origin: Option<u32>,
    count: u32,
    content: &[u8],
) -> Result<()> {
    let mut reader = Cursor::new(content);
    for _ in 0..count {
        let raw = EntityID::jaw_read(&mut reader)?.id;
        if let Some(origin) = origin {
            world.resource::<N2Ownership>().validate_write(
                origin,
                raw,
                world.resource::<N2SessionRoster>(),
            )?;
        }
        let entity = world
            .resource::<N2Entities>()
            .resolve(raw)
            .with_context(|| {
                format!("modifying component {:?} on unknown entity {raw}", T::TYPE)
            })?;
        let value = {
            let assets = world.resource::<N2ReplicatedAssets>();
            T::decode(
                &mut reader,
                &IncomingDecodeContext {
                    world,
                    assets: &assets.assets,
                },
            )?
        };
        world.entity_mut(entity).insert(value);
    }
    if reader.position() != content.len() as u64 {
        return Err("trailing bytes in component batch".into());
    }
    Ok(())
}

fn delete_component<T: N2IncomingComponent>(world: &mut World, ids: &[EntityID]) -> Result<()> {
    for id in ids {
        if let Some(entity) = world.resource::<N2Entities>().resolve(id.id) {
            world.entity_mut(entity).remove::<T::Component>();
        }
    }
    Ok(())
}

pub trait N2IncomingAsset: Send + Sync + 'static {
    type Asset: Asset + Clone;
    const TYPE: AssetTypeKey;
    const MIRROR_TO_MAIN: bool = true;

    fn decode(
        reader: &mut Cursor<&[u8]>,
        context: &mut IncomingAssetDecodeContext<'_>,
    ) -> Result<Self::Asset>;
}

#[derive(Clone, Copy)]
struct IncomingAssetRegistration {
    key: AssetTypeKey,
    name: &'static str,
    modify: fn(&mut World, u64, &[u8]) -> Result<()>,
    delete: fn(&mut World, u64) -> Result<()>,
}

#[derive(Resource, Default)]
pub struct N2IncomingAssetRegistry {
    registrations: Vec<IncomingAssetRegistration>,
}

pub trait N2IncomingAssetAppExt {
    fn register_n2_incoming_asset<T: N2IncomingAsset>(&mut self) -> &mut Self;
}

impl N2IncomingAssetAppExt for App {
    fn register_n2_incoming_asset<T: N2IncomingAsset>(&mut self) -> &mut Self {
        self.init_resource::<N2IncomingAssetRegistry>()
            .init_resource::<N2ReplicatedAssets>()
            .init_asset::<T::Asset>();
        if self
            .world()
            .resource::<N2IncomingAssetRegistry>()
            .registrations
            .iter()
            .any(|entry| entry.key == T::TYPE)
        {
            panic!("duplicate incoming asset codec for {:?}", T::TYPE);
        }
        self.world_mut()
            .resource_mut::<N2IncomingAssetRegistry>()
            .registrations
            .push(IncomingAssetRegistration {
                key: T::TYPE,
                name: type_name::<T>(),
                modify: modify_asset::<T>,
                delete: delete_asset::<T>,
            });
        self
    }
}

fn modify_asset<T: N2IncomingAsset>(world: &mut World, raw: u64, content: &[u8]) -> Result<()> {
    let value = {
        let assets = world.resource::<N2ReplicatedAssets>().assets.clone();
        let mut reader = Cursor::new(content);
        let value = T::decode(
            &mut reader,
            &mut IncomingAssetDecodeContext {
                world,
                assets: &assets,
            },
        )?;
        if reader.position() != content.len() as u64 {
            return Err("trailing bytes in asset payload".into());
        }
        value
    };

    let key = (T::TYPE, raw);
    let existing = world
        .resource::<N2ReplicatedAssets>()
        .assets
        .get(&key)
        .map(|entry| entry.handle.clone().typed::<T::Asset>());
    let handle = if let Some(handle) = existing {
        world
            .resource_mut::<Assets<T::Asset>>()
            .insert(handle.id(), value)
            .context("replacing a replicated asset")?;
        handle
    } else {
        world.resource_mut::<Assets<T::Asset>>().add(value)
    };
    world.resource_mut::<N2ReplicatedAssets>().assets.insert(
        key,
        MirroredAsset {
            handle: handle.untyped(),
        },
    );
    Ok(())
}

fn delete_asset<T: N2IncomingAsset>(world: &mut World, raw: u64) -> Result<()> {
    let Some(entry) = world
        .resource_mut::<N2ReplicatedAssets>()
        .assets
        .remove(&(T::TYPE, raw))
    else {
        return Ok(());
    };
    world
        .resource_mut::<Assets<T::Asset>>()
        .remove(entry.handle.typed::<T::Asset>().id());
    Ok(())
}

pub(crate) fn apply_content(
    world: &mut World,
    origin: Option<u32>,
    content: &[ContentMessage],
) -> Result<()> {
    for operation in content {
        match operation {
            ContentMessage::CreateEntities(create) => {
                for wire in &create.list.0 {
                    if let Some(origin) = origin {
                        let roster = world.resource::<N2SessionRoster>();
                        world
                            .resource::<N2Ownership>()
                            .validate_create(origin, wire.id, roster)?;
                    }
                    if world.resource::<N2Entities>().resolve(wire.id).is_some() {
                        return Err("creating an already-live entity".into());
                    }
                    let entity = world.spawn(N2Publish).id();
                    world
                        .resource_mut::<N2Entities>()
                        .adopt(entity, wire.id)
                        .map_err(bevy::ecs::error::BevyError::error)?;
                }
            }
            ContentMessage::DeleteEntities(delete) => {
                for wire in &delete.list.0 {
                    if let Some(origin) = origin {
                        let roster = world.resource::<N2SessionRoster>();
                        world
                            .resource::<N2Ownership>()
                            .validate_write(origin, wire.id, roster)?;
                    }
                    if let Some(entity) = world.resource::<N2Entities>().resolve(wire.id) {
                        world.resource_mut::<N2Entities>().release(entity);
                        if world.entities().contains(entity) {
                            world.despawn(entity);
                        }
                    }
                }
            }
            ContentMessage::ModifyComponents(modify) => {
                let key = ComponentTypeKey::new(
                    modify.component.extension.id,
                    modify.component.identifier,
                );
                let registration = world
                    .resource::<N2IncomingComponentRegistry>()
                    .registrations
                    .iter()
                    .find(|entry| entry.key == key)
                    .copied()
                    .with_context(|| format!("unknown session component type: {:?}", key))?;
                (registration.modify)(world, origin, modify.count, &modify.content.0)?;
            }
            ContentMessage::DeleteComponents(delete) => {
                if let Some(origin) = origin {
                    for entity in &delete.list.0 {
                        let roster = world.resource::<N2SessionRoster>();
                        world
                            .resource::<N2Ownership>()
                            .validate_write(origin, entity.id, roster)?;
                    }
                }
                let key = ComponentTypeKey::new(
                    delete.component.extension.id,
                    delete.component.identifier,
                );
                let registration = world
                    .resource::<N2IncomingComponentRegistry>()
                    .registrations
                    .iter()
                    .find(|entry| entry.key == key)
                    .copied()
                    .with_context(|| format!("unknown session component type: {:?}", key))?;
                (registration.delete)(world, &delete.list.0)?;
            }
            ContentMessage::ModifyAsset(modify) => {
                let key = AssetTypeKey::new(
                    modify.an_asset.asset_type.extension.id,
                    modify.an_asset.asset_type.identifier,
                );
                let raw = modify.an_asset.asset_id.id;
                if let Some(origin) = origin {
                    let roster = world.resource::<N2SessionRoster>();
                    if world
                        .resource::<N2ReplicatedAssets>()
                        .assets
                        .contains_key(&(key, raw))
                    {
                        world
                            .resource::<N2Ownership>()
                            .validate_write(origin, raw, roster)?;
                    } else {
                        world
                            .resource::<N2Ownership>()
                            .validate_create(origin, raw, roster)?;
                    }
                }
                let registration = world
                    .resource::<N2IncomingAssetRegistry>()
                    .registrations
                    .iter()
                    .find(|entry| entry.key == key)
                    .copied()
                    .with_context(|| format!("unknown session asset type: {:?}", key))?;
                (registration.modify)(world, raw, &modify.content.0)?;
            }
            ContentMessage::DeleteAsset(delete) => {
                let key = AssetTypeKey::new(
                    delete.an_asset.asset_type.extension.id,
                    delete.an_asset.asset_type.identifier,
                );
                let raw = delete.an_asset.asset_id.id;
                if let Some(origin) = origin {
                    let roster = world.resource::<N2SessionRoster>();
                    world
                        .resource::<N2Ownership>()
                        .validate_write(origin, raw, roster)?;
                }
                if let Some(registration) = world
                    .resource::<N2IncomingAssetRegistry>()
                    .registrations
                    .iter()
                    .find(|entry| entry.key == key)
                    .copied()
                {
                    (registration.delete)(world, raw)?;
                }
            }
        }
    }
    Ok(())
}

pub struct N2PeerPlugin;

fn wire_uuid(bytes: [u8; 16]) -> generated::UUID {
    generated::UUID {
        a: u32::from_le_bytes(bytes[0..4].try_into().unwrap()),
        b: u32::from_le_bytes(bytes[4..8].try_into().unwrap()),
        c: u32::from_le_bytes(bytes[8..12].try_into().unwrap()),
        d: u32::from_le_bytes(bytes[12..16].try_into().unwrap()),
    }
}

fn local_uuid(value: generated::UUID) -> [u8; 16] {
    let mut bytes = [0; 16];
    bytes[0..4].copy_from_slice(&value.a.to_le_bytes());
    bytes[4..8].copy_from_slice(&value.b.to_le_bytes());
    bytes[8..12].copy_from_slice(&value.c.to_le_bytes());
    bytes[12..16].copy_from_slice(&value.d.to_le_bytes());
    bytes
}

fn encode_main(message: &generated::MainSequenceMessage) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    message.jaw_write(&mut bytes)?;
    Ok(bytes)
}

fn wire_peer(record: &N2PeerRecord) -> generated::PeerRecord {
    generated::PeerRecord {
        uuid: wire_uuid(record.uuid),
        node: generated::NodeID { id: record.node },
        parent: generated::NodeID { id: record.parent },
        name: generated::PeerName(record.name.as_bytes().to_vec()),
        connected: record.connected,
    }
}

fn local_peer(record: generated::PeerRecord) -> N2PeerRecord {
    N2PeerRecord {
        uuid: local_uuid(record.uuid),
        node: record.node.id,
        parent: record.parent.id,
        name: String::from_utf8_lossy(&record.name.0).into_owned(),
        connected: record.connected,
    }
}

fn set_local_allocator(world: &mut World, node: u32) -> Result<()> {
    world
        .resource_mut::<N2Entities>()
        .set_allocator(node)
        .map_err(bevy::ecs::error::BevyError::error)?;
    if let Some(mut core) = world.get_resource_mut::<crate::core::CoreAssets>() {
        core.set_allocator(node)?;
    }
    if let Some(mut audio) = world.get_resource_mut::<crate::audio::AudioAssets>() {
        audio.set_allocator(node)?;
    }
    Ok(())
}

fn accept_direct_join(
    world: &mut World,
    edge: Entity,
    request: generated::JoinRequest,
) -> Result<()> {
    if world.resource::<N2SessionStatus>().local_node != Some(0) {
        return Err("only the Bookkeeper can assign a NodeID".into());
    }
    if request.parent_node.id != 0 {
        return Err("direct child named a different parent NodeID".into());
    }
    let offered = request.capabilities.0.iter().map(|extension| extension.id);
    if !world
        .resource::<crate::extension::N2ExtensionRegistry>()
        .supports_all(offered)
    {
        return Err("joining peer does not support the complete session extension set".into());
    }
    let node = world.resource_mut::<N2SessionRoster>().allocate_node()?;
    let record = N2PeerRecord {
        uuid: local_uuid(request.uuid),
        node,
        parent: request.parent_node.id,
        name: String::from_utf8_lossy(&request.name.0).into_owned(),
        connected: true,
    };
    world
        .resource_mut::<N2SessionRoster>()
        .insert(record.clone());
    let joined = encode_main(&generated::MainSequenceMessage::PeerJoined(
        generated::PeerJoined {
            peer: wire_peer(&record),
        },
    ))?;
    world
        .resource_mut::<N2OutboundQueue>()
        .push(N2OutboundFrame::broadcast(joined));

    let peers = world
        .resource::<N2SessionRoster>()
        .records()
        .map(wire_peer)
        .collect();
    let begin = encode_main(&generated::MainSequenceMessage::SnapshotBegin(
        generated::SnapshotBegin {
            peers: generated::PeerRecordList(peers),
        },
    ))?;
    world
        .resource_mut::<N2OutboundQueue>()
        .push(N2OutboundFrame::direct(edge, begin));
    if let Some(batch) = crate::transaction::encode_snapshot_batch(world)? {
        world
            .resource_mut::<N2OutboundQueue>()
            .push(N2OutboundFrame::direct(edge, batch));
    }
    let complete = encode_main(&generated::MainSequenceMessage::SnapshotComplete(
        generated::SnapshotComplete,
    ))?;
    world
        .resource_mut::<N2OutboundQueue>()
        .push(N2OutboundFrame::direct(edge, complete));
    Ok(())
}

fn process_inbound(world: &mut World) -> Result<()> {
    let frames = std::mem::take(&mut world.resource_mut::<N2InboundQueue>().0);
    for frame in frames {
        let mut cursor = Cursor::new(frame.bytes.as_slice());
        let message = generated::MainSequenceMessage::jaw_read(&mut cursor)?;
        if cursor.position() != frame.bytes.len() as u64 {
            return Err("trailing main-sequence bytes".into());
        }
        match message {
            generated::MainSequenceMessage::JoinRequest(request) => {
                accept_direct_join(world, frame.edge, request)?
            }
            generated::MainSequenceMessage::PeerJoined(joined) => {
                let record = local_peer(joined.peer);
                let is_local = record.uuid == world.resource::<N2PeerIdentity>().uuid;
                world
                    .resource_mut::<N2SessionRoster>()
                    .insert(record.clone());
                if is_local {
                    set_local_allocator(world, record.node)?;
                    *world.resource_mut::<N2SessionStatus>() = N2SessionStatus {
                        phase: N2SessionPhase::Snapshot,
                        local_node: Some(record.node),
                    };
                }
                world
                    .resource_mut::<N2OutboundQueue>()
                    .push(N2OutboundFrame {
                        bytes: frame.bytes,
                        target_edge: None,
                        exclude_edge: Some(frame.edge),
                    });
            }
            generated::MainSequenceMessage::SnapshotBegin(begin) => {
                world
                    .resource_mut::<N2SessionRoster>()
                    .replace(begin.peers.0.into_iter().map(local_peer));
                world.resource_mut::<N2SessionStatus>().phase = N2SessionPhase::Snapshot;
            }
            generated::MainSequenceMessage::SnapshotBatch(batch) => {
                apply_content(world, None, &batch.content.0)?
            }
            generated::MainSequenceMessage::SnapshotComplete(_) => {
                world.resource_mut::<N2SessionStatus>().phase = N2SessionPhase::Live;
            }
            generated::MainSequenceMessage::ContentBatch(batch) => {
                apply_content(world, Some(batch.origin.id), &batch.content.0)?;
                world
                    .resource_mut::<N2OutboundQueue>()
                    .push(N2OutboundFrame {
                        bytes: frame.bytes,
                        target_edge: None,
                        exclude_edge: Some(frame.edge),
                    });
            }
            _ => {
                world
                    .resource_mut::<N2OutboundQueue>()
                    .push(N2OutboundFrame {
                        bytes: frame.bytes,
                        target_edge: None,
                        exclude_edge: Some(frame.edge),
                    });
            }
        }
    }
    Ok(())
}

fn initialize_session(world: &mut World) {
    if world.resource::<N2SessionStatus>().phase != N2SessionPhase::Disconnected {
        return;
    }
    match world.resource::<N2SessionRole>().clone() {
        N2SessionRole::Bookkeeper => {
            world
                .resource_mut::<N2Entities>()
                .set_allocator(0)
                .expect("a fresh Bookkeeper session cannot already contain foreign local IDs");
            if let Some(mut core) = world.get_resource_mut::<crate::core::CoreAssets>() {
                core.set_allocator(0)
                    .expect("setting the Bookkeeper Core asset allocator");
            }
            if let Some(mut audio) = world.get_resource_mut::<crate::audio::AudioAssets>() {
                audio
                    .set_allocator(0)
                    .expect("setting the Bookkeeper Audio asset allocator");
            }
            let session_entity = world
                .spawn((N2Publish, crate::core::N2SessionTime(0.0)))
                .id();
            let id = world.resource_mut::<N2Entities>().ensure(session_entity);
            assert_eq!(
                id.to_bits(),
                0,
                "the Bookkeeper session entity must be EntityID 0"
            );
            world
                .resource_mut::<N2SessionRoster>()
                .insert(N2PeerRecord {
                    uuid: *uuid::Uuid::now_v7().as_bytes(),
                    node: 0,
                    parent: 0,
                    name: "Bookkeeper".into(),
                    connected: true,
                });
            *world.resource_mut::<N2SessionStatus>() = N2SessionStatus {
                phase: N2SessionPhase::Live,
                local_node: Some(0),
            };
            world.resource_mut::<N2SessionClock>().session_entity = Some(session_entity);
        }
        N2SessionRole::Join { .. } => {
            world.resource_mut::<N2SessionStatus>().phase = N2SessionPhase::Joining;
        }
    }
}

fn update_session_time(world: &mut World) {
    let status = *world.resource::<N2SessionStatus>();
    if status
        != (N2SessionStatus {
            phase: N2SessionPhase::Live,
            local_node: Some(0),
        })
    {
        return;
    }
    let now = Instant::now();
    let (entity, seconds, publish) = {
        let clock = world.resource::<N2SessionClock>();
        let seconds = now.duration_since(clock.started).as_secs_f64();
        (
            clock.session_entity,
            seconds,
            seconds as u64 != clock.last_published_second,
        )
    };
    if !publish {
        return;
    }
    let Some(entity) = entity else {
        return;
    };
    if let Some(mut time) = world.get_mut::<crate::core::N2SessionTime>(entity) {
        time.0 = seconds;
    }
    world.resource_mut::<N2SessionClock>().last_published_second = seconds as u64;
}

impl Plugin for N2PeerPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<N2SessionRole>()
            .init_resource::<N2SessionStatus>()
            .init_resource::<N2PeerIdentity>()
            .init_resource::<N2SessionRoster>()
            .init_resource::<N2Ownership>()
            .init_resource::<N2SessionClock>()
            .init_resource::<N2IncomingComponentRegistry>()
            .init_resource::<N2IncomingAssetRegistry>()
            .init_resource::<N2ReplicatedAssets>()
            .init_resource::<N2OutboundQueue>()
            .init_resource::<N2InboundQueue>()
            .configure_sets(First, (N2PeerSet::Transport, N2PeerSet::Apply).chain())
            .add_systems(
                First,
                (initialize_session, process_inbound, update_session_time)
                    .chain()
                    .in_set(N2PeerSet::Apply),
            );
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use bevy::{
        asset::AssetPlugin,
        prelude::{App, MinimalPlugins},
    };

    use super::*;
    use crate::{
        component::N2ComponentPlugin,
        core::{CorePlugin, N2SessionTime},
        transaction::N2TransactionPlugin,
    };

    fn app(role: N2SessionRole) -> App {
        let mut app = App::new();
        app.insert_resource(role)
            .add_plugins((MinimalPlugins, AssetPlugin::default()))
            .add_plugins((
                N2ComponentPlugin,
                N2PeerPlugin,
                N2TransactionPlugin,
                CorePlugin,
            ));
        app
    }

    #[test]
    fn direct_child_join_receives_roster_snapshot_and_allocator() {
        let mut parent = app(N2SessionRole::Bookkeeper);
        let mut child = app(N2SessionRole::Join {
            parent: N2ParentEndpoint::Tcp {
                address: "127.0.0.1:1".into(),
            },
        });
        parent.update();
        child.update();
        parent
            .world_mut()
            .resource_mut::<N2OutboundQueue>()
            .drain()
            .for_each(drop);

        let parent_edge = parent.world_mut().spawn_empty().id();
        let child_edge = child.world_mut().spawn_empty().id();
        let identity = child.world().resource::<N2PeerIdentity>().clone();
        let request = generated::MainSequenceMessage::JoinRequest(generated::JoinRequest {
            uuid: wire_uuid(identity.uuid),
            parent_node: generated::NodeID { id: 0 },
            name: generated::PeerName(identity.name.into_bytes()),
            capabilities: generated::SessionExtensionList(vec![generated::ExtensionID {
                id: generated::EXTENSION_CORE,
            }]),
        });
        parent
            .world_mut()
            .resource_mut::<N2InboundQueue>()
            .push(parent_edge, encode_main(&request).unwrap());
        parent.update();

        let frames: Vec<_> = parent
            .world_mut()
            .resource_mut::<N2OutboundQueue>()
            .drain()
            .collect();
        for frame in frames {
            if frame.target_edge.is_none() || frame.target_edge == Some(parent_edge) {
                child
                    .world_mut()
                    .resource_mut::<N2InboundQueue>()
                    .push(child_edge, frame.bytes);
            }
        }
        child.update();

        let status = *child.world().resource::<N2SessionStatus>();
        assert_eq!(status.phase, N2SessionPhase::Live);
        assert_eq!(status.local_node, Some(1));
        assert!(child.world().resource::<N2SessionRoster>().get(0).is_some());
        assert!(child.world().resource::<N2SessionRoster>().get(1).is_some());
        let session = child.world().resource::<N2Entities>().resolve(0).unwrap();
        assert!(child.world().get::<N2SessionTime>(session).is_some());

        // The child allocator occupies the high 32 bits.
        let local = child.world_mut().spawn(N2Publish).id();
        child.update();
        assert_eq!(
            child
                .world()
                .resource::<N2Entities>()
                .get(local)
                .unwrap()
                .allocator(),
            1
        );

        // Sanity-check that the parent's live update was the new ContentBatch shape.
        let mut saw_batch = false;
        for frame in child.world_mut().resource_mut::<N2OutboundQueue>().drain() {
            let mut cursor = Cursor::new(frame.bytes.as_slice());
            if matches!(
                generated::MainSequenceMessage::jaw_read(&mut cursor),
                Ok(generated::MainSequenceMessage::ContentBatch(_))
            ) {
                saw_batch = true;
            }
        }
        assert!(saw_batch);
    }
}
