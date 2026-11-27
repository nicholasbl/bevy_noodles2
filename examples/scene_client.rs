//! Run with `cargo run --example scene_client` after starting
//! `simple_mesh_publisher` or `gltf_publisher`.
//! Right drag to orbit, middle drag to pan, and scroll to zoom.

#[path = "common/client.rs"]
mod client;
#[path = "common/network_args.rs"]
mod network_args;

use bevy::prelude::*;

fn main() -> Result<(), String> {
    let (host, _) = network_args::parse(std::env::args_os().skip(1), "--connect-host", false)?;
    client::run(App::new(), "NOODLES2 scene client", &host);
    Ok(())
}
