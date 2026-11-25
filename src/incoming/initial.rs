use crate::{
    connectivity::{NetworkConnection, OutgoingMessage, ToOutgoingExt},
    generated,
    incoming::ConnectionState,
    transaction::{SceneGeneration, encode_snapshot_transaction},
};
use bevy::prelude::*;

/// Services introductions only after the live transaction for this frame has
/// committed. Pending connections are excluded from that broadcast, receive a
/// snapshot at the resulting generation, and are promoted only after the
/// completion marker has been queued.
pub(crate) fn send_pending_snapshots(world: &mut World) -> Result<()> {
    let pending: Vec<Entity> = {
        let mut query = world.query::<(Entity, &ConnectionState)>();
        query
            .iter(world)
            .filter_map(|(entity, state)| {
                matches!(state, ConnectionState::InitialSnapshotPending).then_some(entity)
            })
            .collect()
    };
    if pending.is_empty() {
        return Ok(());
    }

    let generation = world.resource::<SceneGeneration>().0;
    let snapshot = encode_snapshot_transaction(world, generation)?
        .map(|content| OutgoingMessage::from_content(content.into()))
        .transpose()?;
    let complete =
        generated::MainSequenceMessage::InitialStateComplete(generated::InitialStateComplete {
            scene_generation: generation,
        })
        .to_outgoing_message()?;

    for entity in pending {
        let result = world
            .get::<NetworkConnection>(entity)
            .context("snapshotting a connection that no longer exists")
            .and_then(|connection| {
                if let Some(snapshot) = &snapshot {
                    connection.send(snapshot.clone())?;
                }
                connection.send(complete.clone())
            });

        if result.is_ok() {
            world
                .entity_mut(entity)
                .insert(ConnectionState::MainSequence);
        } else if world.entities().contains(entity) {
            world.entity_mut(entity).despawn();
        }
    }

    Ok(())
}
