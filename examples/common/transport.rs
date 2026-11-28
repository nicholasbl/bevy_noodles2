use std::{ffi::OsString, path::PathBuf};

use bevy_noodles2::peer_transport::{N2_TCP_PORT, N2_WEBSOCKET_PORT, N2TransportPlugin};

use super::network_args::{self, NetworkArgs};

pub fn from_args(
    args: impl IntoIterator<Item = OsString>,
    allow_paths: bool,
) -> Result<(N2TransportPlugin, Vec<PathBuf>), String> {
    let (
        NetworkArgs {
            host,
            ports: [tcp, tcp_oob, websocket, websocket_oob],
            advertise,
            ..
        },
        paths,
    ) = network_args::parse(
        args,
        "--bind-host",
        [
            ("--tcp-port", N2_TCP_PORT),
            ("--tcp-oob-port", N2_TCP_PORT + 1),
            ("--ws-port", N2_WEBSOCKET_PORT),
            ("--ws-oob-port", N2_WEBSOCKET_PORT + 1),
        ],
        allow_paths,
    )?;
    let transport = N2TransportPlugin::default()
        .with_tcp(format!("{host}:{tcp}"), format!("{host}:{tcp_oob}"))
        .with_websocket(
            format!("{host}:{websocket}"),
            format!("{host}:{websocket_oob}"),
            "/oob",
        );
    let transport = match advertise {
        Some(settings) => transport.advertise_tcp(settings),
        None => transport,
    };
    Ok((transport, paths))
}
