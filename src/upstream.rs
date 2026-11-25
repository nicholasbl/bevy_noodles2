//! Upstream-authority mirroring.
//!
//! The upstream ECS is deliberately separate from the application world. It
//! stores the last canonical state accepted from the upstream session; the
//! application world is an optimistic mirror and may temporarily diverge while
//! a proposal is in flight.

use std::{
    any::type_name,
    collections::{HashSet, VecDeque},
    io::Cursor,
    marker::PhantomData,
};

use bevy::{
    app::{First, Last, MainScheduleOrder},
    asset::{Asset, Assets, Handle, UntypedAssetId, UntypedHandle},
    ecs::{
        component::Component,
        error::{ContextExt, Result},
        schedule::{IntoScheduleConfigs, ScheduleLabel, SystemSet},
    },
    platform::collections::HashMap,
    prelude::{App, Entity, Plugin, Resource, World},
};
use bytes::Bytes;

use crate::{
    asset::AssetTypeKey,
    component::{ComponentTypeKey, N2Publish, N2Sync},
    generated::{
        self, Content, ContentDeleteComponents, ContentMessage, ContentModifyComponents, EntityID,
        EntityList, JawRead, JawWrite, MainSequenceMessage, ProposedChangeTransaction,
        ProposedContentArray, ProposedContentMessage, ProposedTransactionResult,
    },
};

#[derive(Clone)]
pub struct MirroredAsset {
    pub(crate) shadow: UntypedHandle,
    pub(crate) main: Option<UntypedHandle>,
}

impl MirroredAsset {
    pub fn handle<T: Asset>(&self) -> Handle<T> {
        self.shadow.clone().typed::<T>()
    }
}

/// Identifies the canonical upstream entity mirrored by an entity in either
/// the private shadow world or the application world.
#[derive(Component, Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct N2UpstreamEntity {
    pub id: u64,
}

/// Marks optimistic application state included in an in-flight proposal.
#[derive(Component, Clone, Copy, Debug, Eq, PartialEq)]
pub struct N2PendingUpstream {
    pub transaction_id: u32,
}

/// Prevents an application entity from being considered for upstream
/// writeback without affecting publication to this node's own downstreams.
#[derive(Component, Clone, Copy, Debug, Default)]
pub struct NoN2Upstream;

/// Opts a locally-created standalone entity into upstream creation.
#[derive(Component, Clone, Copy, Debug, Default)]
pub struct N2ProposeUpstream;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum RejectedCreationPolicy {
    #[default]
    Despawn,
    DetachLocal,
    Quarantine,
}

#[derive(Resource, Clone, Debug)]
pub struct N2UpstreamSettings {
    pub rejected_creation_policy: RejectedCreationPolicy,
}

impl Default for N2UpstreamSettings {
    fn default() -> Self {
        Self {
            rejected_creation_policy: RejectedCreationPolicy::Despawn,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum N2UpstreamPhase {
    #[default]
    Disconnected,
    InitialState,
    Live,
}

#[derive(Resource, Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct N2UpstreamStatus {
    pub phase: N2UpstreamPhase,
    pub scene_generation: Option<u64>,
    pub allocation_namespace: Option<u32>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct N2ProposalRejection {
    pub transaction_id: u32,
    pub code: u16,
    pub failed_content_index: u32,
    pub reason: String,
}

#[derive(Resource, Clone, Debug, Default, Eq, PartialEq)]
pub struct N2LastProposalRejection(pub Option<N2ProposalRejection>);

/// A bounded-by-caller queue used by a transport adapter to deliver complete
/// main-sequence messages to the ECS applicator.
#[derive(Resource, Default)]
pub struct N2UpstreamInbox {
    queue: VecDeque<UpstreamInput>,
}

enum UpstreamInput {
    BeginInitialState { allocation_namespace: u32 },
    Packet(Bytes),
    Disconnect,
}

impl N2UpstreamInbox {
    pub fn begin_initial_state(&mut self) {
        self.begin_initial_state_with_namespace(1);
    }

    pub(crate) fn begin_initial_state_with_namespace(&mut self, allocation_namespace: u32) {
        self.queue.push_back(UpstreamInput::BeginInitialState {
            allocation_namespace,
        });
    }

    pub fn push(&mut self, packet: impl Into<Bytes>) {
        self.queue.push_back(UpstreamInput::Packet(packet.into()));
    }

    pub fn disconnect(&mut self) {
        self.queue.push_back(UpstreamInput::Disconnect);
    }
}

/// Complete proposal messages awaiting delivery by the upstream transport.
#[derive(Resource, Default)]
pub struct N2UpstreamOutbox {
    queue: VecDeque<Bytes>,
}

impl N2UpstreamOutbox {
    pub fn pop(&mut self) -> Option<Bytes> {
        self.queue.pop_front()
    }

    pub fn len(&self) -> usize {
        self.queue.len()
    }

    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    pub(crate) fn clear(&mut self) {
        self.queue.clear();
    }

    pub(crate) fn push_front(&mut self, message: Bytes) {
        self.queue.push_front(message);
    }
}

pub struct IncomingDecodeContext<'a> {
    remote_to_shadow: &'a HashMap<u64, Entity>,
    shadow_world: &'a World,
    assets: &'a HashMap<(AssetTypeKey, u64), MirroredAsset>,
}

pub(crate) type AuthorityMutation = Box<dyn FnOnce(&mut World) -> Result<()> + 'static>;

pub struct StagedAuthorityAsset {
    pub(crate) key: AssetTypeKey,
    pub(crate) raw: u64,
    pub(crate) mirror: MirroredAsset,
    pub(crate) commit: AuthorityMutation,
    pub(crate) cleanup: AuthorityMutation,
    pub(crate) replacing: bool,
}

pub trait N2AuthorityAssetCodec: Send + Sync + 'static {
    const TYPE: AssetTypeKey;

    fn stage(
        world: &mut World,
        raw: u64,
        content: &[u8],
        available: &HashMap<(AssetTypeKey, u64), MirroredAsset>,
    ) -> Result<StagedAuthorityAsset>;
}

#[derive(Clone, Copy)]
pub(crate) struct AuthorityAssetRegistration {
    pub(crate) key: AssetTypeKey,
    pub(crate) stage: fn(
        &mut World,
        u64,
        &[u8],
        &HashMap<(AssetTypeKey, u64), MirroredAsset>,
    ) -> Result<StagedAuthorityAsset>,
}

#[derive(Resource, Default)]
pub struct N2AuthorityAssetRegistry {
    registrations: Vec<AuthorityAssetRegistration>,
}

impl N2AuthorityAssetRegistry {
    pub(crate) fn registrations(&self) -> impl Iterator<Item = AuthorityAssetRegistration> + '_ {
        self.registrations.iter().copied()
    }
}

#[derive(Resource, Default)]
pub(crate) struct N2AuthorityAssetState {
    pub(crate) assets: HashMap<(AssetTypeKey, u64), MirroredAsset>,
}

pub trait N2AuthorityAssetAppExt {
    fn register_n2_authority_asset<T: N2AuthorityAssetCodec>(&mut self) -> &mut Self;
}

impl N2AuthorityAssetAppExt for App {
    fn register_n2_authority_asset<T: N2AuthorityAssetCodec>(&mut self) -> &mut Self {
        self.init_resource::<N2AuthorityAssetRegistry>()
            .init_resource::<N2AuthorityAssetState>();
        let mut registry = self.world_mut().resource_mut::<N2AuthorityAssetRegistry>();
        if registry
            .registrations
            .iter()
            .any(|entry| entry.key == T::TYPE)
        {
            panic!("duplicate NOODLES2 authority asset codec for {:?}", T::TYPE);
        }
        registry.registrations.push(AuthorityAssetRegistration {
            key: T::TYPE,
            stage: T::stage,
        });
        self
    }
}

impl IncomingDecodeContext<'_> {
    pub fn entity(&self, id: u64) -> Option<Entity> {
        self.remote_to_shadow.get(&id).copied()
    }

    pub fn asset<T: Asset>(&self, key: AssetTypeKey, id: u64) -> Option<Handle<T>> {
        let context = IncomingAssetDecodeContext {
            world: self.shadow_world,
            assets: self.assets,
        };
        context.handle(key, id)
    }
}

pub struct IncomingMirrorContext<'a> {
    shadow_to_main: &'a HashMap<Entity, Entity>,
    main_asset_by_shadow: &'a HashMap<UntypedAssetId, UntypedHandle>,
}

impl IncomingMirrorContext<'_> {
    pub fn entity(&self, shadow: Entity) -> Option<Entity> {
        self.shadow_to_main.get(&shadow).copied()
    }

    pub fn asset<T: Asset>(&self, shadow: &Handle<T>) -> Option<Handle<T>> {
        self.main_asset_by_shadow
            .get(&shadow.id().untyped())
            .map(|handle| handle.clone().typed::<T>())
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

/// The incoming half of a symmetric component codec. Its `Component` is the
/// same ordinary Bevy type observed by the corresponding outgoing projection.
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
pub(crate) struct IncomingRegistration {
    pub(crate) key: ComponentTypeKey,
    name: &'static str,
    modify: fn(
        &mut ShadowScene,
        Option<&mut World>,
        &HashSet<(ComponentTypeKey, u64)>,
        u32,
        &[u8],
    ) -> Result<()>,
    delete: fn(
        &mut ShadowScene,
        Option<&mut World>,
        &HashSet<(ComponentTypeKey, u64)>,
        &[EntityID],
    ) -> Result<()>,
    mirror_all: fn(&ShadowScene, &mut World) -> Result<()>,
    collect_proposal: fn(
        &ShadowScene,
        &World,
        &HashMap<Entity, u64>,
        &HashMap<UntypedAssetId, (AssetTypeKey, u64)>,
        &mut Vec<ProposedContentMessage>,
        &mut Vec<PendingComponent>,
    ) -> Result<()>,
    encode_main: fn(
        &World,
        Entity,
        &HashMap<Entity, u64>,
        &HashMap<UntypedAssetId, (AssetTypeKey, u64)>,
    ) -> Result<Option<Vec<u8>>>,
    rollback: fn(&ShadowScene, &mut World, u64) -> Result<()>,
    pub(crate) stage_authority_modify: fn(
        &World,
        &HashMap<u64, Entity>,
        &HashMap<(AssetTypeKey, u64), MirroredAsset>,
        u32,
        &[u8],
    ) -> Result<Vec<AuthorityMutation>>,
    pub(crate) stage_authority_delete:
        fn(&World, &HashMap<u64, Entity>, &[EntityID]) -> Result<Vec<AuthorityMutation>>,
}

#[derive(Resource, Default)]
pub struct N2IncomingComponentRegistry {
    registrations: Vec<IncomingRegistration>,
}

impl N2IncomingComponentRegistry {
    pub fn registered_types(&self) -> impl Iterator<Item = ComponentTypeKey> + '_ {
        self.registrations.iter().map(|entry| entry.key)
    }

    pub(crate) fn registration(&self, key: ComponentTypeKey) -> Option<&IncomingRegistration> {
        self.registrations.iter().find(|entry| entry.key == key)
    }

    pub(crate) fn registrations(&self) -> impl Iterator<Item = IncomingRegistration> + '_ {
        self.registrations.iter().copied()
    }
}

pub trait N2IncomingAppExt {
    fn register_n2_incoming_component<T: N2IncomingComponent>(&mut self) -> &mut Self;
}

impl N2IncomingAppExt for App {
    fn register_n2_incoming_component<T: N2IncomingComponent>(&mut self) -> &mut Self {
        self.init_resource::<N2IncomingComponentRegistry>();
        let mut registry = self
            .world_mut()
            .resource_mut::<N2IncomingComponentRegistry>();
        if let Some(existing) = registry
            .registrations
            .iter()
            .find(|entry| entry.key == T::TYPE)
        {
            panic!(
                "NOODLES2 incoming component ID {:?} registered by both {} and {}",
                T::TYPE,
                existing.name,
                type_name::<T>()
            );
        }
        registry.registrations.push(IncomingRegistration {
            key: T::TYPE,
            name: type_name::<T>(),
            modify: modify_component::<T>,
            delete: delete_component::<T>,
            mirror_all: mirror_all_components::<T>,
            collect_proposal: collect_component_proposal::<T>,
            encode_main: encode_main_component::<T>,
            rollback: rollback_component::<T>,
            stage_authority_modify: stage_authority_modify::<T>,
            stage_authority_delete: stage_authority_delete::<T>,
        });
        self
    }
}

pub struct IncomingAssetDecodeContext<'a> {
    world: &'a World,
    assets: &'a HashMap<(AssetTypeKey, u64), MirroredAsset>,
}

