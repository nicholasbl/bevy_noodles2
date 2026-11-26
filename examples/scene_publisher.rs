//! Run with `cargo run --example scene_publisher`, then start `scene_client`.

#[path = "common/scene.rs"]
mod scene;
#[path = "common/view.rs"]
mod view;

use bevy::prelude::*;
use bevy_noodles2::prelude::*;

fn main() {
    App::new()
        .add_plugins(DefaultPlugins.set(WindowPlugin {
            primary_window: Some(Window {
                title: "NOODLES2 scene publisher".into(),
                ..Default::default()
            }),
            ..Default::default()
        }))
        .add_plugins((
            N2Plugin,
            N2TransportPlugin::default().with_tcp(view::MAIN, "127.0.0.1:0"),
        ))
        .add_systems(Startup, (scene::spawn_axis_scene, view::spawn_view))
        .run();
}
