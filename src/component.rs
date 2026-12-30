//! Component registration, implicit publication, and frame synchronization.

use std::{any::type_name, marker::PhantomData};

use bevy::{
    app::{Last, MainScheduleOrder},
    ecs::{
        component::Component,
        error::Result,
        lifecycle::RemovedComponents,
        schedule::{IntoScheduleConfigs, ScheduleLabel, SystemSet},
    },
    prelude::{
        App, ChildOf, DetectChanges, Entity, Plugin, Query, Ref, Res, ResMut, Resource, World,
    },
};

use crate::{entity::N2Entity, generated::ExtensionID};

/// An aligned counterpart to the packed wire `ComponentTypeID`.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct ComponentTypeKey {
    pub extension: u16,
    pub identifier: u16,
}

impl ComponentTypeKey {
    pub const fn new(extension: u16, identifier: u16) -> Self {
        Self {
            extension,
            identifier,
        }
    }

    pub(crate) const fn to_wire(self) -> crate::generated::ComponentTypeID {
        crate::generated::ComponentTypeID {
            extension: ExtensionID { id: self.extension },
            identifier: self.identifier,
        }
    }
}

/// A Bevy component that participates in NOODLES2 synchronization.
pub trait N2Component: Component {
    const TYPE: ComponentTypeKey;

    /// Reports entity references which must exist before this component is
    /// applied. Weak semantic references intentionally do not report targets.
    fn visit_required_entities(&self, _visitor: &mut dyn FnMut(Entity)) {}

    /// Appends only the component payload. The transaction layer supplies the
    /// entity ID and outer content framing.
    fn encode(&self, world: &World, output: &mut Vec<u8>) -> Result<()>;
}

/// Prevents automatic or protocol-native publication of this entity and its
/// Bevy hierarchy subtree.
#[derive(Component, Clone, Copy, Debug, Default)]
pub struct NoN2Publish;

/// Publishes an otherwise non-renderable Bevy entity. Renderable entities and
/// entities carrying protocol-native components do not need this marker.
#[derive(Component, Clone, Copy, Debug, Default)]
pub struct N2Publish;

pub trait N2ComponentProjection: Send + Sync + 'static {
    type Source: Component;
    const TYPE: ComponentTypeKey;
    const ANCHOR: bool = false;

    /// Whether this projection currently has enough derived state to encode.
    /// This lets asynchronous or asset-backed projections remain absent until
    /// their protocol representation has been prepared.
    fn is_available(_source: &Self::Source, _world: &World) -> bool {
        true
    }

    fn visit_required_entities(_source: &Self::Source, _visitor: &mut dyn FnMut(Entity)) {}

    fn encode(source: &Self::Source, world: &World, output: &mut Vec<u8>) -> Result<()>;
}

#[derive(Clone, Copy)]
struct ComponentProvider {
    name: &'static str,
    contains: fn(&World, Entity) -> bool,
    encode: fn(&World, Entity, &mut Vec<u8>) -> Result<bool>,
}

pub(crate) struct ComponentRegistration {
    pub(crate) key: ComponentTypeKey,
    explicit_name: Option<&'static str>,
    providers: Vec<ComponentProvider>,
}

impl ComponentRegistration {
    pub(crate) fn contains(&self, world: &World, entity: Entity) -> bool {
        self.providers
            .iter()
            .any(|provider| (provider.contains)(world, entity))
    }

    pub(crate) fn encode(
        &self,
        world: &World,
        entity: Entity,
        output: &mut Vec<u8>,
    ) -> Result<bool> {
        for provider in &self.providers {
            if (provider.contains)(world, entity) {
                return (provider.encode)(world, entity, output);
            }
        }
        Ok(false)
    }
}

#[derive(Resource, Default)]
pub struct N2ComponentRegistry {
    pub(crate) registrations: Vec<ComponentRegistration>,
}

impl N2ComponentRegistry {
    pub fn registered_types(&self) -> impl Iterator<Item = ComponentTypeKey> + '_ {
        self.registrations.iter().map(|entry| entry.key)
    }
}

#[derive(Resource)]
struct RegisteredComponent<T: N2Component> {
    slot: usize,
    marker: PhantomData<fn() -> T>,
}

#[derive(Resource)]
struct RegisteredProjection<P: N2ComponentProjection> {
    slot: usize,
    marker: PhantomData<fn() -> P>,
}

pub(crate) struct ComponentBatch {
    pub(crate) component: ComponentTypeKey,
    /// Bevy entities changed or removed this frame. Reused each frame.
    pub(crate) touched: Vec<Entity>,
    /// Packed `(EntityID, Component)` pairs. Reused each frame.
    pub(crate) modified_content: Vec<u8>,
    pub(crate) modified_count: u32,
    /// Protocol IDs whose component is absent in the final frame state.
    pub(crate) removed: Vec<N2Entity>,
}