impl IncomingAssetDecodeContext<'_> {
    pub fn handle<T: Asset>(&self, key: AssetTypeKey, id: u64) -> Option<Handle<T>> {
        self.assets
            .get(&(key, id))
            .map(|asset| asset.shadow.clone().typed::<T>())
    }

    pub fn asset<T: Asset>(&self, key: AssetTypeKey, id: u64) -> Option<&T> {
        let handle = self.handle::<T>(key, id)?;
        self.world.get_resource::<Assets<T>>()?.get(&handle)
    }
}

pub trait N2IncomingAsset: Send + Sync + 'static {
    type Asset: Asset + Clone;
    const TYPE: AssetTypeKey;
    const MIRROR_TO_MAIN: bool = true;

    fn decode(
        reader: &mut Cursor<&[u8]>,
        context: &IncomingAssetDecodeContext<'_>,
    ) -> Result<Self::Asset>;
}

#[derive(Clone, Copy)]
struct IncomingAssetRegistration {
    key: AssetTypeKey,
    name: &'static str,
    modify: fn(&mut ShadowScene, Option<&mut World>, u64, &[u8]) -> Result<()>,
    discard: fn(&mut ShadowScene, Option<&mut World>, u64) -> Result<()>,
    delete: fn(&mut ShadowScene, Option<&mut World>, u64) -> Result<()>,
    mirror_all: fn(&mut ShadowScene, &mut World) -> Result<()>,
    rollback: fn(&ShadowScene, &mut World, u64) -> Result<()>,
}

#[derive(Resource, Default)]
pub struct N2IncomingAssetRegistry {
    registrations: Vec<IncomingAssetRegistration>,
}

pub trait N2UpstreamAssetSource: Send + Sync + 'static {
    fn collect(world: &World, context: &mut UpstreamAssetProposalContext<'_>) -> Result<()>;

    fn fingerprint(
        _world: &World,
        _main: UntypedAssetId,
        _key: AssetTypeKey,
    ) -> Result<Option<u64>> {
        Ok(None)
    }
}

#[derive(Clone, Copy)]
struct UpstreamAssetSourceRegistration {
    collect: fn(&World, &mut UpstreamAssetProposalContext<'_>) -> Result<()>,
    fingerprint: fn(&World, UntypedAssetId, AssetTypeKey) -> Result<Option<u64>>,
}

#[derive(Resource, Default)]
pub struct N2UpstreamAssetSourceRegistry {
    registrations: Vec<UpstreamAssetSourceRegistration>,
}

pub trait N2UpstreamAssetSourceAppExt {
    fn register_n2_upstream_asset_source<T: N2UpstreamAssetSource>(&mut self) -> &mut Self;
}

impl N2UpstreamAssetSourceAppExt for App {
    fn register_n2_upstream_asset_source<T: N2UpstreamAssetSource>(&mut self) -> &mut Self {
        self.init_resource::<N2UpstreamAssetSourceRegistry>();
        self.world_mut()
            .resource_mut::<N2UpstreamAssetSourceRegistry>()
            .registrations
            .push(UpstreamAssetSourceRegistration {
                collect: T::collect,
                fingerprint: T::fingerprint,
            });
        self
    }
}

pub struct UpstreamAssetProposalContext<'a> {
    namespace: u32,
    next_local: &'a mut HashMap<AssetTypeKey, u64>,
    relevant_entities: &'a HashMap<Entity, u64>,
    asset_ids: &'a mut HashMap<UntypedAssetId, (AssetTypeKey, u64)>,
    operations: &'a mut Vec<ProposedContentMessage>,
    pending: &'a mut Vec<PendingAsset>,
    canonical_world: &'a World,
    canonical_assets: &'a HashMap<(AssetTypeKey, u64), MirroredAsset>,
}

impl UpstreamAssetProposalContext<'_> {
    pub fn relevant_entities(&self) -> impl Iterator<Item = Entity> + '_ {
        self.relevant_entities.keys().copied()
    }

    pub fn asset_id(&self, id: UntypedAssetId) -> Option<(AssetTypeKey, u64)> {
        self.asset_ids.get(&id).copied()
    }

    pub fn canonical_asset<T: Asset>(&self, key: AssetTypeKey, raw: u64) -> Option<&T> {
        let handle = self
            .canonical_assets
            .get(&(key, raw))?
            .shadow
            .clone()
            .typed::<T>();
        self.canonical_world
            .get_resource::<Assets<T>>()?
            .get(&handle)
    }

    pub fn allocate(&mut self, key: AssetTypeKey) -> Result<u64> {
        let next = self.next_local.entry(key).or_default();
        if *next > u64::from(u32::MAX) {
            return Err("upstream proposal asset local-ID space exhausted".into());
        }
        let raw = (u64::from(self.namespace) << 32) | *next;
        *next = next
            .checked_add(1)
            .context("upstream proposal asset local-ID space exhausted")?;
        Ok(raw)
    }

    pub fn modify_asset(&mut self, key: AssetTypeKey, raw: u64, content: Vec<u8>) {
        self.operations.push(ProposedContentMessage::ModifyAsset(
            generated::ContentModifyAsset {
                an_asset: generated::AnAsset {
                    asset_type: generated::AssetTypeID {
                        extension: generated::ExtensionID { id: key.extension },
                        identifier: key.identifier,
                    },
                    asset_id: generated::AssetID { id: raw },
                },
                content: Content(content),
            },
        ));
        self.pending.push(PendingAsset {
            key,
            remote: raw,
            main: None,
            fingerprint: None,
        });
    }

    pub fn bind_main_asset(&mut self, main: UntypedAssetId, key: AssetTypeKey, raw: u64) {
        self.bind_main_asset_revision(main, key, raw, None);
    }

    pub fn bind_main_asset_revision(
        &mut self,
        main: UntypedAssetId,
        key: AssetTypeKey,
        raw: u64,
        fingerprint: Option<u64>,
    ) {
        self.asset_ids.insert(main, (key, raw));
        self.pending.push(PendingAsset {
            key,
            remote: raw,
            main: Some(main),
            fingerprint,
        });
    }
}

pub trait N2IncomingAssetAppExt {
    fn register_n2_incoming_asset<T: N2IncomingAsset>(&mut self) -> &mut Self;
}

impl N2IncomingAssetAppExt for App {
    fn register_n2_incoming_asset<T: N2IncomingAsset>(&mut self) -> &mut Self {
        self.init_resource::<N2IncomingAssetRegistry>();
        let mut registry = self.world_mut().resource_mut::<N2IncomingAssetRegistry>();
        if let Some(existing) = registry
            .registrations
            .iter()
            .find(|entry| entry.key == T::TYPE)
        {
            panic!(
                "NOODLES2 incoming asset ID {:?} registered by both {} and {}",
                T::TYPE,
                existing.name,
                type_name::<T>()
            );
        }
        registry.registrations.push(IncomingAssetRegistration {
            key: T::TYPE,
            name: type_name::<T>(),
            modify: modify_asset::<T>,
            discard: discard_asset::<T>,
            delete: delete_asset::<T>,
            mirror_all: mirror_all_assets::<T>,
            rollback: rollback_asset::<T>,
        });
        self
    }
}

#[derive(Default)]
struct ShadowScene {
    world: World,
    remote_to_shadow: HashMap<u64, Entity>,
    shadow_to_remote: HashMap<Entity, u64>,
    shadow_to_main: HashMap<Entity, Entity>,
    main_to_shadow: HashMap<Entity, Entity>,
    adopted_main_by_remote: HashMap<u64, Entity>,
    assets: HashMap<(AssetTypeKey, u64), MirroredAsset>,
    main_asset_by_shadow: HashMap<UntypedAssetId, UntypedHandle>,
    remote_asset_by_shadow: HashMap<UntypedAssetId, (AssetTypeKey, u64)>,
    remote_asset_by_main: HashMap<UntypedAssetId, (AssetTypeKey, u64)>,
}

impl ShadowScene {
    fn create_entity(&mut self, main: Option<&mut World>, remote: u64) -> Result<()> {
        if self.remote_to_shadow.contains_key(&remote) {
            return Err("creating an already-live upstream entity".into());
        }
        let shadow = self.world.spawn(N2UpstreamEntity { id: remote }).id();
        self.remote_to_shadow.insert(remote, shadow);
        self.shadow_to_remote.insert(shadow, remote);

        if let Some(main) = main {
            let local = if let Some(local) = self.adopted_main_by_remote.remove(&remote) {
                main.entity_mut(local)
                    .insert((N2UpstreamEntity { id: remote }, N2Publish))
                    .remove::<N2ProposeUpstream>();
                local
            } else {
                main.spawn((N2UpstreamEntity { id: remote }, N2Publish))
                    .id()
            };
            self.shadow_to_main.insert(shadow, local);
            self.main_to_shadow.insert(local, shadow);
        }
        Ok(())
    }

    fn delete_entity(&mut self, main: Option<&mut World>, remote: u64) -> Result<()> {
        let shadow = self
            .remote_to_shadow
            .remove(&remote)
            .context("deleting an unknown upstream entity")?;
        self.shadow_to_remote.remove(&shadow);
        self.world.despawn(shadow);
        if let Some(local) = self.shadow_to_main.remove(&shadow) {
            self.main_to_shadow.remove(&local);
            if let Some(main) = main
                && main.entities().contains(local)
            {
                main.despawn(local);
            }
        }
        Ok(())
    }

    fn ensure_main_entity(&mut self, main: &mut World, shadow: Entity) -> Result<Entity> {
        if let Some(local) = self.shadow_to_main.get(&shadow) {
            return Ok(*local);
        }
        let remote = *self
            .shadow_to_remote
            .get(&shadow)
            .context("mirroring an unindexed shadow entity")?;
        let local = main
            .spawn((N2UpstreamEntity { id: remote }, N2Publish))
            .id();
        self.shadow_to_main.insert(shadow, local);
        self.main_to_shadow.insert(local, shadow);
        Ok(local)
    }
}

#[derive(Resource, Default)]
struct N2UpstreamState {
    committed: ShadowScene,
    initial: Option<(Option<u64>, ShadowScene)>,
    next_transaction_id: u32,
    allocation_namespace: Option<u32>,
    next_entity_local: u64,
    next_asset_local: HashMap<AssetTypeKey, u64>,
    proposed_asset_by_main: HashMap<UntypedAssetId, (AssetTypeKey, u64)>,
    pending: Option<PendingProposal>,
}

struct PendingProposal {
    transaction_id: u32,
    components: Vec<PendingComponent>,
    creations: Vec<PendingCreation>,
    deletions: Vec<PendingDeletion>,
    assets: Vec<PendingAsset>,
    observed_transaction: bool,
}

struct PendingComponent {
    key: ComponentTypeKey,
    remote: u64,
    main: Entity,
    proposed: Option<Vec<u8>>,
}

struct PendingCreation {
    remote: u64,
    main: Entity,
}

struct PendingDeletion {
    remote: u64,
    former_main: Entity,
}

struct PendingAsset {
    key: AssetTypeKey,
    remote: u64,
    main: Option<UntypedAssetId>,
    fingerprint: Option<u64>,
}

#[derive(ScheduleLabel, Clone, Debug, Eq, Hash, PartialEq)]
pub struct N2Inbound;

#[derive(SystemSet, Clone, Debug, Eq, Hash, PartialEq)]
pub enum N2InboundSet {
    Transport,
    Apply,
}

#[derive(ScheduleLabel, Clone, Debug, Eq, Hash, PartialEq)]
pub struct N2UpstreamSync;

pub struct N2UpstreamPlugin;

impl Plugin for N2UpstreamPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<N2UpstreamSettings>()
            .init_resource::<N2UpstreamStatus>()
            .init_resource::<N2UpstreamInbox>()
            .init_resource::<N2UpstreamOutbox>()
            .init_resource::<N2LastProposalRejection>()
            .init_resource::<N2IncomingComponentRegistry>()
            .init_resource::<N2IncomingAssetRegistry>()
            .init_resource::<N2AuthorityAssetRegistry>()
            .init_resource::<N2AuthorityAssetState>()
            .init_resource::<N2UpstreamAssetSourceRegistry>()
            .init_resource::<N2UpstreamState>()
            .init_schedule(N2Inbound)
            .init_schedule(N2UpstreamSync)
            .configure_sets(
                N2Inbound,
                (N2InboundSet::Transport, N2InboundSet::Apply).chain(),
            )
            .add_systems(N2Inbound, apply_upstream_input.in_set(N2InboundSet::Apply))
            .add_systems(N2UpstreamSync, assemble_upstream_proposal);
        crate::upstream_transport::install(app);
        let mut order = app.world_mut().resource_mut::<MainScheduleOrder>();
        order.insert_before(First, N2Inbound);
        if order.labels.contains(&N2Sync.intern()) {
            order.insert_before(N2Sync, N2UpstreamSync);
        } else {
            order.insert_after(Last, N2UpstreamSync);
        }
    }
}

