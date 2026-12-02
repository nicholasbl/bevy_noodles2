//! Transient session broadcasts with observers on replicated registry entities.

use std::io::Cursor;

use bevy::{
    ecs::{
        error::{ContextExt, Result},
        system::SystemParam,
    },
    prelude::*,
};

use crate::{
    component::{ComponentTypeKey, N2Component, N2ComponentAppExt, N2Sync, N2SyncSet},
    entity::N2Entities,
    generated::{self as wire, Any, JawRead, JawWrite},
    peer::{
        IncomingDecodeContext, IncomingMirrorContext, N2IncomingAppExt, N2IncomingComponent,
        N2OutboundFrame, N2OutboundQueue, N2Route, N2SessionPhase, N2SessionRoster,
        N2SessionRoutes, N2SessionStatus, UpstreamEncodeContext,
    },
};

/// A definition ID is scoped to one registry. Keep its meaning stable for
/// the life of the registry, including after removing the definition.
#[derive(Clone, Debug, PartialEq)]
pub struct N2EventDefinition(pub wire::EventDefinition);

impl N2EventDefinition {
    pub fn new(id: u16, name: impl Into<String>) -> Self {
        Self(wire::EventDefinition {
            definition_identifier: id,
            scope: wire::EventScopeValue::Broadcast.into(),
            name: wire::EventName(name.into().into_bytes()),
            description: wire::DescriptionText(Vec::new()),
            semantic_tags: wire::SemanticTagList(Vec::new()),
            arguments: wire::EventArgumentHintList(Vec::new()),
        })
    }

    pub fn local(id: u16, name: impl Into<String>) -> Self {
        let mut definition = Self::new(id, name);
        definition.0.scope = wire::EventScopeValue::Local.into();
        definition
    }
}

/// Replicated event definitions. Each registry must have unique IDs and names.
#[derive(Component, Clone, Debug, PartialEq)]
pub struct N2EventRegistry(pub wire::EventRegistryComponent);

impl N2EventRegistry {
    pub fn new(definitions: impl IntoIterator<Item = N2EventDefinition>) -> Self {
        Self(wire::EventRegistryComponent {
            events: wire::EventDefinitionList(
                definitions.into_iter().map(|value| value.0).collect(),
            ),
        })
    }

    pub fn definitions(&self) -> &[wire::EventDefinition] {
        &self.0.events.0
    }

    pub fn definition(&self, id: u16) -> Option<&wire::EventDefinition> {
        self.definitions()
            .iter()
            .find(|value| value.definition_identifier == id)
    }
}

impl N2Component for N2EventRegistry {
    const TYPE: ComponentTypeKey =
        ComponentTypeKey::new(wire::EXTENSION_CORE, wire::CORE_COMP_EVENT_REGISTRY);

    fn encode(&self, _: &World, output: &mut Vec<u8>) -> Result<()> {
        Ok(self.0.jaw_write(output)?)
    }
}

impl N2IncomingComponent for N2EventRegistry {
    type Component = Self;
    const TYPE: ComponentTypeKey = <Self as N2Component>::TYPE;

    fn decode(reader: &mut Cursor<&[u8]>, _: &IncomingDecodeContext<'_>) -> Result<Self> {
        Ok(Self(wire::EventRegistryComponent::jaw_read(reader)?))
    }

    fn mirror(source: &Self, _: &IncomingMirrorContext<'_>) -> Result<Self> {
        Ok(source.clone())
    }

    fn encode_upstream(
        source: &Self,
        _: &UpstreamEncodeContext<'_>,
        output: &mut Vec<u8>,
    ) -> Result<()> {
        Ok(source.0.jaw_write(output)?)
    }
}

/// Delivered once on the local replica of the registry, including on the emitter.
#[derive(EntityEvent, Debug)]
pub struct N2Event {
    pub entity: Entity,
    pub definition: u16,
    pub source: u32,
    pub arguments: Vec<Any>,
}

#[derive(EntityEvent, Debug)]
pub struct N2LocalEvent {
    pub entity: Entity,
    pub definition: u16,
    pub arguments: Vec<Any>,
}

#[derive(Resource, Clone, Debug)]
pub struct N2EventSettings {
    pub max_queued_events: usize,
    pub max_record_bytes: usize,
}

impl Default for N2EventSettings {
    fn default() -> Self {
        Self {
            max_queued_events: 32,
            max_record_bytes: 64 * 1024,
        }
    }
}

struct PendingEvent {
    message: wire::EventMessage,
    bytes: Vec<u8>,
}

#[derive(Resource, Default)]
struct PendingEvents(Vec<PendingEvent>);

