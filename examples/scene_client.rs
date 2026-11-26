//! Run with `cargo run --example scene_client` after starting
//! `simple_mesh_publisher` or `gltf_publisher`.
//! Right drag to orbit, middle drag to pan, and scroll to zoom.

#[path = "common/client.rs"]
mod client;

use bevy::prelude::*;

fn main() {
    client::run(App::new(), "NOODLES2 scene client");
}