fn clear_upstream_scene(world: &mut World, state: &mut N2UpstreamState) {
    for local in state
        .committed
        .main_to_shadow
        .keys()
        .copied()
        .collect::<Vec<_>>()
    {
        if world.entities().contains(local) {
            world.despawn(local);
        }
    }
    state.committed = ShadowScene::default();
    state.initial = None;
}

fn component_key(component: generated::ComponentTypeID) -> ComponentTypeKey {
    ComponentTypeKey::new(component.extension.id, component.identifier)
}

fn asset_key(asset: generated::AssetTypeID) -> AssetTypeKey {
    AssetTypeKey {
        extension: asset.extension.id,
        identifier: asset.identifier,
    }
}

fn modify_asset<T: N2IncomingAsset>(
    scene: &mut ShadowScene,
    mut main: Option<&mut World>,
    remote: u64,
    content: &[u8],
) -> Result<()> {
    let mut reader = Cursor::new(content);
    let value = T::decode(
        &mut reader,
        &IncomingAssetDecodeContext {
            world: &scene.world,
            assets: &scene.assets,
        },
    )?;
    if reader.position() != content.len() as u64 {
        return Err("trailing bytes in an upstream asset payload".into());
    }
    let main_value = value.clone();

    if !scene.world.contains_resource::<Assets<T::Asset>>() {
        scene.world.insert_resource(Assets::<T::Asset>::default());
    }
    let existing = scene.assets.get(&(T::TYPE, remote)).cloned();
    let shadow_handle = if let Some(existing) = &existing {
        let handle = existing.shadow.clone().typed::<T::Asset>();
        scene
            .world
            .resource_mut::<Assets<T::Asset>>()
            .insert(handle.id(), value)
            .context("replacing a shadow upstream asset")?;
        handle
    } else {
        scene.world.resource_mut::<Assets<T::Asset>>().add(value)
    };

    let main_handle = if T::MIRROR_TO_MAIN {
        if let Some(main) = main.as_deref_mut() {
            if !main.contains_resource::<Assets<T::Asset>>() {
                main.insert_resource(Assets::<T::Asset>::default());
            }
            Some(
                if let Some(existing) = existing.as_ref().and_then(|entry| entry.main.as_ref()) {
                    let handle = existing.clone().typed::<T::Asset>();
                    main.resource_mut::<Assets<T::Asset>>()
                        .insert(handle.id(), main_value)
                        .context("replacing a mirrored upstream asset")?;
                    handle
                } else {
                    main.resource_mut::<Assets<T::Asset>>().add(main_value)
                },
            )
        } else {
            None
        }
    } else {
        None
    };

    let shadow_untyped = shadow_handle.clone().untyped();
    scene
        .remote_asset_by_shadow
        .insert(shadow_handle.id().untyped(), (T::TYPE, remote));
    if let Some(main_handle) = &main_handle {
        scene
            .main_asset_by_shadow
            .insert(shadow_handle.id().untyped(), main_handle.clone().untyped());
        scene
            .remote_asset_by_main
            .insert(main_handle.id().untyped(), (T::TYPE, remote));
    }
    scene.assets.insert(
        (T::TYPE, remote),
        MirroredAsset {
            shadow: shadow_untyped,
            main: main_handle.map(Handle::untyped),
        },
    );
    Ok(())
}

fn discard_asset<T: N2IncomingAsset>(
    _scene: &mut ShadowScene,
    _main: Option<&mut World>,
    _remote: u64,
) -> Result<()> {
    // Component-held Bevy handles already provide shared ownership. Keeping
    // the weak identity map while dropping table roots will be added when the
    // upstream asset table grows explicit discarded state.
    Ok(())
}

fn delete_asset<T: N2IncomingAsset>(
    scene: &mut ShadowScene,
    mut main: Option<&mut World>,
    remote: u64,
) -> Result<()> {
    let asset = scene
        .assets
        .remove(&(T::TYPE, remote))
        .context("deleting an unknown upstream asset")?;
    let shadow = asset.shadow.clone().typed::<T::Asset>();
    scene.remote_asset_by_shadow.remove(&shadow.id().untyped());
    scene.main_asset_by_shadow.remove(&shadow.id().untyped());
    if let Some(mut assets) = scene.world.get_resource_mut::<Assets<T::Asset>>() {
        assets.remove(shadow.id());
    }
    if let Some(main_handle) = asset.main {
        let main_handle = main_handle.typed::<T::Asset>();
        scene
            .remote_asset_by_main
            .remove(&main_handle.id().untyped());
        if let Some(main) = main.as_deref_mut()
            && let Some(mut assets) = main.get_resource_mut::<Assets<T::Asset>>()
        {
            assets.remove(main_handle.id());
        }
    }
    Ok(())
}

fn mirror_all_assets<T: N2IncomingAsset>(scene: &mut ShadowScene, main: &mut World) -> Result<()> {
    if !T::MIRROR_TO_MAIN {
        return Ok(());
    }
    if !main.contains_resource::<Assets<T::Asset>>() {
        main.insert_resource(Assets::<T::Asset>::default());
    }
    let keys: Vec<(AssetTypeKey, u64)> = scene
        .assets
        .keys()
        .filter(|(key, _)| *key == T::TYPE)
        .copied()
        .collect();
    for key in keys {
        let entry = scene.assets.get(&key).unwrap().clone();
        if entry.main.is_some() {
            continue;
        }
        let shadow_handle = entry.shadow.clone().typed::<T::Asset>();
        let value = scene
            .world
            .resource::<Assets<T::Asset>>()
            .get(&shadow_handle)
            .context("materializing a missing shadow asset")?
            .clone();
        let main_handle = main.resource_mut::<Assets<T::Asset>>().add(value);
        scene
            .main_asset_by_shadow
            .insert(shadow_handle.id().untyped(), main_handle.clone().untyped());
        scene
            .remote_asset_by_main
            .insert(main_handle.id().untyped(), key);
        scene.assets.get_mut(&key).unwrap().main = Some(main_handle.untyped());
    }
    Ok(())
}

fn rollback_asset<T: N2IncomingAsset>(
    scene: &ShadowScene,
    main: &mut World,
    remote: u64,
) -> Result<()> {
    if !T::MIRROR_TO_MAIN {
        return Ok(());
    }
    let mirrored = scene
        .assets
        .get(&(T::TYPE, remote))
        .context("rolling back an unknown upstream asset")?;
    let shadow_handle = mirrored.shadow.clone().typed::<T::Asset>();
    let main_handle = mirrored
        .main
        .clone()
        .context("rolling back an unmirrored upstream asset")?
        .typed::<T::Asset>();
    let value = scene
        .world
        .resource::<Assets<T::Asset>>()
        .get(&shadow_handle)
        .context("rolling back an unavailable shadow asset")?
        .clone();
    main.resource_mut::<Assets<T::Asset>>()
        .insert(main_handle.id(), value)
        .context("restoring the authoritative asset value")?;
    Ok(())
}

fn modify_component<T: N2IncomingComponent>(
    scene: &mut ShadowScene,
    mut main: Option<&mut World>,
    preserve: &HashSet<(ComponentTypeKey, u64)>,
    count: u32,
    content: &[u8],
) -> Result<()> {
    let mut reader = Cursor::new(content);
    for _ in 0..count {
        let remote = EntityID::jaw_read(&mut reader)?.id;
        let shadow = *scene
            .remote_to_shadow
            .get(&remote)
            .context("modifying a component on an unknown upstream entity")?;
        let value = T::decode(
            &mut reader,
            &IncomingDecodeContext {
                remote_to_shadow: &scene.remote_to_shadow,
                shadow_world: &scene.world,
                assets: &scene.assets,
            },
        )?;
        scene.world.entity_mut(shadow).insert(value);

        if let Some(main) = main.as_deref_mut()
            && !preserve.contains(&(T::TYPE, remote))
        {
            let local = scene.ensure_main_entity(main, shadow)?;
            let mirrored = {
                let source = scene
                    .world
                    .get::<T::Component>(shadow)
                    .expect("the incoming component was just inserted");
                T::mirror(
                    source,
                    &IncomingMirrorContext {
                        shadow_to_main: &scene.shadow_to_main,
                        main_asset_by_shadow: &scene.main_asset_by_shadow,
                    },
                )?
            };
            main.entity_mut(local).insert(mirrored);
        }
    }
    if reader.position() != content.len() as u64 {
        return Err("trailing bytes in a component modification batch".into());
    }
    Ok(())
}

fn delete_component<T: N2IncomingComponent>(
    scene: &mut ShadowScene,
    mut main: Option<&mut World>,
    preserve: &HashSet<(ComponentTypeKey, u64)>,
    entities: &[EntityID],
) -> Result<()> {
    for remote in entities {
        let remote = remote.id;
        let shadow = *scene
            .remote_to_shadow
            .get(&remote)
            .context("deleting a component from an unknown upstream entity")?;
        scene.world.entity_mut(shadow).remove::<T::Component>();
        if let Some(main) = main.as_deref_mut()
            && !preserve.contains(&(T::TYPE, remote))
            && let Some(local) = scene.shadow_to_main.get(&shadow).copied()
            && main.entities().contains(local)
        {
            main.entity_mut(local).remove::<T::Component>();
        }
    }
    Ok(())
}

fn mirror_all_components<T: N2IncomingComponent>(
    scene: &ShadowScene,
    main: &mut World,
) -> Result<()> {
    for (&shadow, &local) in &scene.shadow_to_main {
        let Some(source) = scene.world.get::<T::Component>(shadow) else {
            continue;
        };
        let mirrored = T::mirror(
            source,
            &IncomingMirrorContext {
                shadow_to_main: &scene.shadow_to_main,
                main_asset_by_shadow: &scene.main_asset_by_shadow,
            },
        )?;
        main.entity_mut(local).insert(mirrored);
    }
    Ok(())
}

fn encode_component<T: N2IncomingComponent>(
    value: Option<&T::Component>,
    entity_ids: &HashMap<Entity, u64>,
    asset_ids: &HashMap<UntypedAssetId, (AssetTypeKey, u64)>,
) -> Result<Option<Vec<u8>>> {
    value
        .map(|value| {
            let mut output = Vec::new();
            T::encode_upstream(
                value,
                &UpstreamEncodeContext {
                    entity_ids,
                    asset_ids,
                },
                &mut output,
            )?;
            Ok(output)
        })
        .transpose()
}

fn collect_component_proposal<T: N2IncomingComponent>(
    scene: &ShadowScene,
    main: &World,
    main_entity_ids: &HashMap<Entity, u64>,
    main_asset_ids: &HashMap<UntypedAssetId, (AssetTypeKey, u64)>,
    operations: &mut Vec<ProposedContentMessage>,
    pending: &mut Vec<PendingComponent>,
) -> Result<()> {
    let mut entities: Vec<(u64, Entity, Entity)> = scene
        .remote_to_shadow
        .iter()
        .filter_map(|(remote, shadow)| {
            scene
                .shadow_to_main
                .get(shadow)
                .map(|main| (*remote, *shadow, *main))
        })
        .collect();
    entities.sort_unstable_by_key(|(remote, _, _)| *remote);

    let mut modified = Vec::new();
    let mut modified_count = 0u32;
    let mut deleted = Vec::new();
    for (remote, shadow, local) in entities {
        if !main.entities().contains(local) || main.get::<NoN2Upstream>(local).is_some() {
            continue;
        }
        let shadow_value = encode_component::<T>(
            scene.world.get::<T::Component>(shadow),
            &scene.shadow_to_remote,
            &scene.remote_asset_by_shadow,
        )?;
        let main_value = encode_component::<T>(
            main.get::<T::Component>(local),
            main_entity_ids,
            main_asset_ids,
        )?;
        if shadow_value == main_value {
            continue;
        }

        pending.push(PendingComponent {
            key: T::TYPE,
            remote,
            main: local,
            proposed: main_value.clone(),
        });
        match main_value {
            Some(payload) => {
                EntityID { id: remote }.jaw_write(&mut modified)?;
                modified.extend_from_slice(&payload);
                modified_count = modified_count
                    .checked_add(1)
                    .context("counting proposed component modifications")?;
            }
            None => deleted.push(EntityID { id: remote }),
        }
    }

    if modified_count != 0 {
        operations.push(ProposedContentMessage::ModifyComponents(
            ContentModifyComponents {
                component: T::TYPE.to_wire(),
                count: modified_count,
                content: Content(modified),
            },
        ));
    }
    if !deleted.is_empty() {
        operations.push(ProposedContentMessage::DeleteComponents(
            ContentDeleteComponents {
                component: T::TYPE.to_wire(),
                list: EntityList(deleted),
            },
        ));
    }
    Ok(())
}

fn encode_main_component<T: N2IncomingComponent>(
    main: &World,
    entity: Entity,
    entity_ids: &HashMap<Entity, u64>,
    asset_ids: &HashMap<UntypedAssetId, (AssetTypeKey, u64)>,
) -> Result<Option<Vec<u8>>> {
    encode_component::<T>(main.get::<T::Component>(entity), entity_ids, asset_ids)
}