/// Queues transient broadcasts from ordinary Bevy systems.
#[derive(SystemParam)]
pub struct N2EventWriter<'w, 's> {
    session: Res<'w, N2SessionStatus>,
    entities: Res<'w, N2Entities>,
    registries: Query<'w, 's, &'static N2EventRegistry>,
    settings: Res<'w, N2EventSettings>,
    pending: ResMut<'w, PendingEvents>,
}

impl N2EventWriter<'_, '_> {
    /// Queue delivery after this frame's content batch. The registry must
    /// already have a session ID. Argument hints are informational.
    pub fn emit(&mut self, registry: Entity, definition: u16, arguments: Vec<Any>) -> Result<()> {
        let source = self
            .session
            .local_node
            .filter(|_| self.session.phase == N2SessionPhase::Live)
            .context("NOODLES2 session is not live")?;
        let id = self
            .entities
            .get_live(registry)
            .context("event registry is not published")?;
        let scope = self
            .registries
            .get(registry)
            .ok()
            .and_then(|registry| registry.definition(definition))
            .context("event definition is not registered")?
            .scope;
        if scope.value()? != wire::EventScopeValue::Broadcast || !shared_arguments(&arguments) {
            return Err("invalid Broadcast event scope or arguments".into());
        }
        if self.pending.0.len() >= self.settings.max_queued_events {
            return Err("NOODLES2 event queue is full".into());
        }
        let message = wire::MainSequenceMessage::EventMessage(wire::EventMessage {
            source: wire::NodeID { id: source },
            event_type: wire::EventTypeID {
                registry: id.to_wire(),
                definition_identifier: definition,
            },
            args: wire::EventArgumentList(arguments),
        });
        let bytes = crate::peer::encode_limited(&message, self.settings.max_record_bytes)?;
        let wire::MainSequenceMessage::EventMessage(message) = message else {
            unreachable!()
        };
        self.pending.0.push(PendingEvent { message, bytes });
        Ok(())
    }
}

pub(crate) fn install(app: &mut App) {
    app.init_resource::<N2EventSettings>()
        .init_resource::<PendingEvents>()
        .init_resource::<PendingLocalEvents>()
        .register_n2_component::<N2EventRegistry>()
        .register_n2_incoming_component::<N2EventRegistry>()
        .add_systems(
            PreUpdate,
            flush_local.in_set(crate::code::CodeSystems::Events),
        )
        .add_systems(N2Sync, flush_events.after(N2SyncSet::Send));
}

fn delivery(world: &World, message: wire::EventMessage) -> Option<N2Event> {
    let entity = world
        .resource::<N2Entities>()
        .resolve(message.event_type.registry.id)?;
    let definition = message.event_type.definition_identifier;
    if world
        .get::<N2EventRegistry>(entity)?
        .definition(definition)?
        .scope
        .value()
        .ok()?
        != wire::EventScopeValue::Broadcast
        || !shared_arguments(&message.args.0)
    {
        return None;
    }
    Some(N2Event {
        entity,
        definition,
        source: message.source.id,
        arguments: message.args.0,
    })
}

fn flush_events(world: &mut World) {
    let pending = std::mem::take(&mut world.resource_mut::<PendingEvents>().0);
    let status = *world.resource::<N2SessionStatus>();
    if status.phase != N2SessionPhase::Live {
        return;
    }
    for event in pending {
        if status.local_node != Some(event.message.source.id) {
            continue;
        }
        let Some(delivery) = delivery(world, event.message.clone()) else {
            continue;
        };
        world
            .resource_mut::<N2OutboundQueue>()
            .push(N2OutboundFrame::broadcast(event.bytes));
        world.trigger(delivery);
        record_for_code(world, wire::CodeEventInput::Broadcast(event.message));
    }
}

pub(crate) fn drop_inbound(world: &World, bytes: &[u8]) -> bool {
    bytes.first() == Some(&(wire::MainSequenceMessageDiscriminant::EventMessage as u8))
        && world
            .get_resource::<N2EventSettings>()
            .is_none_or(|settings| bytes.len() > settings.max_record_bytes)
}

pub(crate) fn receive(
    world: &mut World,
    ingress: Entity,
    bytes: Vec<u8>,
    message: wire::EventMessage,
) {
    let session = world.resource::<N2SessionStatus>();
    let Some(local) = session
        .local_node
        .filter(|_| session.phase == N2SessionPhase::Live)
    else {
        return;
    };
    let route = world.resource::<N2SessionRoutes>().resolve(
        local,
        message.source.id,
        None,
        world.resource::<N2SessionRoster>(),
    );
    if route != N2Route::Edge(ingress) {
        return;
    }
    if !shared_arguments(&message.args.0)
        || crate::code::is_local(message.event_type.registry.id)
        || event_scope(world, message.event_type) == Some(wire::EventScopeValue::Local)
    {
        return;
    }
    world
        .resource_mut::<N2OutboundQueue>()
        .push(N2OutboundFrame {
            bytes,
            target_edge: None,
            exclude_edge: Some(ingress),
        });
    if let Some(event) = delivery(world, message.clone()) {
        world.trigger(event);
        record_for_code(world, wire::CodeEventInput::Broadcast(message));
    }
}