impl ComponentBatch {
    pub(crate) fn new(component: ComponentTypeKey) -> Self {
        Self {
            component,
            touched: Vec::new(),
            modified_content: Vec::new(),
            modified_count: 0,
            removed: Vec::new(),
        }
    }

    pub(crate) fn clear_after_send(&mut self) {
        self.modified_content.clear();
        self.modified_count = 0;
        self.removed.clear();
    }
}

/// Allocation-reusing workspace shared by component collection and content-batch
/// serialization. There is one stable batch for every registered component.
#[derive(Resource, Default)]
pub(crate) struct TransactionScratch {
    pub(crate) components: Vec<ComponentBatch>,
    pub(crate) discovered_entities: Vec<Entity>,
    pub(crate) newly_created: Vec<(Entity, N2Entity)>,
    pub(crate) despawned_bevy_entities: Vec<Entity>,
    pub(crate) created_entities: Vec<N2Entity>,
    pub(crate) deleted_entities: Vec<N2Entity>,
}

impl TransactionScratch {
    pub(crate) fn is_empty(&self) -> bool {
        self.created_entities.is_empty()
            && self.deleted_entities.is_empty()
            && self
                .components
                .iter()
                .all(|batch| batch.modified_count == 0 && batch.removed.is_empty())
    }

    pub(crate) fn clear_after_send(&mut self) {
        self.created_entities.clear();
        self.deleted_entities.clear();
        for batch in &mut self.components {
            batch.clear_after_send();
        }
    }
}

/// Lightweight diagnostics for the last successfully serialized content batch.
#[derive(Resource, Default, Clone, Copy, Debug, Eq, PartialEq)]
pub struct N2BatchStats {
    pub emitted: bool,
    pub asset_operations: usize,
    pub created_entities: usize,
    pub modified_components: usize,
    pub removed_components: usize,
    pub deleted_entities: usize,
}

#[deprecated(note = "transactions were replaced by content batches")]
pub type N2TransactionStats = N2BatchStats;

#[derive(ScheduleLabel, Clone, Debug, Eq, Hash, PartialEq)]
pub struct N2Sync;

#[derive(SystemSet, Clone, Debug, Eq, Hash, PartialEq)]
pub enum N2SyncSet {
    Discover,
    PrepareAssets,
    Collect,
    Assemble,
    Send,
    Snapshot,
}

pub trait N2ComponentAppExt {
    fn register_n2_component<T: N2Component>(&mut self) -> &mut Self;
    fn register_n2_projection<P: N2ComponentProjection>(&mut self) -> &mut Self;
}

impl N2ComponentAppExt for App {
    fn register_n2_component<T: N2Component>(&mut self) -> &mut Self {
        self.world_mut().register_component::<T>();

        let provider = ComponentProvider {
            name: type_name::<T>(),
            contains: |world, entity| world.get::<T>(entity).is_some(),
            encode: encode_component::<T>,
        };

        let slot = {
            let mut registry = self.world_mut().resource_mut::<N2ComponentRegistry>();
            if let Some((slot, existing)) = registry
                .registrations
                .iter_mut()
                .enumerate()
                .find(|(_, entry)| entry.key == T::TYPE)
            {
                if let Some(name) = existing.explicit_name {
                    panic!(
                        "NOODLES2 component ID {:?} registered by both {} and {}",
                        T::TYPE,
                        name,
                        type_name::<T>()
                    );
                }
                existing.explicit_name = Some(type_name::<T>());
                existing.providers.insert(0, provider);
                slot
            } else {
                let slot = registry.registrations.len();
                registry.registrations.push(ComponentRegistration {
                    key: T::TYPE,
                    explicit_name: Some(type_name::<T>()),
                    providers: vec![provider],
                });
                self.world_mut()
                    .resource_mut::<TransactionScratch>()
                    .components
                    .push(ComponentBatch::new(T::TYPE));
                slot
            }
        };

        self.world_mut().insert_resource(RegisteredComponent::<T> {
            slot,
            marker: PhantomData,
        });
        self.add_systems(
            N2Sync,
            collect_component_changes::<T>.in_set(N2SyncSet::Collect),
        )
    }