fn rollback_component<T: N2IncomingComponent>(
    scene: &ShadowScene,
    main: &mut World,
    remote: u64,
) -> Result<()> {
    let shadow = *scene
        .remote_to_shadow
        .get(&remote)
        .context("rolling back an unknown upstream entity")?;
    let local = *scene
        .shadow_to_main
        .get(&shadow)
        .context("rolling back an unmirrored upstream entity")?;
    if let Some(source) = scene.world.get::<T::Component>(shadow) {
        let value = T::mirror(
            source,
            &IncomingMirrorContext {
                shadow_to_main: &scene.shadow_to_main,
                main_asset_by_shadow: &scene.main_asset_by_shadow,
            },
        )?;
        main.entity_mut(local).insert(value);
    } else {
        main.entity_mut(local).remove::<T::Component>();
    }
    Ok(())
}

fn stage_authority_modify<T: N2IncomingComponent>(
    world: &World,
    entities: &HashMap<u64, Entity>,
    assets: &HashMap<(AssetTypeKey, u64), MirroredAsset>,
    count: u32,
    content: &[u8],
) -> Result<Vec<AuthorityMutation>> {
    let mut reader = Cursor::new(content);
    let mut mutations = Vec::new();
    for _ in 0..count {
        let remote = EntityID::jaw_read(&mut reader)?.id;
        let entity = *entities
            .get(&remote)
            .context("proposal modifies a component on an unknown entity")?;
        let value = T::decode(
            &mut reader,
            &IncomingDecodeContext {
                remote_to_shadow: entities,
                shadow_world: world,
                assets,
            },
        )?;
        mutations.push(Box::new(move |world: &mut World| {
            world.entity_mut(entity).insert(value);
            Ok(())
        }) as AuthorityMutation);
    }
    if reader.position() != content.len() as u64 {
        return Err("trailing bytes in a proposed component modification batch".into());
    }
    Ok(mutations)
}

fn stage_authority_delete<T: N2IncomingComponent>(
    world: &World,
    entities: &HashMap<u64, Entity>,
    ids: &[EntityID],
) -> Result<Vec<AuthorityMutation>> {
    ids.iter()
        .map(|id| {
            let raw = id.id;
            let entity = *entities
                .get(&raw)
                .context("proposal deletes a component from an unknown entity")?;
            if world.get::<T::Component>(entity).is_none() {
                return Err("proposal deletes a component that is not present".into());
            }
            Ok(Box::new(move |world: &mut World| {
                world.entity_mut(entity).remove::<T::Component>();
                Ok(())
            }) as AuthorityMutation)
        })
        .collect()
}

fn apply_content(
    scene: &mut ShadowScene,
    mut main: Option<&mut World>,
    registrations: &[IncomingRegistration],
    asset_registrations: &[IncomingAssetRegistration],
    content: &[ContentMessage],
    preserve: &HashSet<(ComponentTypeKey, u64)>,
    preserve_assets: &HashSet<(AssetTypeKey, u64)>,
) -> Result<()> {
    for operation in content {
        match operation {
            ContentMessage::CreateEntities(create) => {
                for entity in &create.list.0 {
                    scene.create_entity(main.as_deref_mut(), entity.id)?;
                }
            }
            ContentMessage::DeleteEntities(delete) => {
                for entity in &delete.list.0 {
                    scene.delete_entity(main.as_deref_mut(), entity.id)?;
                }
            }
            ContentMessage::ModifyComponents(modify) => {
                let key = component_key(modify.component);
                if let Some(registration) = registrations.iter().find(|entry| entry.key == key) {
                    (registration.modify)(
                        scene,
                        main.as_deref_mut(),
                        preserve,
                        modify.count,
                        &modify.content.0,
                    )?;
                }
            }
            ContentMessage::DeleteComponents(delete) => {
                let key = component_key(delete.component);
                if let Some(registration) = registrations.iter().find(|entry| entry.key == key) {
                    (registration.delete)(scene, main.as_deref_mut(), preserve, &delete.list.0)?;
                }
            }
            // Asset codecs are the next symmetric registry. Unknown upstream
            // content is intentionally skippable because all payloads are
            // length framed.
            ContentMessage::ModifyAsset(modify) => {
                let an_asset = modify.an_asset;
                let key = asset_key(an_asset.asset_type);
                let remote = an_asset.asset_id.id;
                if let Some(registration) =
                    asset_registrations.iter().find(|entry| entry.key == key)
                {
                    let target_main = if preserve_assets.contains(&(key, remote)) {
                        None
                    } else {
                        main.as_deref_mut()
                    };
                    (registration.modify)(scene, target_main, remote, &modify.content.0)?;
                }
            }
            ContentMessage::DiscardAsset(discard) => {
                let an_asset = discard.an_asset;
                let key = asset_key(an_asset.asset_type);
                let remote = an_asset.asset_id.id;
                if let Some(registration) =
                    asset_registrations.iter().find(|entry| entry.key == key)
                {
                    (registration.discard)(scene, main.as_deref_mut(), remote)?;
                }
            }
            ContentMessage::DeleteAsset(delete) => {
                let an_asset = delete.an_asset;
                let key = asset_key(an_asset.asset_type);
                let remote = an_asset.asset_id.id;
                if let Some(registration) =
                    asset_registrations.iter().find(|entry| entry.key == key)
                {
                    (registration.delete)(scene, main.as_deref_mut(), remote)?;
                }
            }
        }
    }
    Ok(())
}

fn apply_shadow_content(
    scene: &mut ShadowScene,
    registrations: &[IncomingRegistration],
    asset_registrations: &[IncomingAssetRegistration],
    content: &[ContentMessage],
) -> Result<()> {
    apply_content(
        scene,
        None,
        registrations,
        asset_registrations,
        content,
        &HashSet::new(),
        &HashSet::new(),
    )
}

fn materialize_initial(
    scene: &mut ShadowScene,
    main: &mut World,
    registrations: &[IncomingRegistration],
    asset_registrations: &[IncomingAssetRegistration],
) -> Result<()> {
    for registration in asset_registrations {
        (registration.mirror_all)(scene, main)?;
    }
    let shadows: Vec<Entity> = scene.shadow_to_remote.keys().copied().collect();
    for shadow in shadows {
        scene.ensure_main_entity(main, shadow)?;
    }
    for registration in registrations {
        (registration.mirror_all)(scene, main)?;
    }
    Ok(())
}

fn assemble_upstream_proposal(world: &mut World) -> Result<()> {
    if world.resource::<N2UpstreamStatus>().phase != N2UpstreamPhase::Live {
        return Ok(());
    }
    let mut state = world
        .remove_resource::<N2UpstreamState>()
        .expect("upstream state is initialized");
    if state.pending.is_some() {
        world.insert_resource(state);
        return Ok(());
    }

    let registrations = world
        .resource::<N2IncomingComponentRegistry>()
        .registrations
        .clone();
    let asset_sources = world
        .resource::<N2UpstreamAssetSourceRegistry>()
        .registrations
        .clone();
    let mut operations = Vec::new();
    let mut components = Vec::new();
    let mut pending_assets = Vec::new();
    let result = (|| {
        let mut main_entity_ids: HashMap<Entity, u64> = state
            .committed
            .shadow_to_main
            .iter()
            .filter_map(|(shadow, main)| {
                state
                    .committed
                    .shadow_to_remote
                    .get(shadow)
                    .map(|remote| (*main, *remote))
            })
            .collect();
        let mut proposal_asset_ids = state.committed.remote_asset_by_main.clone();
        proposal_asset_ids.extend(
            state
                .proposed_asset_by_main
                .iter()
                .map(|(id, key)| (*id, *key)),
        );
        let mut new_entities: Vec<Entity> = world
            .iter_entities()
            .filter(|entity| {
                entity.contains::<N2ProposeUpstream>()
                    && !entity.contains::<NoN2Upstream>()
                    && !main_entity_ids.contains_key(&entity.id())
            })
            .map(|entity| entity.id())
            .collect();
        new_entities.sort_unstable();
        let namespace = state
            .allocation_namespace
            .context("live upstream has no assigned allocation namespace")?;
        let mut creations = Vec::with_capacity(new_entities.len());
        for entity in new_entities {
            let local = state.next_entity_local;
            if local > u64::from(u32::MAX) {
                return Err("upstream proposal entity local-ID space exhausted".into());
            }
            state.next_entity_local = state
                .next_entity_local
                .checked_add(1)
                .context("upstream proposal entity local-ID space exhausted")?;
            let remote = (u64::from(namespace) << 32) | local;
            main_entity_ids.insert(entity, remote);
            creations.push(PendingCreation {
                remote,
                main: entity,
            });
        }
        if !creations.is_empty() {
            operations.push(ProposedContentMessage::CreateEntities(
                generated::ContentCreateEntities {
                    list: EntityList(
                        creations
                            .iter()
                            .map(|creation| EntityID {
                                id: creation.remote,
                            })
                            .collect(),
                    ),
                },
            ));
            let mut context = UpstreamAssetProposalContext {
                namespace,
                next_local: &mut state.next_asset_local,
                relevant_entities: &main_entity_ids,
                asset_ids: &mut proposal_asset_ids,
                operations: &mut operations,
                pending: &mut pending_assets,
                canonical_world: &state.committed.world,
                canonical_assets: &state.committed.assets,
            };
            for source in &asset_sources {
                (source.collect)(world, &mut context)?;
            }
            for registration in &registrations {
                let mut content = Vec::new();
                let mut count = 0u32;
                for creation in &creations {
                    let Some(payload) = (registration.encode_main)(
                        world,
                        creation.main,
                        &main_entity_ids,
                        &proposal_asset_ids,
                    )?
                    else {
                        continue;
                    };
                    components.push(PendingComponent {
                        key: registration.key,
                        remote: creation.remote,
                        main: creation.main,
                        proposed: Some(payload.clone()),
                    });
                    EntityID {
                        id: creation.remote,
                    }
                    .jaw_write(&mut content)?;
                    content.extend_from_slice(&payload);
                    count += 1;
                }
                if count != 0 {
                    operations.push(ProposedContentMessage::ModifyComponents(
                        ContentModifyComponents {
                            component: registration.key.to_wire(),
                            count,
                            content: Content(content),
                        },
                    ));
                }
            }
        }

        if creations.is_empty() {
            let mut context = UpstreamAssetProposalContext {
                namespace,
                next_local: &mut state.next_asset_local,
                relevant_entities: &main_entity_ids,
                asset_ids: &mut proposal_asset_ids,
                operations: &mut operations,
                pending: &mut pending_assets,
                canonical_world: &state.committed.world,
                canonical_assets: &state.committed.assets,
            };
            for source in &asset_sources {
                (source.collect)(world, &mut context)?;
            }
        }

        for registration in &registrations {
            (registration.collect_proposal)(
                &state.committed,
                world,
                &main_entity_ids,
                &proposal_asset_ids,
                &mut operations,
                &mut components,
            )?;
        }
        let mut deletions: Vec<PendingDeletion> = state
            .committed
            .shadow_to_main
            .iter()
            .filter_map(|(shadow, main)| {
                (!world.entities().contains(*main)).then(|| PendingDeletion {
                    remote: state.committed.shadow_to_remote[shadow],
                    former_main: *main,
                })
            })
            .collect();
        deletions.sort_unstable_by_key(|deletion| deletion.remote);
        if !deletions.is_empty() {
            operations.push(ProposedContentMessage::DeleteEntities(
                generated::ContentDeleteEntities {
                    list: EntityList(
                        deletions
                            .iter()
                            .map(|deletion| EntityID {
                                id: deletion.remote,
                            })
                            .collect(),
                    ),
                },
            ));
        }
        if operations.is_empty() {
            return Ok(());
        }

        let transaction_id = state.next_transaction_id;
        state.next_transaction_id = state
            .next_transaction_id
            .checked_add(1)
            .context("upstream proposal transaction ID exhausted")?;
        for component in &components {
            let Some(shadow) = state.committed.remote_to_shadow.get(&component.remote) else {
                continue;
            };
            let Some(local) = state.committed.shadow_to_main.get(shadow) else {
                continue;
            };
            if world.entities().contains(*local) {
                world
                    .entity_mut(*local)
                    .insert(N2PendingUpstream { transaction_id });
            }
        }
        for creation in &creations {
            world.entity_mut(creation.main).insert((
                N2PendingUpstream { transaction_id },
                N2UpstreamEntity {
                    id: creation.remote,
                },
            ));
            state
                .committed
                .adopted_main_by_remote
                .insert(creation.remote, creation.main);
        }
        for asset in &pending_assets {
            if let Some(main) = asset.main {
                state
                    .proposed_asset_by_main
                    .insert(main, (asset.key, asset.remote));
            }
        }

        let message = MainSequenceMessage::ProposedChangeTransaction(ProposedChangeTransaction {
            transaction_id,
            content: ProposedContentArray(operations),
        });
        let mut encoded = Vec::new();
        message.jaw_write(&mut encoded)?;
        world
            .resource_mut::<N2UpstreamOutbox>()
            .queue
            .push_back(encoded.into());
        state.pending = Some(PendingProposal {
            transaction_id,
            components,
            creations,
            deletions,
            assets: pending_assets,
            observed_transaction: false,
        });
        Ok(())
    })();
    world.insert_resource(state);
    result
}