pub(crate) fn shared_arguments(arguments: &[Any]) -> bool {
    arguments.iter().all(|value| match value {
        Any::EntityID(id) => !crate::code::is_local(id.id),
        Any::AnAsset(asset) => !crate::code::is_local(asset.asset_id.id),
        Any::Array(array) => shared_arguments(&array.0),
        Any::Map(map) => map
            .0
            .iter()
            .all(|pair| shared_arguments(std::slice::from_ref(&pair.value))),
        _ => true,
    })
}

#[derive(Resource, Default)]
struct PendingLocalEvents(Vec<wire::LocalEvent>);

pub(crate) fn event_scope(
    world: &World,
    event: wire::EventTypeID,
) -> Option<wire::EventScopeValue> {
    let entity = world.resource::<N2Entities>().resolve(event.registry.id)?;
    world
        .get::<N2EventRegistry>(entity)?
        .definition(event.definition_identifier)?
        .scope
        .value()
        .ok()
}

/// Queue a Local event on a published registry for this peer only.
pub fn emit_local(
    world: &mut World,
    event_type: wire::EventTypeID,
    arguments: Vec<Any>,
) -> Result<()> {
    let prepared = prepare_events(
        world,
        vec![wire::CodeEventInput::Local(wire::LocalEvent {
            event_type,
            args: wire::EventArgumentList(arguments),
        })],
    )?;
    queue_prepared(world, prepared);
    Ok(())
}

pub(crate) enum PreparedEvent {
    Local(wire::LocalEvent),
    Broadcast(wire::EventMessage, Vec<u8>),
}

pub(crate) fn prepare_events(
    world: &World,
    events: Vec<wire::CodeEventInput>,
) -> Result<Vec<PreparedEvent>> {
    let settings = world.resource::<N2EventSettings>();
    let mut local = world.resource::<PendingLocalEvents>().0.len();
    let mut broadcast = world.resource::<PendingEvents>().0.len();
    events
        .into_iter()
        .map(|event| match event {
            wire::CodeEventInput::Local(event) => {
                local += 1;
                if event_scope(world, event.event_type) != Some(wire::EventScopeValue::Local)
                    || local > settings.max_queued_events
                {
                    return Err("Local event denied or local queue full".into());
                }
                crate::peer::encode_limited(&event, settings.max_record_bytes)?;
                Ok(PreparedEvent::Local(event))
            }
            wire::CodeEventInput::Broadcast(event) => {
                broadcast += 1;
                if event_scope(world, event.event_type) != Some(wire::EventScopeValue::Broadcast)
                    || broadcast > settings.max_queued_events
                    || !shared_arguments(&event.args.0)
                {
                    return Err("Broadcast event denied or broadcast queue full".into());
                }
                let bytes = crate::peer::encode_limited(
                    &wire::MainSequenceMessage::EventMessage(event.clone()),
                    settings.max_record_bytes,
                )?;
                Ok(PreparedEvent::Broadcast(event, bytes))
            }
        })
        .collect()
}

pub(crate) fn queue_prepared(world: &mut World, events: Vec<PreparedEvent>) {
    for event in events {
        match event {
            PreparedEvent::Local(event) => world.resource_mut::<PendingLocalEvents>().0.push(event),
            PreparedEvent::Broadcast(message, bytes) => world
                .resource_mut::<PendingEvents>()
                .0
                .push(PendingEvent { message, bytes }),
        }
    }
}

fn flush_local(world: &mut World) {
    let pending = std::mem::take(&mut world.resource_mut::<PendingLocalEvents>().0);
    for event in pending {
        if event_scope(world, event.event_type) != Some(wire::EventScopeValue::Local) {
            continue;
        }
        let entity = world
            .resource::<N2Entities>()
            .resolve(event.event_type.registry.id)
            .unwrap();
        world.trigger(N2LocalEvent {
            entity,
            definition: event.event_type.definition_identifier,
            arguments: event.args.0.clone(),
        });
        record_for_code(world, wire::CodeEventInput::Local(event));
    }
}

fn record_for_code(world: &mut World, event: wire::CodeEventInput) {
    #[cfg(feature = "wasm")]
    crate::code::record_event(world, event);
    #[cfg(not(feature = "wasm"))]
    let _ = (world, event);
}