    fn register_n2_projection<P: N2ComponentProjection>(&mut self) -> &mut Self {
        self.world_mut().register_component::<P::Source>();
        let provider = ComponentProvider {
            name: type_name::<P>(),
            contains: projection_contains::<P>,
            encode: encode_projection::<P>,
        };

        let slot = {
            let mut registry = self.world_mut().resource_mut::<N2ComponentRegistry>();
            if let Some((slot, registration)) = registry
                .registrations
                .iter_mut()
                .enumerate()
                .find(|(_, entry)| entry.key == P::TYPE)
            {
                if registration
                    .providers
                    .iter()
                    .any(|existing| existing.name == type_name::<P>())
                {
                    panic!("NOODLES2 projection {} registered twice", type_name::<P>());
                }
                registration.providers.push(provider);
                slot
            } else {
                let slot = registry.registrations.len();
                registry.registrations.push(ComponentRegistration {
                    key: P::TYPE,
                    explicit_name: None,
                    providers: vec![provider],
                });
                self.world_mut()
                    .resource_mut::<TransactionScratch>()
                    .components
                    .push(ComponentBatch::new(P::TYPE));
                slot
            }
        };

        self.world_mut().insert_resource(RegisteredProjection::<P> {
            slot,
            marker: PhantomData,
        });
        self.add_systems(
            N2Sync,
            collect_projection_changes::<P>.in_set(N2SyncSet::Collect),
        )
    }
}

pub struct N2ComponentPlugin;

impl Plugin for N2ComponentPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<crate::entity::N2Entities>()
            .init_resource::<N2ComponentRegistry>()
            .init_resource::<TransactionScratch>()
            .init_resource::<N2BatchStats>()
            .init_schedule(N2Sync)
            .configure_sets(
                N2Sync,
                (
                    N2SyncSet::Discover,
                    N2SyncSet::PrepareAssets,
                    N2SyncSet::Collect,
                    N2SyncSet::Assemble,
                    N2SyncSet::Send,
                    N2SyncSet::Snapshot,
                )
                    .chain(),
            )
            .add_systems(N2Sync, discover_marked_entities.in_set(N2SyncSet::Discover))
            .add_systems(N2Sync, assemble_frame_changes.in_set(N2SyncSet::Assemble));

        app.world_mut()
            .resource_mut::<MainScheduleOrder>()
            .insert_after(Last, N2Sync);
    }
}

fn collect_component_changes<T: N2Component>(
    registration: Res<RegisteredComponent<T>>,
    mut removed: RemovedComponents<T>,
    components: Query<(Entity, Ref<T>)>,
    mut scratch: ResMut<TransactionScratch>,
) {
    let slot = registration.slot;
    scratch.components[slot].touched.extend(removed.read());

    for (entity, component) in &components {
        scratch.discovered_entities.push(entity);
        component.visit_required_entities(&mut |target| {
            scratch.discovered_entities.push(target);
        });
        if component.is_changed() {
            scratch.components[slot].touched.push(entity);
        }
    }
}

fn collect_projection_changes<P: N2ComponentProjection>(
    registration: Res<RegisteredProjection<P>>,
    mut removed: RemovedComponents<P::Source>,
    components: Query<(Entity, Ref<P::Source>)>,
    mut scratch: ResMut<TransactionScratch>,
) {
    let slot = registration.slot;
    scratch.components[slot].touched.extend(removed.read());
    for (entity, source) in &components {
        if P::ANCHOR {
            scratch.discovered_entities.push(entity);
        }
        if P::ANCHOR || source.is_changed() {
            P::visit_required_entities(&source, &mut |target| {
                scratch.discovered_entities.push(target);
            });
        }
        if source.is_changed() {
            scratch.components[slot].touched.push(entity);
        }
    }
}

fn encode_component<T: N2Component>(
    world: &World,
    entity: Entity,
    output: &mut Vec<u8>,
) -> Result<bool> {
    let Some(component) = world.get::<T>(entity) else {
        return Ok(false);
    };
    component.encode(world, output)?;
    Ok(true)
}

fn encode_projection<P: N2ComponentProjection>(
    world: &World,
    entity: Entity,
    output: &mut Vec<u8>,
) -> Result<bool> {
    let Some(source) = world.get::<P::Source>(entity) else {
        return Ok(false);
    };
    P::encode(source, world, output)?;
    Ok(true)
}

fn projection_contains<P: N2ComponentProjection>(world: &World, entity: Entity) -> bool {
    world
        .get::<P::Source>(entity)
        .is_some_and(|source| P::is_available(source, world))
}

fn discover_marked_entities(
    marked: Query<Entity, bevy::ecs::query::With<N2Publish>>,
    mut scratch: ResMut<TransactionScratch>,
) {
    scratch.discovered_entities.extend(marked.iter());
}

pub(crate) fn is_excluded(world: &World, mut entity: Entity) -> bool {
    loop {
        if world.get::<NoN2Publish>(entity).is_some() {
            return true;
        }
        let Some(parent) = world.get::<ChildOf>(entity) else {
            return false;
        };
        entity = parent.parent();
    }
}

