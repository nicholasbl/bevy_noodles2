//! Directed calls and endpoint observers for the Core extension.

use std::{
    io::Cursor,
    time::{Duration, Instant},
};

use bevy::{
    ecs::{error::Result, observer::IntoEntityObserver},
    platform::collections::HashMap,
    prelude::*,
};

use crate::{
    component::{ComponentTypeKey, N2Component, N2ComponentAppExt, NoN2Publish},
    entity::{N2Entities, N2Entity},
    generated::{self as wire, Any, JawRead, JawWrite, MainSequenceMessage as Main},
    peer::{
        IncomingDecodeContext, IncomingMirrorContext, N2IncomingAppExt, N2IncomingComponent,
        N2OutboundFrame, N2OutboundQueue, N2Ownership, N2Route, N2SessionPhase, N2SessionRoster,
        N2SessionRoutes, N2SessionStatus, UpstreamEncodeContext,
    },
};

#[derive(Component, Clone, Debug)]
pub struct N2RpcEndpoint(pub wire::RPCEndpointComponent);

impl N2Component for N2RpcEndpoint {
    const TYPE: ComponentTypeKey =
        ComponentTypeKey::new(wire::EXTENSION_CORE, wire::CORE_COMP_RPC_ENDPOINT);

    fn encode(&self, _: &World, output: &mut Vec<u8>) -> Result<()> {
        Ok(self.0.jaw_write(output)?)
    }
}

impl N2IncomingComponent for N2RpcEndpoint {
    type Component = Self;
    const TYPE: ComponentTypeKey = <Self as N2Component>::TYPE;

