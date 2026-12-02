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

#[derive(Resource, Default)]
pub(crate) struct N2SessionRoutes {
    parent_edge: Option<Entity>,
    descendants: HashMap<u32, Entity>,
    pending_joins: HashMap<[u8; 16], Entity>,
    session_ended: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum N2Route {
    Local,
    Edge(Entity),
    Unavailable,
}

impl N2SessionRoutes {
    pub(crate) fn parent_edge(&self) -> Option<Entity> {
        self.parent_edge
    }

    pub(crate) fn set_parent_edge(&mut self, edge: Entity) {
        self.parent_edge = Some(edge);
    }

    pub(crate) fn resolve(
        &self,
        local: u32,
        destination: u32,
        ingress: Option<Entity>,
        roster: &N2SessionRoster,
    ) -> N2Route {
        if destination == local {
            return N2Route::Local;
        }
        if let Some(edge) = self.descendants.get(&destination).copied() {
            return if Some(edge) == ingress {
                N2Route::Unavailable
            } else {
                N2Route::Edge(edge)
            };
        }
        if roster.is_connected(destination) {
            if let Some(edge) = self.parent_edge.filter(|edge| Some(*edge) != ingress) {
                return N2Route::Edge(edge);
            }
        }
        N2Route::Unavailable
    }

    fn remove_nodes(&mut self, nodes: &[u32]) {
        for node in nodes {
            self.descendants.remove(node);
        }
    }

    fn nodes_behind(&mut self, edge: Entity) -> Vec<u32> {
        let mut nodes: Vec<_> = self
            .descendants
            .iter()
            .filter_map(|(node, route)| (*route == edge).then_some(*node))
            .collect();
        nodes.sort_unstable();
        self.remove_nodes(&nodes);
        self.pending_joins.retain(|_, route| *route != edge);
        nodes
    }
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
        if node == generated::LOCAL_ALLOCATOR {
            return Err("NodeID space exhausted".into());
        }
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
pub struct N2SessionClock {
    pub(crate) started: Instant,
    pub(crate) last_published_second: u64,
    pub(crate) session_entity: Option<Entity>,
    remote: Option<RemoteClock>,
}

struct RemoteClock {
    sample: f64,
    anchored: Instant,
    seconds: f64,
    rate: f64,
}

impl RemoteClock {
    fn seconds_at(&self, now: Instant) -> f64 {
        self.seconds + now.duration_since(self.anchored).as_secs_f64() * self.rate
    }
}

impl N2SessionClock {
    /// Estimated monotonic session time, in seconds.
    pub fn seconds(&self) -> Option<f64> {
        if self.session_entity.is_some() {
            Some(self.started.elapsed().as_secs_f64())
        } else {
            self.remote
                .as_ref()
                .map(|clock| clock.seconds_at(Instant::now()))
        }
    }

    pub(crate) fn observe(&mut self, sample: f64) {
        if !sample.is_finite()
            || sample < 0.0
            || self
                .remote
                .as_ref()
                .is_some_and(|clock| sample <= clock.sample)
        {
            return;
        }
        let now = Instant::now();
        let seconds = self
            .remote
            .as_ref()
            .map_or(sample, |clock| clock.seconds_at(now));
        // Correct clock drift by changing its rate without jumping backwards.
        let rate = (1.0 + (sample - seconds) * 0.5).clamp(0.9, 1.1);
        self.remote = Some(RemoteClock {
            sample,
            anchored: now,
            seconds,
            rate,
        });
    }