fn clear_pending_markers(world: &mut World, scene: &ShadowScene, pending: &PendingProposal) {
    for component in &pending.components {
        let Some(shadow) = scene.remote_to_shadow.get(&component.remote) else {
            continue;
        };
        let Some(local) = scene.shadow_to_main.get(shadow) else {
            continue;
        };
        if world.entities().contains(*local) {
            world.entity_mut(*local).remove::<N2PendingUpstream>();
        }
    }
    for creation in &pending.creations {
        if world.entities().contains(creation.main) {
            world
                .entity_mut(creation.main)
                .remove::<N2PendingUpstream>();
        }
    }
}

fn restore_rejected_deletion(
    scene: &mut ShadowScene,
    world: &mut World,
    registrations: &[IncomingRegistration],
    deletion: &PendingDeletion,
) -> Result<()> {
    let shadow = *scene
        .remote_to_shadow
        .get(&deletion.remote)
        .context("rejected deletion refers to an unknown shadow entity")?;
    scene.shadow_to_main.remove(&shadow);
    scene.main_to_shadow.remove(&deletion.former_main);
    scene.ensure_main_entity(world, shadow)?;
    for registration in registrations {
        (registration.rollback)(scene, world, deletion.remote)?;
    }
    Ok(())
}

fn reject_pending_proposal(
    world: &mut World,
    state: &mut N2UpstreamState,
    registrations: &[IncomingRegistration],
    asset_registrations: &[IncomingAssetRegistration],
    asset_sources: &[UpstreamAssetSourceRegistration],
) -> Result<()> {
    let Some(pending) = state.pending.take() else {
        return Err("proposal reply received with no in-flight proposal".into());
    };
    for creation in &pending.creations {
        state
            .committed
            .adopted_main_by_remote
            .remove(&creation.remote);
    }
    for asset in &pending.assets {
        if let (Some(main), Some(proposed)) = (asset.main, asset.fingerprint)
            && current_asset_fingerprint(world, asset_sources, main, asset.key)? == Some(proposed)
            && let Some(registration) = asset_registrations
                .iter()
                .find(|registration| registration.key == asset.key)
            && state
                .committed
                .assets
                .contains_key(&(asset.key, asset.remote))
        {
            (registration.rollback)(&state.committed, world, asset.remote)?;
        }
        if let Some(main) = asset.main
            && state.proposed_asset_by_main.get(&main) == Some(&(asset.key, asset.remote))
        {
            state.proposed_asset_by_main.remove(&main);
        }
    }
    for deletion in &pending.deletions {
        restore_rejected_deletion(&mut state.committed, world, registrations, deletion)?;
    }
    for component in &pending.components {
        if !state
            .committed
            .remote_to_shadow
            .contains_key(&component.remote)
        {
            continue;
        }
        let registration = registrations
            .iter()
            .find(|registration| registration.key == component.key)
            .context("pending component codec is no longer registered")?;
        (registration.rollback)(&state.committed, world, component.remote)?;
    }
    let policy = world
        .resource::<N2UpstreamSettings>()
        .rejected_creation_policy;
    for creation in &pending.creations {
        if !world.entities().contains(creation.main) {
            continue;
        }
        match policy {
            RejectedCreationPolicy::Despawn => {
                world.despawn(creation.main);
            }
            RejectedCreationPolicy::DetachLocal => {
                world
                    .entity_mut(creation.main)
                    .remove::<(N2PendingUpstream, N2ProposeUpstream, N2UpstreamEntity)>()
                    .insert(NoN2Upstream);
            }
            RejectedCreationPolicy::Quarantine => {
                world
                    .entity_mut(creation.main)
                    .remove::<(N2PendingUpstream, N2ProposeUpstream, N2UpstreamEntity)>()
                    .insert((NoN2Upstream, crate::component::NoN2Publish));
            }
        }
    }
    clear_pending_markers(world, &state.committed, &pending);
    Ok(())
}

fn accept_pending_proposal(
    world: &mut World,
    state: &mut N2UpstreamState,
    registrations: &[IncomingRegistration],
    asset_registrations: &[IncomingAssetRegistration],
    asset_sources: &[UpstreamAssetSourceRegistration],
) -> Result<()> {
    let pending = state
        .pending
        .take()
        .context("proposal reply received with no in-flight proposal")?;
    if !pending.observed_transaction {
        return Err("proposal was accepted before an authoritative transaction".into());
    }

    let main_entity_ids: HashMap<Entity, u64> = state
        .committed
        .shadow_to_main
        .iter()
        .filter_map(|(shadow, main)| {
            state
                .committed
                .shadow_to_remote
                .get(shadow)
                .map(|remote| (*main, *remote))
        })
        .collect();

    for asset in &pending.assets {
        if let Some(main) = asset.main
            && state.proposed_asset_by_main.get(&main) == Some(&(asset.key, asset.remote))
        {
            state.proposed_asset_by_main.remove(&main);
        }
        let (Some(main), Some(proposed)) = (asset.main, asset.fingerprint) else {
            continue;
        };
        if current_asset_fingerprint(world, asset_sources, main, asset.key)? != Some(proposed) {
            continue;
        }
        let Some(registration) = asset_registrations
            .iter()
            .find(|registration| registration.key == asset.key)
        else {
            continue;
        };
        if state
            .committed
            .assets
            .get(&(asset.key, asset.remote))
            .is_some_and(|asset| asset.main.is_some())
        {
            (registration.rollback)(&state.committed, world, asset.remote)?;
        }
    }

    for component in &pending.components {
        if !state
            .committed
            .remote_to_shadow
            .contains_key(&component.remote)
        {
            continue;
        }
        let registration = registrations
            .iter()
            .find(|entry| entry.key == component.key)
            .context("pending component codec disappeared")?;
        let current = (registration.encode_main)(
            world,
            component.main,
            &main_entity_ids,
            &state.committed.remote_asset_by_main,
        )?;
        if current == component.proposed {
            (registration.rollback)(&state.committed, world, component.remote)?;
        }
    }
    clear_pending_markers(world, &state.committed, &pending);
    Ok(())
}

fn current_asset_fingerprint(
    world: &World,
    sources: &[UpstreamAssetSourceRegistration],
    main: UntypedAssetId,
    key: AssetTypeKey,
) -> Result<Option<u64>> {
    for source in sources {
        if let Some(fingerprint) = (source.fingerprint)(world, main, key)? {
            return Ok(Some(fingerprint));
        }
    }
    Ok(None)
}

fn apply_upstream_input(world: &mut World) -> Result<()> {
    let mut inbox = world
        .remove_resource::<N2UpstreamInbox>()
        .expect("upstream inbox is initialized");
    let mut state = world
        .remove_resource::<N2UpstreamState>()
        .expect("upstream state is initialized");
    let registrations = world
        .resource::<N2IncomingComponentRegistry>()
        .registrations
        .clone();
    let asset_registrations = world
        .resource::<N2IncomingAssetRegistry>()
        .registrations
        .clone();
    let asset_sources = world
        .resource::<N2UpstreamAssetSourceRegistry>()
        .registrations
        .clone();

    let result = (|| {
        while let Some(input) = inbox.queue.pop_front() {
            match input {
                UpstreamInput::BeginInitialState {
                    allocation_namespace,
                } => {
                    if allocation_namespace == 0 {
                        return Err("upstream assigned namespace zero to a downstream".into());
                    }
                    state.allocation_namespace = Some(allocation_namespace);
                    state.next_entity_local = 0;
                    state.next_asset_local.clear();
                    state.proposed_asset_by_main.clear();
                    world.resource_mut::<N2LastProposalRejection>().0 = None;
                    state.initial = Some((None, ShadowScene::default()));
                    *world.resource_mut::<N2UpstreamStatus>() = N2UpstreamStatus {
                        phase: N2UpstreamPhase::InitialState,
                        scene_generation: None,
                        allocation_namespace: Some(allocation_namespace),
                    };
                }
                UpstreamInput::Disconnect => {
                    if state.pending.is_some() {
                        reject_pending_proposal(
                            world,
                            &mut state,
                            &registrations,
                            &asset_registrations,
                            &asset_sources,
                        )?;
                    }
                    clear_upstream_scene(world, &mut state);
                    state.allocation_namespace = None;
                    state.next_entity_local = 0;
                    state.next_asset_local.clear();
                    state.proposed_asset_by_main.clear();
                    *world.resource_mut::<N2UpstreamStatus>() = N2UpstreamStatus::default();
                }
                UpstreamInput::Packet(packet) => {
                    let mut cursor = Cursor::new(packet.as_ref());
                    let message = MainSequenceMessage::jaw_read(&mut cursor)?;
                    if cursor.position() != packet.len() as u64 {
                        return Err("trailing bytes in an upstream main-sequence message".into());
                    }
                    match message {
                        MainSequenceMessage::Transaction(transaction) => {
                            let phase = world.resource::<N2UpstreamStatus>().phase;
                            match phase {
                                N2UpstreamPhase::InitialState => {
                                    let (generation, initial) = state
                                        .initial
                                        .as_mut()
                                        .context("missing initial upstream scene")?;
                                    if generation
                                        .is_some_and(|value| value != transaction.scene_generation)
                                    {
                                        return Err(
                                            "initial transactions use different generations".into(),
                                        );
                                    }
                                    *generation = Some(transaction.scene_generation);
                                    apply_shadow_content(
                                        initial,
                                        &registrations,
                                        &asset_registrations,
                                        &transaction.content.0,
                                    )?;
                                }
                                N2UpstreamPhase::Live => {
                                    let current = world
                                        .resource::<N2UpstreamStatus>()
                                        .scene_generation
                                        .context("live upstream has no scene generation")?;
                                    let expected = current
                                        .checked_add(1)
                                        .context("upstream scene generation exhausted")?;
                                    if transaction.scene_generation != expected {
                                        return Err(
                                            "non-contiguous upstream scene generation".into()
                                        );
                                    }
                                    let mut preserve = HashSet::new();
                                    let mut preserve_assets = HashSet::new();
                                    if let Some(pending) = state.pending.as_ref() {
                                        preserve.extend(
                                            pending
                                                .components
                                                .iter()
                                                .map(|component| (component.key, component.remote)),
                                        );
                                        preserve_assets.extend(pending.assets.iter().filter_map(
                                            |asset| {
                                                (asset.main.is_some()
                                                    && state
                                                        .committed
                                                        .assets
                                                        .contains_key(&(asset.key, asset.remote)))
                                                .then_some((asset.key, asset.remote))
                                            },
                                        ));
                                    }
                                    apply_content(
                                        &mut state.committed,
                                        Some(world),
                                        &registrations,
                                        &asset_registrations,
                                        &transaction.content.0,
                                        &preserve,
                                        &preserve_assets,
                                    )?;
                                    world.resource_mut::<N2UpstreamStatus>().scene_generation =
                                        Some(transaction.scene_generation);
                                    if let Some(pending) = state.pending.as_mut() {
                                        pending.observed_transaction = true;
                                    }
                                }
                                N2UpstreamPhase::Disconnected => {
                                    return Err(
                                        "upstream transaction received while disconnected".into()
                                    );
                                }
                            }
                        }
                        MainSequenceMessage::InitialStateComplete(complete) => {
                            let (generation, mut initial) = state
                                .initial
                                .take()
                                .context("initial-state completion without a snapshot")?;
                            if generation.is_some_and(|value| value != complete.scene_generation) {
                                return Err(
                                    "initial completion generation does not match snapshot".into(),
                                );
                            }

                            for local in state
                                .committed
                                .main_to_shadow
                                .keys()
                                .copied()
                                .collect::<Vec<_>>()
                            {
                                if world.entities().contains(local) {
                                    world.despawn(local);
                                }
                            }
                            materialize_initial(
                                &mut initial,
                                world,
                                &registrations,
                                &asset_registrations,
                            )?;
                            state.committed = initial;
                            *world.resource_mut::<N2UpstreamStatus>() = N2UpstreamStatus {
                                phase: N2UpstreamPhase::Live,
                                scene_generation: Some(complete.scene_generation),
                                allocation_namespace: state.allocation_namespace,
                            };
                        }
                        MainSequenceMessage::ProposedTransactionReply(reply) => {
                            let pending = state
                                .pending
                                .as_ref()
                                .context("proposal reply received with no in-flight proposal")?;
                            if pending.transaction_id != reply.transaction_id {
                                return Err("proposal reply transaction ID does not match".into());
                            }
                            match reply.result {
                                ProposedTransactionResult::Accepted(_) => accept_pending_proposal(
                                    world,
                                    &mut state,
                                    &registrations,
                                    &asset_registrations,
                                    &asset_sources,
                                )?,
                                ProposedTransactionResult::Rejected(rejected) => {
                                    let reason = String::from_utf8(rejected.reason.0)
                                        .context("proposal rejection reason is not UTF-8")?;
                                    world.resource_mut::<N2LastProposalRejection>().0 =
                                        Some(N2ProposalRejection {
                                            transaction_id: reply.transaction_id,
                                            code: rejected.code,
                                            failed_content_index: rejected.failed_content_index,
                                            reason,
                                        });
                                    reject_pending_proposal(
                                        world,
                                        &mut state,
                                        &registrations,
                                        &asset_registrations,
                                        &asset_sources,
                                    )?;
                                }
                            }
                        }
                        _ => return Err("message is invalid in the upstream direction".into()),
                    }
                }
            }
        }
        Ok(())
    })();

    world.insert_resource(state);
    world.insert_resource(inbox);
    result
}

