use bevy_noodles2::prelude::N2TransportPlugin;

const WEBSOCKET_MAIN: &str = "127.0.0.1:7101";
const WEBSOCKET_OOB: &str = "127.0.0.1:7102";

pub fn host_transport(tcp_main: &str) -> N2TransportPlugin {
    N2TransportPlugin::default()
        .with_tcp(tcp_main, "127.0.0.1:0")
        .with_websocket(WEBSOCKET_MAIN, WEBSOCKET_OOB, "/oob")
}