fn assemble_frame_changes(world: &mut World) -> Result<()> {
    let mut scratch = world
        .remove_resource::<TransactionScratch>()
        .expect("transaction scratch is initialized");

    let anchor_count = scratch.discovered_entities.len();
    for index in 0..anchor_count {
        let mut entity = scratch.discovered_entities[index];
        while let Some(parent) = world.get::<ChildOf>(entity) {
            entity = parent.parent();
            scratch.discovered_entities.push(entity);
        }
    }

    scratch.discovered_entities.sort_unstable();
    scratch.discovered_entities.dedup();
    scratch
        .discovered_entities
        .retain(|entity| world.entities().contains(*entity) && !is_excluded(world, *entity));

    scratch.newly_created.clear();
    scratch.despawned_bevy_entities.clear();
    {
        let entities = world.resource::<crate::entity::N2Entities>();
        scratch
            .despawned_bevy_entities
            .extend(entities.live_bevy_entities().filter(|entity| {
                !world.entities().contains(*entity)
                    || scratch.discovered_entities.binary_search(entity).is_err()
            }));
    }

    let status = *world.resource::<crate::peer::N2SessionStatus>();
    let can_allocate =
        status.local_node.is_some() && matches!(status.phase, crate::peer::N2SessionPhase::Live);

    let mut released_entities = Vec::new();
    {
        let mut entities = world.resource_mut::<crate::entity::N2Entities>();
        for index in 0..scratch.discovered_entities.len() {
            let entity = scratch.discovered_entities[index];
            if can_allocate && entities.get_live(entity).is_none() {
                let id = entities.ensure(entity);
                scratch.newly_created.push((entity, id));
            }
        }
        for index in 0..scratch.despawned_bevy_entities.len() {
            let entity = scratch.despawned_bevy_entities[index];
            if let Some(id) = entities.release(entity) {
                released_entities.push(id);
            }
        }
    }
    for id in released_entities {
        if world
            .resource::<crate::peer::N2Ownership>()
            .is_locally_owned(
                id,
                &status,
                world.resource::<crate::peer::N2SessionRoster>(),
            )
        {
            scratch.deleted_entities.push(id);
        }
    }
    scratch.discovered_entities.clear();
    scratch.despawned_bevy_entities.clear();

    scratch
        .created_entities
        .extend(scratch.newly_created.iter().map(|(_, id)| *id));
    scratch.deleted_entities.sort_unstable();

    let registrations = &world.resource::<N2ComponentRegistry>().registrations;

    // Referenced entities can become newly published without their existing
    // components changing. Touch every component they currently carry.
    for (local_entity, _) in &scratch.newly_created {
        for (slot, registration) in registrations.iter().enumerate() {
            if registration.contains(world, *local_entity) {
                scratch.components[slot].touched.push(*local_entity);
            }
        }
    }
    scratch.newly_created.clear();

    for (slot, registration) in registrations.iter().enumerate() {
        let batch = &mut scratch.components[slot];
        debug_assert_eq!(batch.component, registration.key);
        batch.touched.sort_unstable();
        batch.touched.dedup();
        batch.modified_content.clear();
        batch.modified_count = 0;
        batch.removed.clear();

        for local_entity in batch.touched.drain(..) {
            let Some(entity) = world
                .resource::<crate::entity::N2Entities>()
                .get(local_entity)
            else {
                continue;
            };

            let locally_owned = world
                .resource::<crate::peer::N2Ownership>()
                .is_locally_owned(
                    entity,
                    &status,
                    world.resource::<crate::peer::N2SessionRoster>(),
                );
            if !locally_owned {
                continue;
            }

            let deleted = scratch.deleted_entities.binary_search(&entity).is_ok();
            // ProposalTarget is immutable. Withdrawing a proposal must leave
            // the target attached until DeleteEntities removes the proposal.
            if deleted && registration.key == crate::core::N2ProposalTarget::TYPE {
                continue;
            }
            if !deleted && registration.contains(world, local_entity) {
                use crate::generated::JawWrite;
                entity.to_wire().jaw_write(&mut batch.modified_content)?;
                let encoded =
                    registration.encode(world, local_entity, &mut batch.modified_content)?;
                debug_assert!(encoded);
                batch.modified_count = batch
                    .modified_count
                    .checked_add(1)
                    .expect("component modification count exceeds u32");
            } else {
                // Retaining removals for despawned entities removes their
                // outgoing references before ContentDeleteEntities is applied.
                batch.removed.push(entity);
            }
        }
        batch.removed.sort_unstable();
        batch.removed.dedup();
    }

    world.insert_resource(scratch);
    Ok(())
}
