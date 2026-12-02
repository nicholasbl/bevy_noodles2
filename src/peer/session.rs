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

pub(crate) fn encode_limited(record: &impl JawWrite, limit: usize) -> std::io::Result<Vec<u8>> {
    struct LimitedRecord {
        bytes: Vec<u8>,
        limit: usize,
    }

    impl std::io::Write for LimitedRecord {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if bytes.len() > self.limit.saturating_sub(self.bytes.len()) {
                return Err(std::io::Error::other("record exceeds the size limit"));
            }
            self.bytes.extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let mut output = LimitedRecord {
        bytes: Vec::new(),
        limit,
    };
    record.jaw_write(&mut output)?;
    Ok(output.bytes)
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

fn send_snapshot(world: &mut World, edge: Entity) -> Result<()> {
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

fn handle_peer_joined(
    world: &mut World,
    ingress: Option<Entity>,
    joined: generated::PeerJoined,
) -> Result<()> {
    let record = local_peer(joined.peer);
    if record.node == generated::LOCAL_ALLOCATOR || record.parent == generated::LOCAL_ALLOCATOR {
        return Err("reserved allocator cannot be used as a NodeID".into());
    }
    let uuid = record.uuid;
    let local = world.resource::<N2SessionStatus>().local_node;
    let is_local = uuid == world.resource::<N2PeerIdentity>().uuid;
    let return_edge = world
        .resource_mut::<N2SessionRoutes>()
        .pending_joins
        .remove(&uuid);
    if let Some(edge) = return_edge {
        world
            .resource_mut::<N2SessionRoutes>()
            .descendants
            .insert(record.node, edge);
    }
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
    let bytes = encode_main(&generated::MainSequenceMessage::PeerJoined(
        generated::PeerJoined {
            peer: wire_peer(&record),
        },
    ))?;
    world
        .resource_mut::<N2OutboundQueue>()
        .push(N2OutboundFrame {
            bytes,
            target_edge: None,
            exclude_edge: ingress,
        });
    if local == Some(record.parent) {
        if let Some(edge) = return_edge {
            send_snapshot(world, edge)?;
        }
    }
    Ok(())
}

fn handle_join_request(
    world: &mut World,
    edge: Entity,
    request: generated::JoinRequest,
) -> Result<()> {
    let uuid = local_uuid(request.uuid);
    world
        .resource_mut::<N2SessionRoutes>()
        .pending_joins
        .insert(uuid, edge);
    if world.resource::<N2SessionStatus>().local_node != Some(0) {
        let parent = world
            .resource::<N2SessionRoutes>()
            .parent_edge()
            .context("cannot route JoinRequest without a parent edge")?;
        let bytes = encode_main(&generated::MainSequenceMessage::JoinRequest(request))?;
        world
            .resource_mut::<N2OutboundQueue>()
            .push(N2OutboundFrame::direct(parent, bytes));
        return Ok(());
    }
    let offered = request.capabilities.0.iter().map(|extension| extension.id);
    if !world
        .resource::<crate::extension::N2ExtensionRegistry>()
        .supports_all(offered)
    {
        let rejected = generated::MainSequenceMessage::JoinRejected(generated::JoinRejected {
            uuid: request.uuid,
            reason: generated::JoinRejectionReason(
                b"joining peer does not support the complete session extension set".to_vec(),
            ),
        });
        world
            .resource_mut::<N2OutboundQueue>()
            .push(N2OutboundFrame::direct(edge, encode_main(&rejected)?));
        world
            .resource_mut::<N2SessionRoutes>()
            .pending_joins
            .remove(&uuid);
        return Ok(());
    }
    let node = world.resource_mut::<N2SessionRoster>().allocate_node()?;
    let record = N2PeerRecord {
        uuid,
        node,
        parent: request.parent_node.id,
        name: String::from_utf8_lossy(&request.name.0).into_owned(),
        connected: true,
    };
    handle_peer_joined(
        world,
        None,
        generated::PeerJoined {
            peer: wire_peer(&record),
        },
    )
}

fn apply_disconnected(world: &mut World, nodes: &[u32]) {
    world.resource_mut::<N2SessionRoster>().disconnect(nodes);
    world.resource_mut::<N2SessionRoutes>().remove_nodes(nodes);
}

pub(crate) fn transport_edge_closed(world: &mut World, edge: Entity, parent: bool) -> Result<()> {
    if parent {
        let mut routes = world.resource_mut::<N2SessionRoutes>();
        routes.parent_edge = None;
        routes.session_ended = true;
        routes.descendants.clear();
        routes.pending_joins.clear();
        *world.resource_mut::<N2SessionStatus>() = N2SessionStatus::default();
        return Ok(());
    }
    let disconnected = world.resource_mut::<N2SessionRoutes>().nodes_behind(edge);
    if disconnected.is_empty() {
        return Ok(());
    }
    let local = world
        .resource::<N2SessionStatus>()
        .local_node
        .context("cannot report a child disconnect outside a session")?;
    if local == 0 {
        apply_disconnected(world, &disconnected);
        let message =
            generated::MainSequenceMessage::PeersDisconnected(generated::PeersDisconnected {
                disconnected: generated::NodeIDList(
                    disconnected
                        .iter()
                        .map(|id| generated::NodeID { id: *id })
                        .collect(),
                ),
            });
        world
            .resource_mut::<N2OutboundQueue>()
            .push(N2OutboundFrame::broadcast(encode_main(&message)?));
    } else if let Some(parent_edge) = world.resource::<N2SessionRoutes>().parent_edge() {
        let message =
            generated::MainSequenceMessage::PeerDisconnectNotice(generated::PeerDisconnectNotice {
                reporter: generated::NodeID { id: local },
                disconnected: generated::NodeIDList(
                    disconnected
                        .iter()
                        .map(|id| generated::NodeID { id: *id })
                        .collect(),
                ),
            });
        world
            .resource_mut::<N2OutboundQueue>()
            .push(N2OutboundFrame::direct(parent_edge, encode_main(&message)?));
    }
    Ok(())
}

fn process_inbound(world: &mut World) -> Result<()> {
    if world.contains_resource::<crate::rpc::N2RpcSettings>() {
        crate::rpc::reset_stream_limits(world);
    }
    let frames = std::mem::take(&mut world.resource_mut::<N2InboundQueue>().0);
    let mut rejected = HashSet::<Entity>::default();
    for frame in frames {
        let edge = frame.edge;
        if rejected.contains(&edge) {
            continue;
        }
        if let Err(error) = apply_main_frame(world, frame) {
            rejected.insert(edge);
            crate::peer_transport::reject_edge(world, edge, error.to_string())?;
        }
    }
    Ok(())
}

fn apply_main_frame(world: &mut World, frame: N2InboundFrame) -> Result<()> {
    if crate::event::drop_inbound(world, &frame.bytes)
        || crate::rpc::reject_oversized(world, frame.edge, &frame.bytes)?
    {
        return Ok(());
    }
    let mut cursor = Cursor::new(frame.bytes.as_slice());
    let message = generated::MainSequenceMessage::jaw_read(&mut cursor)?;
    if cursor.position() != frame.bytes.len() as u64 {
        return Err("trailing main-sequence bytes".into());
    }
    match message {
        generated::MainSequenceMessage::JoinRequest(request) => {
            handle_join_request(world, frame.edge, request)?
        }
        generated::MainSequenceMessage::PeerJoined(joined) => {
            handle_peer_joined(world, Some(frame.edge), joined)?;
        }
        generated::MainSequenceMessage::JoinRejected(rejected) => {
            let uuid = local_uuid(rejected.uuid);
            if uuid == world.resource::<N2PeerIdentity>().uuid {
                world.resource_mut::<N2SessionRoutes>().session_ended = true;
                *world.resource_mut::<N2SessionStatus>() = N2SessionStatus::default();
            } else if let Some(edge) = world
                .resource_mut::<N2SessionRoutes>()
                .pending_joins
                .remove(&uuid)
            {
                world
                    .resource_mut::<N2OutboundQueue>()
                    .push(N2OutboundFrame::direct(edge, frame.bytes));
            }
        }
        generated::MainSequenceMessage::PeerDisconnectNotice(notice) => {
            let nodes: Vec<_> = notice.disconnected.0.iter().map(|node| node.id).collect();
            if world.resource::<N2SessionStatus>().local_node == Some(0) {
                apply_disconnected(world, &nodes);
                let message = generated::MainSequenceMessage::PeersDisconnected(
                    generated::PeersDisconnected {
                        disconnected: notice.disconnected,
                    },
                );
                world
                    .resource_mut::<N2OutboundQueue>()
                    .push(N2OutboundFrame::broadcast(encode_main(&message)?));
            } else if let Some(parent) = world.resource::<N2SessionRoutes>().parent_edge() {
                world
                    .resource_mut::<N2OutboundQueue>()
                    .push(N2OutboundFrame::direct(parent, frame.bytes));
            }
        }
        generated::MainSequenceMessage::PeersDisconnected(disconnected) => {
            let nodes: Vec<_> = disconnected
                .disconnected
                .0
                .iter()
                .map(|node| node.id)
                .collect();
            apply_disconnected(world, &nodes);
            world
                .resource_mut::<N2OutboundQueue>()
                .push(N2OutboundFrame {
                    bytes: frame.bytes,
                    target_edge: None,
                    exclude_edge: Some(frame.edge),
                });
        }
        generated::MainSequenceMessage::SnapshotBegin(begin) => {
            if begin.peers.0.iter().any(|peer| {
                peer.node.id == generated::LOCAL_ALLOCATOR
                    || peer.parent.id == generated::LOCAL_ALLOCATOR
            }) {
                return Err("snapshot uses reserved allocator as a NodeID".into());
            }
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
            let connected = world
                .resource::<N2SessionRoster>()
                .is_connected(batch.origin.id);
            if !connected {
                return Ok(());
            }
            apply_content(world, Some(batch.origin.id), &batch.content.0)?;
            world
                .resource_mut::<N2OutboundQueue>()
                .push(N2OutboundFrame {
                    bytes: frame.bytes,
                    target_edge: None,
                    exclude_edge: Some(frame.edge),
                });
        }
        message @ (generated::MainSequenceMessage::RPCInvoke(_)
        | generated::MainSequenceMessage::RPCReply(_)
        | generated::MainSequenceMessage::RPCCancel(_)) => {
            if world.contains_resource::<crate::rpc::N2RpcSettings>() {
                crate::rpc::receive(world, frame.edge, frame.bytes, message);
            }
        }
        generated::MainSequenceMessage::EventMessage(message) => {
            crate::event::receive(world, frame.edge, frame.bytes, message);
        }
    }
    Ok(())
}

fn initialize_session(world: &mut World) {
    if world.resource::<N2SessionRoutes>().session_ended {
        return;
    }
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
            let mut clock = world.resource_mut::<N2SessionClock>();
            clock.started = Instant::now();
            clock.session_entity = Some(session_entity);
        }
        N2SessionRole::Join { .. } => {
            world.resource_mut::<N2SessionStatus>().phase = N2SessionPhase::Joining;
        }
    }
}

fn update_session_time(world: &mut World) {
    let status = *world.resource::<N2SessionStatus>();
    if status.local_node != Some(0) {
        if status.phase != N2SessionPhase::Live {
            world.resource_mut::<N2SessionClock>().reset_remote();
            return;
        }
        let sample = world
            .resource::<N2Entities>()
            .resolve(0)
            .and_then(|entity| world.get::<crate::core::N2SessionTime>(entity))
            .map(|time| time.0);
        if let Some(sample) = sample {
            world.resource_mut::<N2SessionClock>().observe(sample);
        }
        return;
    }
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
            .init_resource::<N2SessionRoutes>()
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
                (
                    initialize_session,
                    process_inbound,
                    update_session_time,
                    maintain_rpc,
                )
                    .chain()
                    .in_set(N2PeerSet::Apply),
            );
    }
}

fn maintain_rpc(world: &mut World) {
    if world.contains_resource::<crate::rpc::N2RpcSettings>() {
        crate::rpc::maintain(world);
    }
}
