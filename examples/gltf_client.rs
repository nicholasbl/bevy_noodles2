//! Start a publisher, then run `cargo run --example gltf_client -- model.gltf`.
//! This joins the publisher's session and publishes the imported scene to it.
//! Right drag to orbit, middle drag to pan, and scroll to zoom.

#[path = "common/client.rs"]
mod client;
#[path = "common/gltf.rs"]
mod gltf;
#[path = "common/network_args.rs"]
mod network_args;

use bevy::prelude::*;
use bevy_noodles2::peer_transport::N2_TCP_PORT;
use network_args::NetworkArgs;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let (
        NetworkArgs {
            host,
            ports: [port],
        },
        paths,
    ) = network_args::parse(
        std::env::args_os().skip(1),
        "--connect-host",
        [("--connect-port", N2_TCP_PORT)],
        true,
    )?;
    if paths.is_empty() {
        return Err(
            "usage: cargo run --example gltf_client -- [--connect-host HOST] [--connect-port PORT] <file.gltf|file.glb> [...]"
                .into(),
        );
    }

    let mut app = App::new();
    gltf::register_files(&mut app, paths)?;
    client::run(app, "NOODLES2 glTF client", format!("{host}:{port}"));
    Ok(())
}