/// Keeps the generic codec type parameter visible in rustdoc and diagnostics
/// without storing a value of it.
#[allow(dead_code)]
struct CodecMarker<T>(PhantomData<fn() -> T>);

#[cfg(test)]
mod tests {
    use bevy::{
        asset::AssetPlugin,
        mesh::{Mesh, Mesh3d, VertexAttributeValues},
        prelude::{App, ChildOf, MinimalPlugins, Name, Transform},
    };

    use crate::{
        component::N2ComponentPlugin,
        core::CorePlugin,
        generated::{
            self, AnAsset, AssetID, AssetTypeID, BufferAsset, BufferAssetFlags, BufferAssetID,
            BufferSource, BufferView, Content, ContentArray, ContentCreateEntities,
            ContentDeleteComponents, ContentModifyAsset, ContentModifyComponents, EntityList,
            ExtensionID, InitialStateComplete, JawWrite, MeshAsset, MeshAssetID, MeshComponent,
            ProposalRejectionReason, ProposedContentMessage, ProposedTransactionAccepted,
            ProposedTransactionRejected, ProposedTransactionReply, ProposedTransactionResult,
            Transaction,
        },
        transaction::N2TransactionPlugin,
    };

    use super::*;

    fn packet(message: MainSequenceMessage) -> Bytes {
        let mut bytes = Vec::new();
        message.jaw_write(&mut bytes).unwrap();
        bytes.into()
    }

    fn accepted(transaction_id: u32) -> MainSequenceMessage {
        MainSequenceMessage::ProposedTransactionReply(ProposedTransactionReply {
            transaction_id,
            result: ProposedTransactionResult::Accepted(ProposedTransactionAccepted),
        })
    }

    fn rejected(transaction_id: u32) -> MainSequenceMessage {
        MainSequenceMessage::ProposedTransactionReply(ProposedTransactionReply {
            transaction_id,
            result: ProposedTransactionResult::Rejected(ProposedTransactionRejected {
                code: 1,
                failed_content_index: u32::MAX,
                reason: ProposalRejectionReason(Vec::new()),
            }),
        })
    }

    fn component_type(identifier: u16) -> generated::ComponentTypeID {
        generated::ComponentTypeID {
            extension: ExtensionID {
                id: generated::EXTENSION_CORE,
            },
            identifier,
        }
    }

    fn modify_name(entity: u64, value: &str) -> ContentMessage {
        let mut content = Vec::new();
        EntityID { id: entity }.jaw_write(&mut content).unwrap();
        generated::NameComponent(value.as_bytes().to_vec())
            .jaw_write(&mut content)
            .unwrap();
        ContentMessage::ModifyComponents(ContentModifyComponents {
            component: component_type(15),
            count: 1,
            content: Content(content),
        })
    }

    fn modify_transform(entity: u64, x: f32) -> ContentMessage {
        let mut content = Vec::new();
        EntityID { id: entity }.jaw_write(&mut content).unwrap();
        generated::TransformComponent {
            position: generated::Vec3 { x, y: 2.0, z: 3.0 },
            rotation: generated::UnitQuaternion {
                x: 0.0,
                y: 0.0,
                z: 0.0,
                w: 1.0,
            },
            scale: generated::Vec3 {
                x: 1.0,
                y: 1.0,
                z: 1.0,
            },
        }
        .jaw_write(&mut content)
        .unwrap();
        ContentMessage::ModifyComponents(ContentModifyComponents {
            component: component_type(20),
            count: 1,
            content: Content(content),
        })
    }

    fn modify_parent(entity: u64, parent: u64) -> ContentMessage {
        let mut content = Vec::new();
        EntityID { id: entity }.jaw_write(&mut content).unwrap();
        generated::ChildOfComponent {
            parent: EntityID { id: parent },
        }
        .jaw_write(&mut content)
        .unwrap();
        ContentMessage::ModifyComponents(ContentModifyComponents {
            component: component_type(16),
            count: 1,
            content: Content(content),
        })
    }

