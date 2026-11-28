//! Run with `cargo run --example gltf_publisher -- model.gltf other.glb`.
//! Start `scene_client` to inspect the replicated scene.
//! Models share their authored coordinate space. Static triangle meshes
//! replicate with solid colors or sRGB RGBA8 base-color textures.

#[path = "common/gltf.rs"]
mod gltf;
#[path = "common/network_args.rs"]
mod network_args;
#[path = "common/transport.rs"]
mod transport;
#[path = "common/view.rs"]
mod view;

use bevy::prelude::*;
use bevy_noodles2::prelude::*;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let (transport, paths) = transport::from_args(std::env::args_os().skip(1), true)?;
    if paths.is_empty() {
        return Err(
            "usage: cargo run --example gltf_publisher -- [--bind-host HOST] [--tcp-port PORT] [--tcp-oob-port PORT] [--ws-port PORT] [--ws-oob-port PORT] <file.gltf|file.glb> [...]"
                .into(),
        );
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
    .add_plugins((N2Plugin, transport))
    .add_systems(Startup, setup_view)
    .run();
    Ok(())
}

fn setup_view(mut commands: Commands) {
    view::spawn_view(&mut commands, ());
}
