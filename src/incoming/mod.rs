pub(crate) mod initial;
pub(crate) mod main_sequence;
pub(crate) mod premain;

use bevy::prelude::*;

use crate::component::{N2Sync, N2SyncSet};
use crate::connectivity::NetworkConnection;

pub(crate) struct CodecPlugin;

impl Plugin for CodecPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<main_sequence::AuthorityProposalQueue>()
            .init_resource::<main_sequence::AuthorityProposalAcceptances>()
            .init_resource::<main_sequence::N2AuthorityRpcInbox>()
            .init_resource::<main_sequence::N2AuthorityRpcOutbox>()
            .init_resource::<main_sequence::N2AuthorityEventInbox>()
            .init_resource::<main_sequence::N2ProposalPolicy>()
            .add_observer(on_new);
        app.add_systems(
            First,
            (
                service,
                main_sequence::process_one_proposal,
                main_sequence::flush_rpc_replies,
            )
                .chain(),
        );
        app.add_systems(
            N2Sync,
            (
                main_sequence::flush_proposal_acceptances,
                initial::send_pending_snapshots,
            )
                .chain()
                .in_set(N2SyncSet::Snapshot),
        );
    }
}

#[derive(Component, Clone, Copy)]
pub(crate) enum ConnectionState {
    Preamble,
    InitialSnapshotPending,
    MainSequence,
    Closing,
}

fn on_new(trigger: On<Add<NetworkConnection>>, mut commands: Commands) {
    commands
        .entity(trigger.entity)
        .insert(ConnectionState::Preamble);
}

fn service(world: &mut World) -> Result<()> {
    let connections: Vec<Entity> = world
        .query_filtered::<Entity, With<NetworkConnection>>()
        .iter(world)
        .collect();

    for entity in connections {
        loop {
            let message = {
                let Some(connection) = world.get::<NetworkConnection>(entity) else {
                    break;
                };
                match connection.rx.try_recv() {
                    Ok(message) => message,
                    Err(_) => break,
                }
            };
            let Some(state) = world.get::<ConnectionState>(entity).copied() else {
                break;
            };
            let next = match state {
                ConnectionState::Preamble => {
                    let connection = world.get::<NetworkConnection>(entity).unwrap();
                    premain::handle_fresh(message, connection, world)
                }
                ConnectionState::InitialSnapshotPending => Ok(ConnectionState::Closing),
                ConnectionState::MainSequence => main_sequence::handle_main(entity, message, world),
                ConnectionState::Closing => Ok(ConnectionState::Closing),
            };

            let next = match next {
                Ok(next) => next,
                Err(_) => ConnectionState::Closing,
            };
            if matches!(next, ConnectionState::Closing) {
                world.despawn(entity);
                break;
            }
            world.entity_mut(entity).insert(next);
        }
    }
    Ok(())
}
