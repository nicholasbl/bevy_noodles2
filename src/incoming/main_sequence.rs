use crate::{
    connectivity::NetworkConnection,
    incoming::{ConnectionState, IncomingMessage},
};
use bevy::prelude::*;

pub(crate) fn handle_main(
    content: IncomingMessage,
    connection: &NetworkConnection,
    world: &World,
) -> Result<ConnectionState> {
    todo!()
}
