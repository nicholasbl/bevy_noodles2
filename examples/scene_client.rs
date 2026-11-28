//! Run with `cargo run --example scene_client` after starting
//! `simple_mesh_publisher` or `gltf_publisher`.
//! Right drag to orbit, middle drag to pan, and scroll to zoom.

#[path = "common/client.rs"]
mod client;
#[path = "common/network_args.rs"]
mod network_args;

use bevy::prelude::*;
use bevy_noodles2::peer_transport::N2_TCP_PORT;
use network_args::NetworkArgs;

fn main() -> Result<(), String> {
    let (
        NetworkArgs {
            host,
            ports: [port],
        },
        _,
    ) = network_args::parse(
        std::env::args_os().skip(1),
        "--connect-host",
        [("--connect-port", N2_TCP_PORT)],
        false,
    )?;
    client::run(
        App::new(),
        "NOODLES2 scene client",
        format!("{host}:{port}"),
    );
    Ok(())
}
