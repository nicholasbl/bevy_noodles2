//! Run with `cargo run --example simple_mesh_publisher`, then start `scene_client`.

#[path = "common/network_args.rs"]
mod network_args;
#[path = "common/scene.rs"]
mod scene;
#[path = "common/transport.rs"]
mod transport;
#[path = "common/view.rs"]
mod view;

use bevy::prelude::*;
use bevy_noodles2::prelude::*;

fn main() -> Result<(), String> {
    let (host, _) = network_args::parse(std::env::args_os().skip(1), "--bind-host", false)?;
    App::new()
        .add_plugins(DefaultPlugins.set(WindowPlugin {
            primary_window: Some(Window {
                title: "NOODLES2 simple mesh publisher".into(),
                ..Default::default()
            }),
            ..Default::default()
        }))
        .add_plugins((N2Plugin, transport::host_transport(&host)))
        .add_systems(Startup, (scene::spawn_axis_scene, setup_view))
        .run();
    Ok(())
}

fn setup_view(mut commands: Commands) {
    view::spawn_view(&mut commands, ());
}
