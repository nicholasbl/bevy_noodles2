pub(crate) mod initial;
pub(crate) mod main_sequence;
pub(crate) mod premain;

use bevy::ecs::system::SystemState;
use bevy::platform::collections::{HashMap, HashSet};
use bevy::prelude::*;
use bytes::Bytes;

use crate::connectivity::{IncomingMessage, NetworkConnection, ToOutgoingExt};

pub(crate) struct CodecPlugin;

impl Plugin for CodecPlugin {
    fn build(&self, app: &mut App) {
        app.add_observer(on_new);
        app.add_systems(First, service);
    }
}

#[derive(Component, Clone, Copy)]
pub(crate) enum ConnectionState {
    Preamble,
    MainSequence,
    Closing,
}

fn on_new(trigger: On<Add<NetworkConnection>>, mut commands: Commands) {
    commands
        .entity(trigger.entity)
        .insert(ConnectionState::Preamble);
}

fn service(
    world: &mut World,
    all_conn_query: &mut QueryState<(Entity, &NetworkConnection, &ConnectionState)>,
    comm: &mut SystemState<Commands>,
) -> Result<()> {
    'all_conns: for (entity, nc, state) in all_conn_query.iter(world) {
        while let Ok(msg) = nc.rx.recv_blocking() {
            let new_state = match *state {
                ConnectionState::Preamble => premain::handle_fresh(msg, nc, world),
                ConnectionState::MainSequence => main_sequence::handle_main(msg, nc, world),
                ConnectionState::Closing => todo!(),
            };

            let new_state = match new_state {
                Ok(x) => x,
                Err(_) => {
                    // bail and close conn?
                    let mut commands = comm.get_mut(world)?;
                    commands.entity(entity).despawn();
                    break 'all_conns;
                }
            };

            {
                let mut commands = comm.get(world).unwrap();

                commands.entity(entity).insert(new_state);

                if matches!(new_state, ConnectionState::Closing) {
                    commands.entity(entity).despawn();
                }
            }
        }
    }

    // We HAVE to flush here.
    comm.apply(world);

    Ok(())
}