    pub(crate) fn reset_remote(&mut self) {
        self.remote = None;
    }
}

impl Default for N2SessionClock {
    fn default() -> Self {
        Self {
            started: Instant::now(),
            last_published_second: u64::MAX,
            session_entity: None,
            remote: None,
        }
    }
}

#[derive(Clone)]
pub(crate) struct MirroredAsset {
    pub(crate) handle: UntypedHandle,
    content: Vec<u8>,
    projection: Option<UntypedHandle>,
}

/// Finds the stable Bevy handle for a protocol asset or its native projection.
pub fn replicated_asset_handle<T: Asset>(
    world: &World,
    key: AssetTypeKey,
    id: u64,
) -> Option<Handle<T>> {
    let asset = world
        .get_resource::<N2ReplicatedAssets>()?
        .assets
        .get(&(key, id))?;
    asset.handle.clone().try_typed().ok().or_else(|| {
        let handle: Handle<T> = asset.projection.clone()?.try_typed().ok()?;
        world
            .get_resource::<Assets<T>>()?
            .contains(handle.id())
            .then_some(handle)
    })
}

pub(crate) fn replicated_asset_id<T: Asset>(
    world: &World,
    key: AssetTypeKey,
    handle: &Handle<T>,
) -> Option<u64> {
    world
        .resource::<N2ReplicatedAssets>()
        .id_for_handle(key, handle.id().untyped())
}

#[derive(Resource, Default)]
pub(crate) struct N2ReplicatedAssets {
    assets: HashMap<(AssetTypeKey, u64), MirroredAsset>,
    ids_by_handle: HashMap<(AssetTypeKey, UntypedAssetId), u64>,
}

impl N2ReplicatedAssets {
    #[cfg(feature = "wasm")]
    pub(crate) fn payload(&self, key: AssetTypeKey, raw: u64) -> Option<&[u8]> {
        Some(&self.assets.get(&(key, raw))?.content)
    }

    pub(crate) fn storage_id<T: Asset>(
        &self,
        key: AssetTypeKey,
        raw: u64,
    ) -> Option<bevy::asset::AssetId<T>> {
        self.assets.get(&(key, raw))?.handle.id().try_typed().ok()
    }

    pub(crate) fn id_for_handle(&self, key: AssetTypeKey, handle: UntypedAssetId) -> Option<u64> {
        self.ids_by_handle.get(&(key, handle)).copied()
    }

    fn insert(&mut self, key: (AssetTypeKey, u64), asset: MirroredAsset) {
        self.remove(key);
        self.ids_by_handle.insert((key.0, asset.handle.id()), key.1);
        if let Some(handle) = &asset.projection {
            self.ids_by_handle.insert((key.0, handle.id()), key.1);
        }
        self.assets.insert(key, asset);
    }

    fn remove(&mut self, key: (AssetTypeKey, u64)) -> Option<MirroredAsset> {
        let asset = self.assets.remove(&key)?;
        self.ids_by_handle.remove(&(key.0, asset.handle.id()));
        if let Some(handle) = &asset.projection {
            self.ids_by_handle.remove(&(key.0, handle.id()));
        }
        Some(asset)
    }

    fn set_projection(&mut self, key: (AssetTypeKey, u64), projection: Option<UntypedHandle>) {
        let Some(asset) = self.assets.get_mut(&key) else {
            return;
        };
        if let Some(previous) = &asset.projection {
            if previous.id() != asset.handle.id() {
                self.ids_by_handle.remove(&(key.0, previous.id()));
            }
        }
        if let Some(handle) = &projection {
            self.ids_by_handle.insert((key.0, handle.id()), key.1);
        }
        asset.projection = projection;
    }
}

pub struct IncomingAssetDecodeContext<'a> {
    world: &'a mut World,
    assets: &'a HashMap<(AssetTypeKey, u64), MirroredAsset>,
}

impl IncomingAssetDecodeContext<'_> {
    pub(crate) fn untyped_handle(&self, key: AssetTypeKey, id: u64) -> Option<UntypedHandle> {
        self.assets
            .get(&(key, id))
            .map(|asset| asset.handle.clone())
    }

    pub(crate) fn contains_entity(&self, id: u64) -> bool {
        self.world.resource::<N2Entities>().resolve(id).is_some()
    }

    pub fn handle<T: Asset>(&self, key: AssetTypeKey, id: u64) -> Option<Handle<T>> {
        self.assets.get(&(key, id)).and_then(|asset| {
            asset
                .handle
                .clone()
                .try_typed()
                .ok()
                .or_else(|| asset.projection.clone()?.try_typed().ok())
        })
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
        self.assets.get(&(key, id)).and_then(|asset| {
            asset
                .handle
                .clone()
                .try_typed()
                .ok()
                .or_else(|| asset.projection.clone()?.try_typed().ok())
        })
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
