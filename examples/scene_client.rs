//! Run with `cargo run --example scene_client` after starting `scene_publisher`.

#[path = "common/view.rs"]
mod view;

use bevy::prelude::*;
use bevy_noodles2::prelude::*;

fn main() {
    App::new()
        .insert_resource(N2SessionRole::Join {
            parent: N2ParentEndpoint::Tcp {
                address: view::MAIN.into(),
            },
        })
        .add_plugins(DefaultPlugins.set(WindowPlugin {
            primary_window: Some(Window {
                title: "NOODLES2 scene client".into(),
                ..Default::default()
            }),
            ..Default::default()
        }))
        .add_plugins((N2Plugin, N2TransportPlugin::default()))
        .add_systems(Startup, view::spawn_view)
        .run();
}
