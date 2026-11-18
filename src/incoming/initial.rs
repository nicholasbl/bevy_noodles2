use crate::{
    connectivity::NetworkConnection,
    incoming::{ConnectionState, IncomingMessage},
};
use bevy::prelude::*;

pub(crate) fn send_initial(
    connection: &NetworkConnection,
    world: &World,
) -> Result<ConnectionState> {
    todo!()
}
