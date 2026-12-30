fn pump_transport(world: &mut World) -> Result<()> {
    launch_parent_if_changed(world)?;
    for _ in 0..MAX_MESSAGES_PER_FRAME {
        let event = match world.resource::<TransportBridge>().events.try_recv() {
            Ok(event) => event,
            Err(_) => break,
        };
        if matches!(&event, TransportEvent::ListenersFailed(_)) {
            world.resource_mut::<TransportBridge>().discovery = None;
        }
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
                if reply.try_send(result).is_ok() && accepted {
                    let entity = world
                        .spawn(TransportEdge {
                            id,
                            introduced_at: Instant::now(),
                            parent: false,
                            tx,
                            rx,
                            oob_ready: false,
                            oob: None,
                            oob_connector: None,
                            oob_lost_at: Some(Instant::now()),
                            next_oob_retry: None,
                            oob_reconnecting: false,
                            closing: false,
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
            TransportEvent::ParentEdge {
                id,
                tx,
                rx,
                oob,
                connector,
            } => {
                if world.resource::<TransportBridge>().parent_id != Some(id) {
                    continue;
                }
                let entity = world
                    .spawn(TransportEdge {
                        id,
                        introduced_at: Instant::now(),
                        parent: true,
                        tx,
                        rx,
                        oob_ready: true,
                        oob: Some(oob),
                        oob_connector: Some(connector),
                        oob_lost_at: None,
                        next_oob_retry: None,
                        oob_reconnecting: false,
                        closing: false,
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
                world
                    .resource_mut::<crate::peer::N2SessionRoutes>()
                    .set_parent_edge(entity);
                world.resource_mut::<N2TransportStatus>().connected_edges += 1;
            }
            TransportEvent::OobReady(id, link) => {
                if let Some(entity) = world
                    .resource::<TransportBridge>()
                    .edge_by_id
                    .get(&id)
                    .copied()
                {
                    if world
                        .get::<TransportEdge>(entity)
                        .is_some_and(|edge| edge.oob.is_some())
                    {
                        clear_edge_fetches(world, entity);
                    }
                    if let Some(mut edge) = world.get_mut::<TransportEdge>(entity) {
                        edge.oob_ready = true;
                        edge.oob = Some(link);
                        edge.oob_lost_at = None;
                        edge.next_oob_retry = None;
                        edge.oob_reconnecting = false;
                    }
                }
            }
            TransportEvent::OobReconnectFailed(id, error) => {
                if let Some(entity) = world
                    .resource::<TransportBridge>()
                    .edge_by_id
                    .get(&id)
                    .copied()
                {
                    let retry =
                        Instant::now() + world.resource::<N2OobSettings>().reconnect_interval;
                    if let Some(mut edge) = world.get_mut::<TransportEdge>(entity) {
                        edge.oob_reconnecting = false;
                        edge.next_oob_retry = Some(retry);
                    }
                    record_edge_error(world, entity, format!("OOB reconnect failed: {error}"));
                }
            }
            TransportEvent::Closed(id) => {
                let entity = world
                    .resource::<TransportBridge>()
                    .edge_by_id
                    .get(&id)
                    .copied();
                if let Some(mut edge) =
                    entity.and_then(|entity| world.get_mut::<TransportEdge>(entity))
                {
                    edge.closing = true;
                }
            }
            TransportEvent::DiscoveryReady(endpoints) => {
                if let Some(discovery) = &mut world.resource_mut::<TransportBridge>().discovery {
                    discovery.endpoints = endpoints;
                }
            }
            TransportEvent::ListenersFailed(error) | TransportEvent::Failed(error) => {
                bevy::log::warn!("NOODLES2 transport: {error}");
                world.resource_mut::<N2TransportStatus>().last_error = Some(error);
            }
        }
    }

    update_listener_discovery(world);
    let entities: Vec<Entity> = world
        .query_filtered::<Entity, bevy::ecs::query::With<TransportEdge>>()
        .iter(world)
        .collect();
    for entity in entities {
        let Some(edge) = world.get::<TransportEdge>(entity) else {
            continue;
        };
        let joining = if edge.parent {
            world.resource::<N2SessionStatus>().phase != crate::peer::N2SessionPhase::Live
        } else {
            !edge.live
        };
        if joining && edge.introduced_at.elapsed() >= world.resource::<N2TransportTimeouts>().join {
            record_edge_error(world, entity, "join/snapshot timed out".into());
            close_transport_edge(world, entity)?;
            continue;
        }
        if (edge.closing || edge.rx.is_closed()) && edge.rx.is_empty() {
            close_transport_edge(world, entity)?;
            continue;
        }
        if let Err(error) = pump_edge(world, entity) {
            record_edge_error(world, entity, error.to_string());
            close_transport_edge(world, entity)?;
        }
    }

    maintain_oob_links(world)?;
    flush_main_outbound(world)?;
    update_transport_status(world);
    Ok(())
}

fn update_listener_discovery(world: &mut World) {
    if world.resource::<TransportBridge>().discovery.is_none() {
        return;
    }
    world.resource_scope(|world, mut bridge: bevy::prelude::Mut<TransportBridge>| {
        let discovery = bridge.discovery.as_mut().expect("discovery is configured");
        if world.resource::<N2SessionStatus>().phase != N2SessionPhase::Live {
            discovery.advertisement = None;
            discovery.attempted = false;
            return;
        }
        if !discovery.endpoints.is_empty() && !discovery.attempted {
            discovery.attempted = true;
            let identity = world.resource::<N2PeerIdentity>();
            match Advertisement::register(&discovery.endpoints, &discovery.settings, &identity.name)
            {
                Ok(advertisement) => discovery.advertisement = Some(advertisement),
                Err(error) => bevy::log::warn!("NOODLES2 mDNS registration failed: {error}"),
            }
        }
        if let Some(advertisement) = &discovery.advertisement {
            advertisement.log_events();
        }
    });
}

fn pump_edge(world: &mut World, entity: Entity) -> Result<()> {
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
            OobIncoming::Request(request) => {
                handle_oob_request(world, entity, request)?;
            }
            OobIncoming::Fetched(success, bytes) => {
                let content = success.content.clone();
                let key = OOBContentKey::from(&content);
                let request_id = success.request_id;
                let destination = success.destination.id;
                if Some(destination) == world.resource::<N2SessionStatus>().local_node {
                    let expected = world
                        .resource::<OobFetchRegistry>()
                        .outstanding
                        .get(&key)
                        .copied();
                    if expected != Some((entity, request_id)) {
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
                } else {
                    verify_oob_bytes(&content, &bytes)?;
                    if let Err(error) = forward_oob(
                        world,
                        entity,
                        destination,
                        OobOutgoing::Success(success, bytes),
                    ) {
                        world.resource_mut::<N2TransportStatus>().last_error =
                            Some(error.to_string());
                    }
                }
            }
            OobIncoming::Failed(failure) => {
                let destination = failure.destination.id;
                if Some(destination) == world.resource::<N2SessionStatus>().local_node {
                    let key = OOBContentKey::from(&failure.content);
                    let expected = world
                        .resource::<OobFetchRegistry>()
                        .outstanding
                        .get(&key)
                        .copied();
                    if expected != Some((entity, failure.request_id)) {
                        failed = Some("unsolicited OOB failure".into());
                    } else {
                        failed = Some(String::from_utf8_lossy(&failure.reason.0).into_owned());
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
                } else {
                    if let Err(error) = forward_oob(
                        world,
                        entity,
                        destination,
                        OobOutgoing::Control(generated::OOBMessage::FetchFailure(failure)),
                    ) {
                        world.resource_mut::<N2TransportStatus>().last_error =
                            Some(error.to_string());
                    }
                }
            }
            OobIncoming::Closed(reason) => {
                mark_oob_unavailable(world, entity, reason);
            }
        }
    }
    if let Some(reason) = failed {
        return Err(format!("required OOB fetch failed: {reason}").into());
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
            queued_at: Instant::now(),
        });
        drive_edge_queue(world, entity)?;
    }
    drive_edge_queue(world, entity)
}

fn flush_main_outbound(world: &mut World) -> Result<()> {
    let frames: Vec<_> = world.resource_mut::<N2OutboundQueue>().drain().collect();
    for frame in frames {
        let targets: Vec<Entity> = world
            .query_filtered::<Entity, bevy::ecs::query::With<TransportEdge>>()
            .iter(world)
            .filter(|entity| frame.target_edge.is_none_or(|target| target == *entity))
            .filter(|entity| frame.exclude_edge != Some(*entity))
            .collect();
        for entity in targets {
            let Some(edge) = world.get::<TransportEdge>(entity) else {
                continue;
            };
            let edge_live = edge.live;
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
                record_edge_error(world, entity, "main send queue full or closed".into());
                close_transport_edge(world, entity)?;
            } else if frame.target_edge == Some(entity) && tag == Some(8) {
                world.get_mut::<TransportEdge>(entity).unwrap().live = true;
            }
        }
    }
    Ok(())
}

fn update_transport_status(world: &mut World) {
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
    let (oob_ready_edges, oob_reconnecting_edges) = world
        .query::<&TransportEdge>()
        .iter(world)
        .fold((0, 0), |(ready, reconnecting), edge| {
            (
                ready + usize::from(edge.oob_ready),
                reconnecting + usize::from(edge.oob_reconnecting),
            )
        });
    let mut status = world.resource_mut::<N2TransportStatus>();
    status.pending_oob_fetches = pending_oob_fetches;
    status.pending_oob_records = pending_oob_records;
    status.fetched_oob_bytes = fetched_oob_bytes;
    status.oob_ready_edges = oob_ready_edges;
    status.oob_reconnecting_edges = oob_reconnecting_edges;
}

fn record_edge_error(world: &mut World, entity: Entity, reason: String) {
    let id = world.get::<TransportEdge>(entity).map(|edge| edge.id);
    let mut status = world.resource_mut::<N2TransportStatus>();
    status.last_error = Some(match id {
        Some(id) => format!("edge {id}: {reason}"),
        None => reason.clone(),
    });
    if let Some(id) = id {
        status.edge_errors.insert(id, reason);
    }
}

pub(crate) fn reject_edge(world: &mut World, entity: Entity, reason: String) -> Result<()> {
    if world.get::<TransportEdge>(entity).is_some() {
        record_edge_error(world, entity, reason);
        close_transport_edge(world, entity)
    } else {
        bevy::log::warn!("NOODLES2 rejected a main record on {entity}: {reason}");
        Ok(())
    }
}

fn clear_edge_fetches(world: &mut World, entity: Entity) {
    if let Some(mut edge) = world.get_mut::<TransportEdge>(entity) {
        edge.outstanding.clear();
    }
    world
        .resource_mut::<OobFetchRegistry>()
        .outstanding
        .retain(|_, (route, _)| *route != entity);
}

fn mark_oob_unavailable(world: &mut World, entity: Entity, reason: String) {
    let now = Instant::now();
    let retry = now + world.resource::<N2OobSettings>().reconnect_interval;
    if let Some(mut edge) = world.get_mut::<TransportEdge>(entity) {
        edge.oob = None;
        edge.oob_ready = false;
        edge.oob_lost_at.get_or_insert(now);
        edge.next_oob_retry = Some(retry);
        edge.oob_reconnecting = false;
    }
    clear_edge_fetches(world, entity);
    record_edge_error(world, entity, reason);
}

fn maintain_oob_links(world: &mut World) -> Result<()> {
    let now = Instant::now();
    let settings = world.resource::<N2OobSettings>().clone();
    let entities: Vec<_> = world
        .query_filtered::<Entity, bevy::ecs::query::With<TransportEdge>>()
        .iter(world)
        .collect();
    for entity in entities {
        let Some(edge) = world.get::<TransportEdge>(entity) else {
            continue;
        };
        if edge.oob_ready {
            continue;
        }
        if edge
            .oob_lost_at
            .is_some_and(|lost| now.duration_since(lost) >= settings.restore_timeout)
        {
            record_edge_error(world, entity, "OOB restoration timed out".into());
            close_transport_edge(world, entity)?;
            continue;
        }
        let should_reconnect = edge.parent
            && edge.oob_connector.is_some()
            && !edge.oob_reconnecting
            && edge.next_oob_retry.is_none_or(|retry| now >= retry);
        if should_reconnect {
            launch_oob_reconnect(world, entity);
        }
    }
    Ok(())
}

fn launch_oob_reconnect(world: &mut World, entity: Entity) {
    let Some((id, connector, lost_at)) = world.get::<TransportEdge>(entity).and_then(|edge| {
        edge.oob_connector
            .clone()
            .zip(edge.oob_lost_at)
            .map(|(connector, lost_at)| (edge.id, connector, lost_at))
    }) else {
        return;
    };
    world
        .get_mut::<TransportEdge>(entity)
        .unwrap()
        .oob_reconnecting = true;
    let events = world.resource::<TransportBridge>().event_tx.clone();
    let remaining = world
        .resource::<N2OobSettings>()
        .restore_timeout
        .saturating_sub(lost_at.elapsed());
    IoTaskPool::get()
        .spawn(async move {
            let reconnect = deadline(remaining, "OOB restoration", connector.connect());
            let result = future::race(reconnect, async {
                events.closed().await;
                Err("transport shut down".into())
            })
            .await;
            let event = match result {
                Ok(link) => TransportEvent::OobReady(id, link),
                Err(error) => TransportEvent::OobReconnectFailed(id, error.to_string()),
            };
            let _ = events.send(event).await;
        })
        .detach();
}

/// End an established parent connection, including any child links. The
/// replicated scene remains available locally. Joining a new session requires
/// a fresh world. Returns false if no parent link has been established.
pub fn disconnect_parent(world: &mut World) -> Result<bool> {
    let parent = world
        .query::<(Entity, &TransportEdge)>()
        .iter(world)
        .find_map(|(entity, edge)| edge.parent.then_some(entity));
    let Some(parent) = parent else {
        return Ok(false);
    };
    close_transport_edge(world, parent)?;
    update_transport_status(world);
    Ok(true)
}

fn close_transport_edge(world: &mut World, entity: Entity) -> Result<()> {
    let Some(parent) = world.get::<TransportEdge>(entity).map(|edge| edge.parent) else {
        return Ok(());
    };
    crate::peer::transport_edge_closed(world, entity, parent)?;
    let mut removed = vec![entity];
    if parent {
        removed.extend(
            world
                .query_filtered::<Entity, bevy::ecs::query::With<TransportEdge>>()
                .iter(world)
                .filter(|candidate| {
                    *candidate != entity
                        && world
                            .get::<TransportEdge>(*candidate)
                            .is_some_and(|edge| !edge.parent)
                }),
        );
    }
    world
        .resource_mut::<OobFetchRegistry>()
        .outstanding
        .retain(|_, (edge, _)| !removed.contains(edge));
    world
        .resource_mut::<TransportBridge>()
        .edge_by_id
        .retain(|_, mapped| !removed.contains(mapped));
    for removed_entity in &removed {
        if let Some(id) = world
            .get::<TransportEdge>(*removed_entity)
            .map(|edge| edge.id)
        {
            world
                .resource_mut::<N2TransportStatus>()
                .edge_errors
                .remove(&id);
        }
        world.despawn(*removed_entity);
    }
    if parent {
        let mut bridge = world.resource_mut::<TransportBridge>();
        bridge.parent_id = None;
        bridge.parent_task = None;
    }
    let mut status = world.resource_mut::<N2TransportStatus>();
    status.connected_edges = status.connected_edges.saturating_sub(removed.len());
    Ok(())
}

fn verify_oob_bytes(content: &generated::OOBContent, bytes: &Bytes) -> Result<()> {
    if bytes.len() as u64 != content.byte_size {
        return Err("OOB payload length does not match its content address".into());
    }
    let digest: [u8; 32] = Sha256::digest(bytes).into();
    if digest != content.sha256.0 {
        return Err("OOB payload SHA-256 does not match its content address".into());
    }
    Ok(())
}

fn forward_oob(
    world: &World,
    ingress: Entity,
    destination: u32,
    outgoing: OobOutgoing,
) -> Result<()> {
    let local = world
        .resource::<N2SessionStatus>()
        .local_node
        .context("cannot route outside a session")?;
    let route = world.resource::<crate::peer::N2SessionRoutes>().resolve(
        local,
        destination,
        Some(ingress),
        world.resource::<crate::peer::N2SessionRoster>(),
    );
    let N2Route::Edge(route) = route else {
        return Err("no OOB route to destination".into());
    };
    let link = world
        .get::<TransportEdge>(route)
        .filter(|edge| edge.oob_ready)
        .and_then(|edge| edge.oob.as_ref())
        .context("OOB route is unavailable")?;
    link.tx.try_send(outgoing)?;
    Ok(())
}

fn handle_oob_request(
    world: &mut World,
    ingress: Entity,
    request: generated::OOBFetchRequest,
) -> Result<()> {
    let local = world
        .resource::<N2SessionStatus>()
        .local_node
        .context("received OOB request outside a session")?;
    let cached = world
        .resource::<OOBAssetResource>()
        .shared()
        .get(&OOBContentKey::from(&request.content))
        .and_then(|entry| entry.value().upgrade());
    if let Some(bytes) = cached {
        let response = generated::OOBFetchSuccess {
            responder: generated::NodeID { id: local },
            destination: request.source,
            request_id: request.request_id,
            content: request.content,
        };
        world
            .get::<TransportEdge>(ingress)
            .and_then(|edge| edge.oob.as_ref())
            .context("OOB ingress is unavailable")?
            .tx
            .try_send(OobOutgoing::Success(response, bytes.as_ref().clone()))?;
        return Ok(());
    }
    if request.destination.id == local {
        let failure = generated::OOBFetchFailure {
            responder: generated::NodeID { id: local },
            destination: request.source,
            request_id: request.request_id,
            content: request.content,
            reason: generated::OOBString(b"content unavailable".to_vec()),
        };
        world
            .get::<TransportEdge>(ingress)
            .and_then(|edge| edge.oob.as_ref())
            .context("OOB ingress is unavailable")?
            .tx
            .try_send(OobOutgoing::Control(generated::OOBMessage::FetchFailure(
                failure,
            )))?;
        return Ok(());
    }
    let failure_request = request.clone();
    if let Err(error) = forward_oob(
        world,
        ingress,
        request.destination.id,
        OobOutgoing::Control(generated::OOBMessage::FetchRequest(request)),
    ) {
        send_oob_failure(world, ingress, local, failure_request, error.to_string())?;
    }
    Ok(())
}

fn send_oob_failure(
    world: &World,
    ingress: Entity,
    local: u32,
    request: generated::OOBFetchRequest,
    reason: String,
) -> Result<()> {
    let failure = generated::OOBFetchFailure {
        responder: generated::NodeID { id: local },
        destination: request.source,
        request_id: request.request_id,
        content: request.content,
        reason: generated::OOBString(reason.into_bytes()),
    };
    world
        .get::<TransportEdge>(ingress)
        .filter(|edge| edge.oob_ready)
        .and_then(|edge| edge.oob.as_ref())
        .context("OOB ingress is unavailable")?
        .tx
        .try_send(OobOutgoing::Control(generated::OOBMessage::FetchFailure(
            failure,
        )))?;
    Ok(())
}

fn is_join_request(bytes: &[u8]) -> bool {
    bytes.first() == Some(&(generated::MainSequenceMessageDiscriminant::JoinRequest as u8))
}

fn main_oob_requirements(bytes: &[u8]) -> Result<Vec<(generated::OOBContent, u64)>> {
    use generated::MainSequenceMessageDiscriminant as Tag;
    if !bytes
        .first()
        .is_some_and(|tag| *tag == Tag::ContentBatch as u8 || *tag == Tag::SnapshotBatch as u8)
    {
        return Ok(Vec::new());
    }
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
        let is_join = is_join_request(&front.bytes);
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
        if front.queued_at.elapsed() >= settings.fetch_timeout {
            return Err("required OOB payload fetch timed out".into());
        }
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
            let allocator = (asset_id >> 32) as u32;
            let destination = world
                .resource::<crate::peer::N2Ownership>()
                .current_owner(allocator, world.resource::<crate::peer::N2SessionRoster>())
                .unwrap_or(allocator);
            let route = world.resource::<crate::peer::N2SessionRoutes>().resolve(
                local,
                destination,
                None,
                world.resource::<crate::peer::N2SessionRoster>(),
            );
            let N2Route::Edge(route) = route else {
                return match route {
                    N2Route::Local => Err("locally owned OOB content is unavailable".into()),
                    N2Route::Unavailable => Ok(()),
                    N2Route::Edge(_) => unreachable!(),
                };
            };
            let route_available = world
                .get::<TransportEdge>(route)
                .is_some_and(|edge| edge.oob_ready && edge.oob.is_some());
            if !route_available {
                // Keep the main record in FIFO order while the independently
                // replaceable OOB link is restored.
                return Ok(());
            }
            if world.get::<TransportEdge>(route).unwrap().outstanding.len()
                >= settings.max_concurrent_fetches_per_edge
            {
                return Ok(());
            }
            let edge = &mut *world.get_mut::<TransportEdge>(route).unwrap();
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
                .insert(key, (route, request_id));
        }
        return Ok(());
    }
}
