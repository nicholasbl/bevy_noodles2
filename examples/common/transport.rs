use bevy_noodles2::prelude::N2TransportPlugin;
use url::Host;

use super::network_args::TCP_PORT;

pub fn host_transport(host: &Host<String>) -> N2TransportPlugin {
    N2TransportPlugin::default()
        .with_tcp(format!("{host}:{TCP_PORT}"), format!("{host}:0"))
        .with_websocket(format!("{host}:7101"), format!("{host}:7102"), "/oob")
}