    fn test_app() -> App {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default()))
            .add_plugins((
                N2ComponentPlugin,
                N2TransactionPlugin,
                N2UpstreamPlugin,
                CorePlugin,
            ));
        app
    }

    #[test]
    fn initial_shadow_is_hidden_then_materialized_with_native_components() {
        let mut app = test_app();
        app.world_mut()
            .resource_mut::<N2UpstreamInbox>()
            .begin_initial_state();
        app.world_mut()
            .resource_mut::<N2UpstreamInbox>()
            .push(packet(MainSequenceMessage::Transaction(Transaction {
                scene_generation: 7,
                content: ContentArray(vec![
                    ContentMessage::CreateEntities(ContentCreateEntities {
                        list: EntityList(vec![EntityID { id: 10 }, EntityID { id: 11 }]),
                    }),
                    modify_name(10, "parent"),
                    modify_name(11, "child"),
                    modify_transform(11, 4.0),
                    modify_parent(11, 10),
                ]),
            })));

        app.update();
        assert_eq!(
            app.world_mut()
                .query::<&N2UpstreamEntity>()
                .iter(app.world())
                .count(),
            0
        );

        app.world_mut()
            .resource_mut::<N2UpstreamInbox>()
            .push(packet(MainSequenceMessage::InitialStateComplete(
                InitialStateComplete {
                    scene_generation: 7,
                },
            )));
        app.update();

        assert_eq!(
            *app.world().resource::<N2UpstreamStatus>(),
            N2UpstreamStatus {
                phase: N2UpstreamPhase::Live,
                scene_generation: Some(7),
                allocation_namespace: Some(1),
            }
        );
        let mut query = app
            .world_mut()
            .query::<(Entity, &N2UpstreamEntity, &Name)>();
        let mirrored: HashMap<u64, (Entity, String)> = query
            .iter(app.world())
            .map(|(entity, upstream, name)| (upstream.id, (entity, name.as_str().to_owned())))
            .collect();
        assert_eq!(mirrored[&10].1, "parent");
        assert_eq!(mirrored[&11].1, "child");
        let child = mirrored[&11].0;
        assert_eq!(
            app.world().get::<Transform>(child).unwrap().translation.x,
            4.0
        );
        assert_eq!(
            app.world().get::<ChildOf>(child).unwrap().parent(),
            mirrored[&10].0
        );
    }

    #[test]
    fn disconnect_clears_the_authoritative_mirror() {
        let mut app = test_app();
        {
            let mut inbox = app.world_mut().resource_mut::<N2UpstreamInbox>();
            inbox.begin_initial_state();
            inbox.push(packet(MainSequenceMessage::Transaction(Transaction {
                scene_generation: 1,
                content: ContentArray(vec![
                    ContentMessage::CreateEntities(ContentCreateEntities {
                        list: EntityList(vec![EntityID { id: 12 }]),
                    }),
                    modify_name(12, "old upstream"),
                ]),
            })));
            inbox.push(packet(MainSequenceMessage::InitialStateComplete(
                InitialStateComplete {
                    scene_generation: 1,
                },
            )));
        }
        app.update();
        assert_eq!(
            app.world_mut()
                .query::<&N2UpstreamEntity>()
                .iter(app.world())
                .count(),
            1
        );

        app.world_mut()
            .resource_mut::<N2UpstreamInbox>()
            .disconnect();
        app.update();

        assert_eq!(
            app.world_mut()
                .query::<&N2UpstreamEntity>()
                .iter(app.world())
                .count(),
            0
        );
        assert_eq!(
            app.world().resource::<N2UpstreamStatus>().phase,
            N2UpstreamPhase::Disconnected
        );
    }

    #[test]
    fn live_transactions_update_and_remove_native_components() {
        let mut app = test_app();
        {
            let mut inbox = app.world_mut().resource_mut::<N2UpstreamInbox>();
            inbox.begin_initial_state();
            inbox.push(packet(MainSequenceMessage::Transaction(Transaction {
                scene_generation: 2,
                content: ContentArray(vec![
                    ContentMessage::CreateEntities(ContentCreateEntities {
                        list: EntityList(vec![EntityID { id: 20 }]),
                    }),
                    modify_name(20, "before"),
                ]),
            })));
            inbox.push(packet(MainSequenceMessage::InitialStateComplete(
                InitialStateComplete {
                    scene_generation: 2,
                },
            )));
        }
        app.update();

        app.world_mut()
            .resource_mut::<N2UpstreamInbox>()
            .push(packet(MainSequenceMessage::Transaction(Transaction {
                scene_generation: 3,
                content: ContentArray(vec![modify_name(20, "after")]),
            })));
        app.update();
        let entity = app
            .world_mut()
            .query::<(Entity, &N2UpstreamEntity)>()
            .iter(app.world())
            .find_map(|(entity, upstream)| (upstream.id == 20).then_some(entity))
            .unwrap();
        assert_eq!(app.world().get::<Name>(entity).unwrap().as_str(), "after");

        app.world_mut()
            .resource_mut::<N2UpstreamInbox>()
            .push(packet(MainSequenceMessage::Transaction(Transaction {
                scene_generation: 4,
                content: ContentArray(vec![ContentMessage::DeleteComponents(
                    ContentDeleteComponents {
                        component: component_type(15),
                        list: EntityList(vec![EntityID { id: 20 }]),
                    },
                )]),
            })));
        app.update();
        assert!(app.world().get::<Name>(entity).is_none());
        assert_eq!(
            app.world().resource::<N2UpstreamStatus>().scene_generation,
            Some(4)
        );
    }

    #[test]
    fn local_component_changes_propose_and_rejection_rolls_back() {
        let mut app = test_app();
        {
            let mut inbox = app.world_mut().resource_mut::<N2UpstreamInbox>();
            inbox.begin_initial_state();
            inbox.push(packet(MainSequenceMessage::Transaction(Transaction {
                scene_generation: 10,
                content: ContentArray(vec![
                    ContentMessage::CreateEntities(ContentCreateEntities {
                        list: EntityList(vec![EntityID { id: 30 }]),
                    }),
                    modify_name(30, "canonical"),
                ]),
            })));
            inbox.push(packet(MainSequenceMessage::InitialStateComplete(
                InitialStateComplete {
                    scene_generation: 10,
                },
            )));
        }
        app.update();
        let entity = app
            .world_mut()
            .query::<(Entity, &N2UpstreamEntity)>()
            .iter(app.world())
            .find_map(|(entity, upstream)| (upstream.id == 30).then_some(entity))
            .unwrap();

        app.world_mut()
            .entity_mut(entity)
            .insert(Name::new("optimistic"));
        app.update();

        assert_eq!(
            app.world()
                .get::<N2PendingUpstream>(entity)
                .unwrap()
                .transaction_id,
            0
        );
        let proposed = app
            .world_mut()
            .resource_mut::<N2UpstreamOutbox>()
            .pop()
            .unwrap();
        let message = MainSequenceMessage::jaw_read(&mut Cursor::new(proposed)).unwrap();
        let MainSequenceMessage::ProposedChangeTransaction(proposal) = message else {
            panic!("expected a proposed transaction");
        };
        assert_eq!(proposal.transaction_id, 0);
        assert!(matches!(
            proposal.content.0.as_slice(),
            [ProposedContentMessage::ModifyComponents(modify)]
                if modify.component.identifier == 15 && modify.count == 1
        ));

        app.world_mut()
            .resource_mut::<N2UpstreamInbox>()
            .push(packet(rejected(0)));
        app.update();

        assert_eq!(
            app.world().get::<Name>(entity).unwrap().as_str(),
            "canonical"
        );
        assert!(app.world().get::<N2PendingUpstream>(entity).is_none());
        assert!(app.world().resource::<N2UpstreamOutbox>().is_empty());
    }

    #[test]
    fn accepted_proposal_is_completed_after_canonical_transaction() {
        let mut app = test_app();
        {
            let mut inbox = app.world_mut().resource_mut::<N2UpstreamInbox>();
            inbox.begin_initial_state();
            inbox.push(packet(MainSequenceMessage::Transaction(Transaction {
                scene_generation: 20,
                content: ContentArray(vec![
                    ContentMessage::CreateEntities(ContentCreateEntities {
                        list: EntityList(vec![EntityID { id: 40 }]),
                    }),
                    modify_name(40, "before"),
                ]),
            })));
            inbox.push(packet(MainSequenceMessage::InitialStateComplete(
                InitialStateComplete {
                    scene_generation: 20,
                },
            )));
        }
        app.update();
        let entity = app
            .world_mut()
            .query::<(Entity, &N2UpstreamEntity)>()
            .iter(app.world())
            .find_map(|(entity, upstream)| (upstream.id == 40).then_some(entity))
            .unwrap();
        app.world_mut()
            .entity_mut(entity)
            .insert(Name::new("desired"));
        app.update();
        app.world_mut()
            .resource_mut::<N2UpstreamOutbox>()
            .pop()
            .unwrap();

        {
            let mut inbox = app.world_mut().resource_mut::<N2UpstreamInbox>();
            inbox.push(packet(MainSequenceMessage::Transaction(Transaction {
                scene_generation: 21,
                content: ContentArray(vec![modify_name(40, "normalized")]),
            })));
            inbox.push(packet(accepted(0)));
        }
        app.update();

        assert_eq!(
            app.world().get::<Name>(entity).unwrap().as_str(),
            "normalized"
        );
        assert!(app.world().get::<N2PendingUpstream>(entity).is_none());
        assert_eq!(
            app.world().resource::<N2UpstreamStatus>().scene_generation,
            Some(21)
        );
    }

    #[test]
    fn accepted_proposal_survives_transactions_before_its_canonical_result() {
        let mut app = test_app();
        {
            let mut inbox = app.world_mut().resource_mut::<N2UpstreamInbox>();
            inbox.begin_initial_state();
            inbox.push(packet(MainSequenceMessage::Transaction(Transaction {
                scene_generation: 20,
                content: ContentArray(vec![
                    ContentMessage::CreateEntities(ContentCreateEntities {
                        list: EntityList(vec![EntityID { id: 41 }]),
                    }),
                    modify_name(41, "before"),
                ]),
            })));
            inbox.push(packet(MainSequenceMessage::InitialStateComplete(
                InitialStateComplete {
                    scene_generation: 20,
                },
            )));
        }
        app.update();
        let entity = app
            .world_mut()
            .query::<(Entity, &N2UpstreamEntity)>()
            .iter(app.world())
            .find_map(|(entity, upstream)| (upstream.id == 41).then_some(entity))
            .unwrap();
        app.world_mut()
            .entity_mut(entity)
            .insert(Name::new("desired"));
        app.update();
        app.world_mut()
            .resource_mut::<N2UpstreamOutbox>()
            .pop()
            .unwrap();

        {
            let mut inbox = app.world_mut().resource_mut::<N2UpstreamInbox>();
            inbox.push(packet(MainSequenceMessage::Transaction(Transaction {
                scene_generation: 21,
                content: ContentArray(vec![modify_name(41, "intervening")]),
            })));
        }
        app.update();
        assert_eq!(app.world().get::<Name>(entity).unwrap().as_str(), "desired");
        assert!(app.world().get::<N2PendingUpstream>(entity).is_some());

        app.world_mut()
            .resource_mut::<N2UpstreamInbox>()
            .push(packet(MainSequenceMessage::Transaction(Transaction {
                scene_generation: 22,
                content: ContentArray(vec![modify_name(41, "normalized")]),
            })));
        app.world_mut()
            .resource_mut::<N2UpstreamInbox>()
            .push(packet(accepted(0)));
        app.update();
        assert_eq!(
            app.world().get::<Name>(entity).unwrap().as_str(),
            "normalized"
        );
        assert!(app.world().get::<N2PendingUpstream>(entity).is_none());
    }

    #[test]
    fn rejection_rolls_back_to_authoritative_changes_received_while_pending() {
        let mut app = test_app();
        {
            let mut inbox = app.world_mut().resource_mut::<N2UpstreamInbox>();
            inbox.begin_initial_state();
            inbox.push(packet(MainSequenceMessage::Transaction(Transaction {
                scene_generation: 10,
                content: ContentArray(vec![
                    ContentMessage::CreateEntities(ContentCreateEntities {
                        list: EntityList(vec![EntityID { id: 42 }]),
                    }),
                    modify_name(42, "before"),
                ]),
            })));
            inbox.push(packet(MainSequenceMessage::InitialStateComplete(
                InitialStateComplete {
                    scene_generation: 10,
                },
            )));
        }
        app.update();
        let entity = app
            .world_mut()
            .query::<(Entity, &N2UpstreamEntity)>()
            .iter(app.world())
            .find_map(|(entity, upstream)| (upstream.id == 42).then_some(entity))
            .unwrap();
        app.world_mut()
            .entity_mut(entity)
            .insert(Name::new("optimistic"));
        app.update();
        app.world_mut()
            .resource_mut::<N2UpstreamOutbox>()
            .pop()
            .unwrap();

        {
            let mut inbox = app.world_mut().resource_mut::<N2UpstreamInbox>();
            inbox.push(packet(MainSequenceMessage::Transaction(Transaction {
                scene_generation: 11,
                content: ContentArray(vec![modify_name(42, "intervening")]),
            })));
            inbox.push(packet(MainSequenceMessage::ProposedTransactionReply(
                ProposedTransactionReply {
                    transaction_id: 0,
                    result: ProposedTransactionResult::Rejected(ProposedTransactionRejected {
                        code: 3,
                        failed_content_index: 2,
                        reason: ProposalRejectionReason(b"policy".to_vec()),
                    }),
                },
            )));
        }
        app.update();

        assert_eq!(
            app.world().get::<Name>(entity).unwrap().as_str(),
            "intervening"
        );
        assert_eq!(
            app.world().resource::<N2LastProposalRejection>().0,
            Some(N2ProposalRejection {
                transaction_id: 0,
                code: 3,
                failed_content_index: 2,
                reason: "policy".to_owned(),
            })
        );
    }

    #[test]
    fn rejected_local_creation_uses_the_configured_policy() {
        let mut app = test_app();
        {
            let mut inbox = app.world_mut().resource_mut::<N2UpstreamInbox>();
            inbox.begin_initial_state();
            inbox.push(packet(MainSequenceMessage::InitialStateComplete(
                InitialStateComplete {
                    scene_generation: 1,
                },
            )));
        }
        app.update();
        app.world_mut()
            .resource_mut::<N2UpstreamSettings>()
            .rejected_creation_policy = RejectedCreationPolicy::DetachLocal;
        let entity = app
            .world_mut()
            .spawn((N2ProposeUpstream, N2Publish, Name::new("local")))
            .id();
        app.update();

        let proposal = app
            .world_mut()
            .resource_mut::<N2UpstreamOutbox>()
            .pop()
            .unwrap();
        let message = MainSequenceMessage::jaw_read(&mut Cursor::new(proposal)).unwrap();
        let MainSequenceMessage::ProposedChangeTransaction(proposal) = message else {
            panic!("expected proposal");
        };
        assert!(matches!(
            proposal.content.0.as_slice(),
            [ProposedContentMessage::CreateEntities(_), ..]
        ));

        app.world_mut()
            .resource_mut::<N2UpstreamInbox>()
            .push(packet(rejected(proposal.transaction_id)));
        app.update();

        assert!(app.world().entities().contains(entity));
        assert!(app.world().get::<NoN2Upstream>(entity).is_some());
        assert!(app.world().get::<N2Publish>(entity).is_some());
        assert!(app.world().get::<N2ProposeUpstream>(entity).is_none());
    }

    #[test]
    fn rejected_creation_ids_are_not_reused() {
        let mut app = test_app();
        {
            let mut inbox = app.world_mut().resource_mut::<N2UpstreamInbox>();
            inbox.begin_initial_state_with_namespace(9);
            inbox.push(packet(MainSequenceMessage::InitialStateComplete(
                InitialStateComplete {
                    scene_generation: 1,
                },
            )));
        }
        app.update();
        app.world_mut()
            .spawn((N2ProposeUpstream, Name::new("first")));
        app.update();
        let first = app
            .world_mut()
            .resource_mut::<N2UpstreamOutbox>()
            .pop()
            .unwrap();
        let MainSequenceMessage::ProposedChangeTransaction(first) =
            MainSequenceMessage::jaw_read(&mut Cursor::new(first)).unwrap()
        else {
            panic!("expected first proposal")
        };
        let ProposedContentMessage::CreateEntities(first_create) = &first.content.0[0] else {
            panic!("expected first creation")
        };
        let first_id = first_create.list.0[0].id;
        assert_eq!(first_id, 9u64 << 32);
        app.world_mut()
            .resource_mut::<N2UpstreamInbox>()
            .push(packet(rejected(first.transaction_id)));
        app.update();

        app.world_mut()
            .spawn((N2ProposeUpstream, Name::new("second")));
        app.update();
        let second = app
            .world_mut()
            .resource_mut::<N2UpstreamOutbox>()
            .pop()
            .unwrap();
        let MainSequenceMessage::ProposedChangeTransaction(second) =
            MainSequenceMessage::jaw_read(&mut Cursor::new(second)).unwrap()
        else {
            panic!("expected second proposal")
        };
        let ProposedContentMessage::CreateEntities(second_create) = &second.content.0[0] else {
            panic!("expected second creation")
        };
        let second_id = second_create.list.0[0].id;
        assert_eq!(second_id, (9u64 << 32) | 1);
    }

    #[test]
    fn accepted_local_creation_adopts_the_existing_main_entity() {
        let mut app = test_app();
        {
            let mut inbox = app.world_mut().resource_mut::<N2UpstreamInbox>();
            inbox.begin_initial_state();
            inbox.push(packet(MainSequenceMessage::InitialStateComplete(
                InitialStateComplete {
                    scene_generation: 30,
                },
            )));
        }
        app.update();
        let entity = app
            .world_mut()
            .spawn((N2ProposeUpstream, N2Publish, Name::new("created")))
            .id();
        app.update();
        let proposal = app
            .world_mut()
            .resource_mut::<N2UpstreamOutbox>()
            .pop()
            .unwrap();
        let message = MainSequenceMessage::jaw_read(&mut Cursor::new(proposal)).unwrap();
        let MainSequenceMessage::ProposedChangeTransaction(proposal) = message else {
            panic!("expected proposal");
        };
        let ProposedContentMessage::CreateEntities(create) = &proposal.content.0[0] else {
            panic!("expected creation first");
        };
        let proposed_id = create.list.0[0].id;
        assert_eq!(proposed_id >> 32, 1);

        {
            let mut inbox = app.world_mut().resource_mut::<N2UpstreamInbox>();
            inbox.push(packet(MainSequenceMessage::Transaction(Transaction {
                scene_generation: 31,
                content: ContentArray(vec![
                    ContentMessage::CreateEntities(ContentCreateEntities {
                        list: EntityList(vec![EntityID { id: proposed_id }]),
                    }),
                    modify_name(proposed_id, "created"),
                ]),
            })));
            inbox.push(packet(accepted(proposal.transaction_id)));
        }
        app.update();

        assert!(app.world().entities().contains(entity));
        assert_eq!(
            app.world().get::<N2UpstreamEntity>(entity).unwrap().id,
            proposed_id
        );
        assert!(app.world().get::<N2PendingUpstream>(entity).is_none());
        assert!(app.world().get::<N2ProposeUpstream>(entity).is_none());
        assert_eq!(app.world().get::<Name>(entity).unwrap().as_str(), "created");
    }

    #[test]
    fn newer_local_edit_survives_an_older_proposal_acceptance() {
        let mut app = test_app();
        {
            let mut inbox = app.world_mut().resource_mut::<N2UpstreamInbox>();
            inbox.begin_initial_state();
            inbox.push(packet(MainSequenceMessage::Transaction(Transaction {
                scene_generation: 60,
                content: ContentArray(vec![
                    ContentMessage::CreateEntities(ContentCreateEntities {
                        list: EntityList(vec![EntityID { id: 60 }]),
                    }),
                    modify_name(60, "base"),
                ]),
            })));
            inbox.push(packet(MainSequenceMessage::InitialStateComplete(
                InitialStateComplete {
                    scene_generation: 60,
                },
            )));
        }
        app.update();
        let entity = app
            .world_mut()
            .query::<(Entity, &N2UpstreamEntity)>()
            .iter(app.world())
            .find_map(|(entity, upstream)| (upstream.id == 60).then_some(entity))
            .unwrap();
        app.world_mut()
            .entity_mut(entity)
            .insert(Name::new("first"));
        app.update();
        app.world_mut()
            .resource_mut::<N2UpstreamOutbox>()
            .pop()
            .unwrap();

        app.world_mut()
            .entity_mut(entity)
            .insert(Name::new("newer"));
        {
            let mut inbox = app.world_mut().resource_mut::<N2UpstreamInbox>();
            inbox.push(packet(MainSequenceMessage::Transaction(Transaction {
                scene_generation: 61,
                content: ContentArray(vec![modify_name(60, "first")]),
            })));
            inbox.push(packet(accepted(0)));
        }
        app.update();

        assert_eq!(app.world().get::<Name>(entity).unwrap().as_str(), "newer");
        assert_eq!(
            app.world()
                .get::<N2PendingUpstream>(entity)
                .unwrap()
                .transaction_id,
            1
        );
        let next = app
            .world_mut()
            .resource_mut::<N2UpstreamOutbox>()
            .pop()
            .unwrap();
        let MainSequenceMessage::ProposedChangeTransaction(next) =
            MainSequenceMessage::jaw_read(&mut Cursor::new(next)).unwrap()
        else {
            panic!("expected follow-up proposal");
        };
        assert_eq!(next.transaction_id, 1);
    }

    #[test]
    fn inline_buffer_mesh_and_mesh3d_are_mirrored_symmetrically() {
        let mut app = test_app();
        let mut bytes = Vec::new();
        for position in [[0.0f32, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]] {
            for value in position {
                bytes.extend_from_slice(&value.to_le_bytes());
            }
        }
        let mut buffer_content = Vec::new();
        BufferAsset {
            flags: BufferAssetFlags::default(),
            source: BufferSource::Inline(generated::InlineContent(bytes.clone())),
        }
        .jaw_write(&mut buffer_content)
        .unwrap();
        let mut flags = generated::UncompressedFlags::default();
        flags.set_format(generated::IndexFormat::None);
        flags.set_primitive_type(generated::PrimitiveType::Triangles);
        let mut mesh_content = Vec::new();
        MeshAsset {
            view: BufferView {
                offset: 0,
                length: bytes.len() as u64,
                asset_id: BufferAssetID {
                    id: AssetID { id: 1 },
                },
            },
            vertex_count: 3,
            flags,
            bb_min: generated::Vec3::default(),
            bb_max: generated::Vec3 {
                x: 1.0,
                y: 1.0,
                z: 0.0,
            },
            position: generated::PositionAttribute {
                common: generated::UncompressedAttribCommon {
                    view_byte_offset: 0,
                    vertex_stride: 12,
                },
                format: generated::PositionFormat::float3,
            },
            index: generated::UncompressedIndex::default(),
            normal: Default::default(),
            tangent: Default::default(),
            uv_0: Default::default(),
            uv_1: Default::default(),
            joint_0: Default::default(),
            joint_1: Default::default(),
            weight_0: Default::default(),
            weight_1: Default::default(),
            morph_targets: generated::MorphTargetList(Vec::new()),
        }
        .jaw_write(&mut mesh_content)
        .unwrap();
        let mut mesh_component = Vec::new();
        EntityID { id: 70 }.jaw_write(&mut mesh_component).unwrap();
        MeshComponent {
            asset: MeshAssetID {
                id: AssetID { id: 2 },
            },
        }
        .jaw_write(&mut mesh_component)
        .unwrap();
        let asset_type = |identifier| AssetTypeID {
            extension: ExtensionID {
                id: generated::EXTENSION_CORE,
            },
            identifier,
        };

        let content = ContentArray(vec![
            ContentMessage::ModifyAsset(ContentModifyAsset {
                an_asset: AnAsset {
                    asset_type: asset_type(0),
                    asset_id: AssetID { id: 1 },
                },
                content: Content(buffer_content),
            }),
            ContentMessage::ModifyAsset(ContentModifyAsset {
                an_asset: AnAsset {
                    asset_type: asset_type(3),
                    asset_id: AssetID { id: 2 },
                },
                content: Content(mesh_content),
            }),
            ContentMessage::CreateEntities(ContentCreateEntities {
                list: EntityList(vec![EntityID { id: 70 }]),
            }),
            ContentMessage::ModifyComponents(ContentModifyComponents {
                component: component_type(14),
                count: 1,
                content: Content(mesh_component),
            }),
        ]);
        {
            let mut inbox = app.world_mut().resource_mut::<N2UpstreamInbox>();
            inbox.begin_initial_state();
            inbox.push(packet(MainSequenceMessage::Transaction(Transaction {
                scene_generation: 70,
                content,
            })));
            inbox.push(packet(MainSequenceMessage::InitialStateComplete(
                InitialStateComplete {
                    scene_generation: 70,
                },
            )));
        }
        app.update();

        let mesh_handle = app
            .world_mut()
            .query::<&Mesh3d>()
            .single(app.world())
            .unwrap()
            .0
            .clone();
        {
            let mesh = app
                .world()
                .resource::<Assets<Mesh>>()
                .get(&mesh_handle)
                .unwrap();
            assert!(matches!(
                mesh.attribute(Mesh::ATTRIBUTE_POSITION),
                Some(VertexAttributeValues::Float32x3(values)) if values.len() == 3
            ));
        }

        app.world_mut()
            .resource_mut::<Assets<Mesh>>()
            .get_mut(&mesh_handle)
            .unwrap()
            .insert_attribute(
                Mesh::ATTRIBUTE_POSITION,
                vec![[0.0, 0.0, 0.0], [2.0, 0.0, 0.0], [0.0, 2.0, 0.0]],
            );
        app.update();

        let bytes = app
            .world_mut()
            .resource_mut::<N2UpstreamOutbox>()
            .pop()
            .unwrap();
        let MainSequenceMessage::ProposedChangeTransaction(proposal) =
            MainSequenceMessage::jaw_read(&mut Cursor::new(bytes)).unwrap()
        else {
            panic!("expected mesh replacement proposal")
        };
        let modified_asset_ids: Vec<u64> = proposal
            .content
            .0
            .iter()
            .filter_map(|operation| {
                let ProposedContentMessage::ModifyAsset(modify) = operation else {
                    return None;
                };
                Some(modify.an_asset.asset_id.id)
            })
            .collect();
        assert_eq!(modified_asset_ids.len(), 2);
        assert!(modified_asset_ids.contains(&2));
        assert!(modified_asset_ids.iter().any(|id| id >> 32 == 1));
        assert!(!proposal.content.0.iter().any(|operation| matches!(
            operation,
            ProposedContentMessage::ModifyComponents(modify)
                if modify.component.identifier == 14
        )));

        app.world_mut()
            .resource_mut::<N2UpstreamInbox>()
            .push(packet(rejected(proposal.transaction_id)));
        app.update();
        let restored = app
            .world()
            .resource::<Assets<Mesh>>()
            .get(&mesh_handle)
            .unwrap();
        assert!(matches!(
            restored.attribute(Mesh::ATTRIBUTE_POSITION),
            Some(VertexAttributeValues::Float32x3(values)) if values[1] == [1.0, 0.0, 0.0]
        ));

        app.world_mut()
            .resource_mut::<Assets<Mesh>>()
            .get_mut(&mesh_handle)
            .unwrap()
            .insert_attribute(
                Mesh::ATTRIBUTE_POSITION,
                vec![[0.0, 0.0, 0.0], [3.0, 0.0, 0.0], [0.0, 3.0, 0.0]],
            );
        app.update();
        let bytes = app
            .world_mut()
            .resource_mut::<N2UpstreamOutbox>()
            .pop()
            .unwrap();
        let MainSequenceMessage::ProposedChangeTransaction(second) =
            MainSequenceMessage::jaw_read(&mut Cursor::new(bytes)).unwrap()
        else {
            panic!("expected second mesh replacement proposal")
        };

        app.world_mut()
            .resource_mut::<Assets<Mesh>>()
            .get_mut(&mesh_handle)
            .unwrap()
            .insert_attribute(
                Mesh::ATTRIBUTE_POSITION,
                vec![[0.0, 0.0, 0.0], [4.0, 0.0, 0.0], [0.0, 4.0, 0.0]],
            );
        app.world_mut()
            .resource_mut::<N2UpstreamInbox>()
            .push(packet(rejected(second.transaction_id)));
        app.update();
        let preserved = app
            .world()
            .resource::<Assets<Mesh>>()
            .get(&mesh_handle)
            .unwrap();
        assert!(matches!(
            preserved.attribute(Mesh::ATTRIBUTE_POSITION),
            Some(VertexAttributeValues::Float32x3(values)) if values[1] == [4.0, 0.0, 0.0]
        ));
        assert!(
            app.world()
                .resource::<N2UpstreamOutbox>()
                .queue
                .front()
                .is_some()
        );
    }

    #[test]
    fn local_deletion_is_proposed_and_rejection_restores_from_shadow() {
        let mut app = test_app();
        {
            let mut inbox = app.world_mut().resource_mut::<N2UpstreamInbox>();
            inbox.begin_initial_state_with_namespace(6);
            inbox.push(packet(MainSequenceMessage::Transaction(Transaction {
                scene_generation: 1,
                content: ContentArray(vec![
                    ContentMessage::CreateEntities(ContentCreateEntities {
                        list: EntityList(vec![EntityID { id: 55 }]),
                    }),
                    modify_name(55, "canonical"),
                ]),
            })));
            inbox.push(packet(MainSequenceMessage::InitialStateComplete(
                InitialStateComplete {
                    scene_generation: 1,
                },
            )));
        }
        app.update();

        let original = app
            .world_mut()
            .query::<(Entity, &N2UpstreamEntity)>()
            .iter(app.world())
            .find_map(|(entity, upstream)| (upstream.id == 55).then_some(entity))
            .unwrap();
        app.world_mut().despawn(original);
        app.update();

        let bytes = app
            .world_mut()
            .resource_mut::<N2UpstreamOutbox>()
            .pop()
            .unwrap();
        let MainSequenceMessage::ProposedChangeTransaction(proposal) =
            MainSequenceMessage::jaw_read(&mut Cursor::new(bytes)).unwrap()
        else {
            panic!("expected deletion proposal")
        };
        assert!(proposal.content.0.iter().any(|operation| {
            let ProposedContentMessage::DeleteEntities(delete) = operation else {
                return false;
            };
            delete.list.0.iter().any(|entity| {
                let raw = entity.id;
                raw == 55
            })
        }));

        app.world_mut()
            .resource_mut::<N2UpstreamInbox>()
            .push(packet(rejected(proposal.transaction_id)));
        app.update();

        let restored = app
            .world_mut()
            .query::<(Entity, &N2UpstreamEntity, &Name)>()
            .iter(app.world())
            .find_map(|(entity, upstream, name)| {
                (upstream.id == 55 && name.as_str() == "canonical").then_some(entity)
            })
            .unwrap();
        assert_ne!(restored, original);
    }

    #[test]
    fn local_mesh_proposal_publishes_inline_dependencies_before_component() {
        let mut app = test_app();
        {
            let mut inbox = app.world_mut().resource_mut::<N2UpstreamInbox>();
            inbox.begin_initial_state_with_namespace(12);
            inbox.push(packet(MainSequenceMessage::InitialStateComplete(
                InitialStateComplete {
                    scene_generation: 1,
                },
            )));
        }
        app.update();

        let mesh = app
            .world_mut()
            .resource_mut::<Assets<Mesh>>()
            .add(Mesh::from(bevy::shape::Triangle2d::default()));
        app.world_mut().spawn((N2ProposeUpstream, Mesh3d(mesh)));
        app.update();

        let bytes = app
            .world_mut()
            .resource_mut::<N2UpstreamOutbox>()
            .pop()
            .unwrap();
        let MainSequenceMessage::ProposedChangeTransaction(proposal) =
            MainSequenceMessage::jaw_read(&mut Cursor::new(bytes)).unwrap()
        else {
            panic!("expected mesh proposal")
        };
        let operations = &proposal.content.0;
        let buffer_index = operations
            .iter()
            .position(|operation| {
                matches!(operation, ProposedContentMessage::ModifyAsset(modify)
                    if modify.an_asset.asset_type.identifier == 0)
            })
            .unwrap();
        let mesh_index = operations
            .iter()
            .position(|operation| {
                matches!(operation, ProposedContentMessage::ModifyAsset(modify)
                    if modify.an_asset.asset_type.identifier == 3)
            })
            .unwrap();
        let component_index = operations
            .iter()
            .position(|operation| {
                matches!(operation, ProposedContentMessage::ModifyComponents(modify)
                    if modify.component.identifier == 14)
            })
            .unwrap();
        assert!(buffer_index < mesh_index && mesh_index < component_index);

        let ProposedContentMessage::ModifyAsset(buffer) = &operations[buffer_index] else {
            unreachable!()
        };
        let buffer_id = buffer.an_asset.asset_id.id;
        assert_eq!(buffer_id >> 32, 12);
        let wire = BufferAsset::jaw_read(&mut Cursor::new(buffer.content.0.as_slice())).unwrap();
        assert!(matches!(wire.source, BufferSource::Inline(_)));
    }
}
