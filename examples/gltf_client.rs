//! Start a publisher, then run `cargo run --example gltf_client -- model.gltf`.
//! This joins the publisher's session and publishes the imported scene to it.
//! Right drag to orbit, middle drag to pan, and scroll to zoom.

#[path = "common/client.rs"]
mod client;
#[path = "common/gltf.rs"]
mod gltf;

use std::{io, path::PathBuf};

use bevy::prelude::*;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let paths: Vec<_> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    if paths.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "usage: cargo run --example gltf_client -- <file.gltf|file.glb> [...]",
        )
        .into());
    }

    let mut app = App::new();
    gltf::register_files(&mut app, paths)?;
    client::run(app, "NOODLES2 glTF client");
    Ok(())
}
