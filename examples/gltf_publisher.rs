//! Run with `cargo run --example gltf_publisher -- model.gltf other.glb`.
//! Start `scene_client` to inspect the replicated scene.
//! Models share their authored coordinate space. Static triangle meshes
//! replicate with solid colors or sRGB RGBA8 base-color textures.

#[path = "common/gltf.rs"]
mod gltf;
#[path = "common/view.rs"]
mod view;

use std::{io, path::PathBuf};

use bevy::prelude::*;
use bevy_noodles2::prelude::*;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let paths: Vec<_> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    if paths.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "usage: cargo run --example gltf_publisher -- <file.gltf|file.glb> [...]",
        )
        .into());
    }

    let mut app = App::new();
    gltf::register_files(&mut app, paths)?;
    app.add_plugins(DefaultPlugins.set(WindowPlugin {
        primary_window: Some(Window {
            title: "NOODLES2 glTF publisher".into(),
            ..Default::default()
        }),
        ..Default::default()
    }))
    .add_plugins((
        N2Plugin,
        N2TransportPlugin::default().with_tcp(view::MAIN, "127.0.0.1:0"),
    ))
    .add_systems(Startup, setup_view)
    .run();
    Ok(())
}

fn setup_view(mut commands: Commands) {
    view::spawn_view(&mut commands, ());
}