    fn decode(reader: &mut Cursor<&[u8]>, _: &IncomingDecodeContext<'_>) -> Result<Self> {
        Ok(Self(wire::RPCEndpointComponent::jaw_read(reader)?))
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

#[derive(Component)]
#[require(NoN2Publish)]
pub struct N2RpcCall {
    endpoint: N2Entity,
    arguments: Vec<Any>,
}

impl N2RpcCall {
    pub fn new(endpoint: N2Entity, arguments: Vec<Any>) -> Self {
        Self {
            endpoint,
            arguments,
        }
    }
}

pub trait N2RpcCommandsExt {
    /// Spawn an observed call. A terminal event is delivered before automatic despawn.
    fn n2_call<M>(
        &mut self,
        endpoint: N2Entity,
        arguments: Vec<Any>,
        observer: impl IntoEntityObserver<M>,
    ) -> Entity;

    /// Send a stream or terminal result to the invocation entity.
    fn n2_respond(&mut self, invocation: Entity, result: N2RpcResult);
}

impl N2RpcCommandsExt for Commands<'_, '_> {
    fn n2_call<M>(
        &mut self,
        endpoint: N2Entity,
        arguments: Vec<Any>,
        observer: impl IntoEntityObserver<M>,
    ) -> Entity {
        self.spawn(N2RpcCall::new(endpoint, arguments))
            .observe(observer)
            .id()
    }

    fn n2_respond(&mut self, invocation: Entity, result: N2RpcResult) {
        self.trigger(N2RpcRespond {
            entity: invocation,
            result,
        });
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum N2RpcResult {
    Stream(Any),
    Complete(Any),
    Error(wire::RPCError),
}

/// Despawning a pending call sends an advisory cancellation.
#[derive(EntityEvent)]
pub struct N2RpcCallEvent {
    pub entity: Entity,
    pub result: N2RpcResult,
}

#[derive(EntityEvent)]
pub struct N2RpcInvoke {
    pub entity: Entity,
    pub invocation: Entity,
    pub source: u32,
    pub arguments: Vec<Any>,
}

#[derive(EntityEvent)]
pub struct N2RpcCancelled {
    pub entity: Entity,
}

#[derive(EntityEvent)]
pub struct N2RpcRespond {
    pub entity: Entity,
    pub result: N2RpcResult,
}

#[derive(Resource, Clone, Debug)]
pub struct N2RpcSettings {
    pub max_outgoing: usize,
    pub max_incoming: usize,
    /// Maximum encoded size of an invoke or reply, including its envelope.
    pub max_record_bytes: usize,
    pub max_stream_results_per_frame: usize,
    pub call_timeout: Duration,
}

impl Default for N2RpcSettings {
    fn default() -> Self {
        Self {
            max_outgoing: 256,
            max_incoming: 256,
            max_record_bytes: 1024 * 1024,
            max_stream_results_per_frame: 32,
            call_timeout: Duration::from_secs(30),
        }
    }
}

struct Call {
    entity: Entity,
    peer: u32,
    started: Instant,
    streamed: usize,
}

#[derive(Component)]
struct Invocation {
    source: u32,
    id: u32,
    cancelled: bool,
    streamed: usize,
}

#[derive(Resource, Default)]
struct RpcState {
    next_id: u32,
    calls: HashMap<u32, Call>,
    invocations: HashMap<(u32, u32), Entity>,
}

pub(crate) fn install(app: &mut App) {
    app.init_resource::<N2RpcSettings>()
        .init_resource::<RpcState>()
        .register_n2_component::<N2RpcEndpoint>()
        .register_n2_incoming_component::<N2RpcEndpoint>();
}

fn route(world: &World, local: u32, destination: u32, ingress: Option<Entity>) -> N2Route {
    world.resource::<N2SessionRoutes>().resolve(
        local,
        destination,
        ingress,
        world.resource::<N2SessionRoster>(),
    )
}

fn owner(world: &World, endpoint: N2Entity) -> Option<u32> {
    world
        .resource::<N2Ownership>()
        .current_owner(endpoint.allocator(), world.resource::<N2SessionRoster>())
}

fn send(world: &mut World, edge: Entity, bytes: Vec<u8>) {
    world
        .resource_mut::<N2OutboundQueue>()
        .push(N2OutboundFrame::direct(edge, bytes));
}

fn encoded(world: &World, record: &Main) -> Option<Vec<u8>> {
    let mut bytes = LimitedRecord {
        bytes: Vec::new(),
        limit: world.resource::<N2RpcSettings>().max_record_bytes,
    };
    record.jaw_write(&mut bytes).ok()?;
    Some(bytes.bytes)
}

struct LimitedRecord {
    bytes: Vec<u8>,
    limit: usize,
}

impl std::io::Write for LimitedRecord {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.len() > self.limit.saturating_sub(self.bytes.len()) {
            return Err(std::io::Error::other("RPC record exceeds the size limit"));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn error(code: u16, message: &str) -> N2RpcResult {
    N2RpcResult::Error(wire::RPCError {
        code,
        message: wire::ErrorString(message.as_bytes().to_vec()),
    })
}

fn unavailable(message: &str) -> N2RpcResult {
    error(wire::RPC_ERROR_TARGET_UNAVAILABLE, message)
}

fn finish(world: &mut World, entity: Entity, result: N2RpcResult) {
    if world.entities().contains(entity) {
        world.trigger(N2RpcCallEvent { entity, result });
        world.despawn(entity);
    }
}

fn reply(world: &mut World, local: u32, destination: u32, id: u32, result: N2RpcResult) -> bool {
    if id == 0 {
        return true;
    }
    let content = match result {
        N2RpcResult::Stream(result) => {
            wire::RPCReplyContent::StreamResult(wire::RPCStreamResult { result })
        }
        N2RpcResult::Complete(result) => {
            wire::RPCReplyContent::Complete(wire::RPCComplete { result })
        }
        N2RpcResult::Error(error) => wire::RPCReplyContent::Error(error),
    };
    let message = wire::RPCReply {
        source: wire::NodeID { id: local },
        destination: wire::NodeID { id: destination },
        invocation_id: id,
        content,
    };
    let record = Main::RPCReply(message);
    let Some(bytes) = encoded(world, &record) else {
        return false;
    };
    match route(world, local, destination, None) {
        N2Route::Local => {
            let Main::RPCReply(message) = record else {
                unreachable!()
            };
            receive_reply(world, message);
        }
        N2Route::Edge(edge) => send(world, edge, bytes),
        N2Route::Unavailable => return false,
    }
    true
}

fn receive_reply(world: &mut World, message: wire::RPCReply) {
    let terminal = !matches!(message.content, wire::RPCReplyContent::StreamResult(_));
    let limit = world
        .resource::<N2RpcSettings>()
        .max_stream_results_per_frame;
    let id = message.invocation_id;
    let source = message.source.id;
    let mut state = world.resource_mut::<RpcState>();
    let Some(call) = state.calls.get_mut(&id) else {
        return;
    };
    let successor_error = source == 0
        && matches!(&message.content,
        wire::RPCReplyContent::Error(error) if error.code == wire::RPC_ERROR_TARGET_UNAVAILABLE);
    if call.peer != source && !successor_error {
        return;
    }
    let entity = call.entity;
    if terminal {
        state.calls.remove(&id);
    } else {
        if call.streamed >= limit {
            return;
        }
        call.streamed += 1;
    }
    let result = match message.content {
        wire::RPCReplyContent::Complete(value) => N2RpcResult::Complete(value.result),
        wire::RPCReplyContent::StreamResult(value) => N2RpcResult::Stream(value.result),
        wire::RPCReplyContent::Error(error) => N2RpcResult::Error(error),
    };
    if terminal {
        finish(world, entity, result);
    } else if world.entities().contains(entity) {
        world.trigger(N2RpcCallEvent { entity, result });
    }
}

fn dispatch(world: &mut World, local: u32, message: wire::RPCInvoke) {
    let key = (message.source.id, message.invocation_id);
    if key.1 != 0 && world.resource::<RpcState>().invocations.contains_key(&key) {
        return;
    }
    let endpoint_id = N2Entity::from_bits(message.endpoint.id);
    let endpoint = world
        .resource::<N2Entities>()
        .resolve(endpoint_id.to_bits())
        .filter(|&entity| {
            owner(world, endpoint_id) == Some(local)
                && world.get::<N2RpcEndpoint>(entity).is_some()
                && world
                    .event_key::<N2RpcInvoke>()
                    .and_then(|event| world.observers().try_get_observers(event))
                    .and_then(|observers| observers.entity_observers().get(&entity))
                    .is_some_and(|observers| !observers.is_empty())
        });
    let Some(entity) = endpoint.filter(|_| {
        world.resource::<RpcState>().invocations.len()
            < world.resource::<N2RpcSettings>().max_incoming
    }) else {
        reply(
            world,
            local,
            key.0,
            key.1,
            unavailable("RPC endpoint unavailable"),
        );
        return;
    };
    let invocation = world
        .spawn((
            NoN2Publish,
            Invocation {
                source: key.0,
                id: key.1,
                cancelled: false,
                streamed: 0,
            },
        ))
        .observe(|event: On<N2RpcRespond>, mut commands: Commands| {
            let entity = event.entity;
            let result = event.result.clone();
            commands.queue(move |world: &mut World| respond(world, entity, result));
        })
        .id();
    if key.1 != 0 {
        world
            .resource_mut::<RpcState>()
            .invocations
            .insert(key, invocation);
    }
    world.trigger(N2RpcInvoke {
        entity,
        invocation,
        source: key.0,
        arguments: message.args.0,
    });
    if key.1 == 0 {
        world.despawn(invocation);
    }
}

fn respond(world: &mut World, entity: Entity, result: N2RpcResult) {
    let Some(local) = world.resource::<N2SessionStatus>().local_node else {
        return;
    };
    let limit = world
        .resource::<N2RpcSettings>()
        .max_stream_results_per_frame;
    let Some(mut invocation) = world.get_mut::<Invocation>(entity) else {
        return;
    };
    let terminal = !matches!(result, N2RpcResult::Stream(_));
    if !terminal {
        if invocation.streamed >= limit {
            return;
        }
        invocation.streamed += 1;
    }
    let (source, id) = (invocation.source, invocation.id);
    if terminal {
        world
            .resource_mut::<RpcState>()
            .invocations
            .remove(&(source, id));
        world.despawn(entity);
    }
    if !reply(world, local, source, id, result) && terminal {
        reply(
            world,
            local,
            source,
            id,
            error(
                wire::RPC_ERROR_OUTCOME_UNKNOWN,
                "RPC reply could not be sent",
            ),
        );
    }
}

fn cancel(world: &mut World, source: u32, id: u32) {
    let Some(&entity) = world.resource::<RpcState>().invocations.get(&(source, id)) else {
        return;
    };
    if let Some(mut invocation) = world.get_mut::<Invocation>(entity) {
        if !invocation.cancelled {
            invocation.cancelled = true;
            world.trigger(N2RpcCancelled { entity });
        }
    }
}

pub(crate) fn reject_oversized(world: &mut World, ingress: Entity, bytes: &[u8]) -> Result<bool> {
    use wire::MainSequenceMessageDiscriminant as Tag;
    let Some(tag) = bytes.first().copied() else {
        return Ok(false);
    };
    if ![
        Tag::RPCInvoke as u8,
        Tag::RPCReply as u8,
        Tag::RPCCancel as u8,
    ]
    .contains(&tag)
        || !world
            .get_resource::<N2RpcSettings>()
            .is_some_and(|settings| bytes.len() > settings.max_record_bytes)
    {
        return Ok(false);
    }
    if tag == Tag::RPCInvoke as u8 {
        let mut reader = Cursor::new(&bytes[1..]);
        let source = wire::NodeID::jaw_read(&mut reader)?.id;
        let destination = wire::NodeID::jaw_read(&mut reader)?.id;
        let invocation_id = u32::jaw_read(&mut reader)?;
        let status = world.resource::<N2SessionStatus>();
        if status.phase == N2SessionPhase::Live
            && status.local_node == Some(destination)
            && route(world, destination, source, None) == N2Route::Edge(ingress)
        {
            reply(
                world,
                destination,
                source,
                invocation_id,
                unavailable("RPC request exceeds size limit"),
            );
        }
    }
    Ok(true)
}

pub(crate) fn receive(world: &mut World, ingress: Entity, bytes: Vec<u8>, message: Main) {
    let status = *world.resource::<N2SessionStatus>();
    let Some(local) = status
        .local_node
        .filter(|_| status.phase == N2SessionPhase::Live)
    else {
        return;
    };
    let (source, destination) = match &message {
        Main::RPCInvoke(value) => (value.source.id, value.destination.id),
        Main::RPCReply(value) => (value.source.id, value.destination.id),
        Main::RPCCancel(value) => (value.source.id, value.destination.id),
        _ => return,
    };
    if route(world, local, source, None) != N2Route::Edge(ingress) {
        bevy::log::debug!("Ignoring RPC from node {source} on an unexpected edge");
        return;
    }
    match route(world, local, destination, Some(ingress)) {
        N2Route::Edge(edge) => send(world, edge, bytes),
        N2Route::Local => match message {
            Main::RPCInvoke(value) => dispatch(world, local, value),
            Main::RPCReply(value) => receive_reply(world, value),
            Main::RPCCancel(value) => cancel(world, source, value.invocation_id),
            _ => unreachable!(),
        },
        N2Route::Unavailable => {
            if let Main::RPCInvoke(value) = message {
                let endpoint = N2Entity::from_bits(value.endpoint.id);
                if local == 0 && owner(world, endpoint) == Some(local) {
                    reply(
                        world,
                        local,
                        source,
                        value.invocation_id,
                        unavailable("RPC endpoint owner changed"),
                    );
                    return;
                }
            }
            bevy::log::debug!("No RPC route from node {source} to node {destination}");
        }
    }
}

fn send_cancel(world: &mut World, local: u32, destination: u32, id: u32) {
    match route(world, local, destination, None) {
        N2Route::Local => cancel(world, local, id),
        N2Route::Edge(edge) => {
            let record = Main::RPCCancel(wire::RPCCancel {
                source: wire::NodeID { id: local },
                destination: wire::NodeID { id: destination },
                invocation_id: id,
            });
            if let Some(bytes) = encoded(world, &record) {
                send(world, edge, bytes);
            }
        }
        N2Route::Unavailable => {}
    }
}

pub(crate) fn maintain(world: &mut World) {
    let status = *world.resource::<N2SessionStatus>();
    let local = status
        .local_node
        .filter(|_| status.phase == N2SessionPhase::Live);
    let settings = world.resource::<N2RpcSettings>().clone();
    let now = Instant::now();
    let ended: Vec<_> = world
        .resource::<RpcState>()
        .calls
        .iter()
        .filter_map(|(&id, call)| {
            let missing = !world.entities().contains(call.entity);
            let reachable = local
                .is_some_and(|local| route(world, local, call.peer, None) != N2Route::Unavailable);
            (missing || !reachable || now.duration_since(call.started) >= settings.call_timeout)
                .then_some((id, missing, reachable))
        })
        .collect();
    for (id, missing, reachable) in ended {
        let call = world.resource_mut::<RpcState>().calls.remove(&id).unwrap();
        if let Some(local) = local.filter(|_| reachable) {
            send_cancel(world, local, call.peer, id);
        }
        if !missing {
            finish(
                world,
                call.entity,
                error(
                    wire::RPC_ERROR_OUTCOME_UNKNOWN,
                    "RPC route lost or call timed out",
                ),
            );
        }
    }
    let abandoned: Vec<_> = world
        .resource::<RpcState>()
        .invocations
        .iter()
        .filter_map(|(&(source, id), &entity)| {
            (!world.entities().contains(entity)
                || local
                    .is_none_or(|local| route(world, local, source, None) == N2Route::Unavailable))
            .then_some((source, id, entity))
        })
        .collect();
    for (source, id, entity) in abandoned {
        cancel(world, source, id);
        world
            .resource_mut::<RpcState>()
            .invocations
            .remove(&(source, id));
        world.despawn(entity);
    }
    let pending: Vec<_> = world
        .query::<(Entity, &N2RpcCall)>()
        .iter(world)
        .map(|(entity, _)| entity)
        .collect();
    for entity in pending {
        let Ok(mut call_entity) = world.get_entity_mut(entity) else {
            continue;
        };
        let Some(call) = call_entity.take::<N2RpcCall>() else {
            continue;
        };
        let Some((local, destination)) = local.zip(owner(world, call.endpoint)) else {
            finish(
                world,
                entity,
                unavailable("RPC session or endpoint owner unavailable"),
            );
            continue;
        };
        let next_hop = route(world, local, destination, None);
        let id = {
            let mut state = world.resource_mut::<RpcState>();
            if next_hop == N2Route::Unavailable
                || state.calls.len() >= settings.max_outgoing
                || state.next_id == u32::MAX
            {
                finish(
                    world,
                    entity,
                    unavailable("RPC route or call capacity unavailable"),
                );
                continue;
            }
            state.next_id += 1;
            state.next_id
        };
        let message = Main::RPCInvoke(wire::RPCInvoke {
            source: wire::NodeID { id: local },
            destination: wire::NodeID { id: destination },
            invocation_id: id,
            endpoint: call.endpoint.to_wire(),
            args: wire::RPCArgumentList(call.arguments),
        });
        let Some(bytes) = encoded(world, &message) else {
            finish(world, entity, unavailable("RPC request exceeds size limit"));
            continue;
        };
        world.resource_mut::<RpcState>().calls.insert(
            id,
            Call {
                entity,
                peer: destination,
                started: now,
                streamed: 0,
            },
        );
        match next_hop {
            N2Route::Local => {
                let Main::RPCInvoke(message) = message else {
                    unreachable!()
                };
                dispatch(world, local, message);
            }
            N2Route::Edge(edge) => send(world, edge, bytes),
            N2Route::Unavailable => unreachable!(),
        }
    }
}

pub(crate) fn reset_stream_limits(world: &mut World) {
    world.resource_scope(|world, mut state: Mut<RpcState>| {
        for call in state.calls.values_mut() {
            call.streamed = 0;
        }
        for entity in state.invocations.values() {
            if let Some(mut invocation) = world.get_mut::<Invocation>(*entity) {
                invocation.streamed = 0;
            }
        }
    });
}
