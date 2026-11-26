#![allow(dead_code)]

use std::{net::TcpListener as StdTcpListener, time::Duration};

use bevy::{
    asset::AssetPlugin,
    ecs::system::RunSystemOnce,
    prelude::{App, MinimalPlugins},
};
use bevy_noodles2::prelude::*;
use bytes::Bytes;

pub const STEP: Duration = Duration::from_millis(5);
pub const MAX_STEPS: usize = 800;

pub fn free_address() -> String {
    let listener = StdTcpListener::bind("127.0.0.1:0").expect("reserve an ephemeral port");
    listener.local_addr().unwrap().to_string()
}

pub fn app(role: N2SessionRole, transport: N2TransportPlugin) -> App {
    let mut app = App::new();
    app.insert_resource(role).add_plugins((
        MinimalPlugins,
        AssetPlugin::default(),
        N2Plugin,
        transport,
    ));
    app
}

pub fn drive_pair_until(
    first: &mut App,
    second: &mut App,
    mut done: impl FnMut(&App, &App) -> bool,
) {
    for _ in 0..MAX_STEPS {
        first.update();
        second.update();
        if done(first, second) {
            return;
        }
        std::thread::sleep(STEP);
    }
    panic!("pair operation timed out");
}

pub fn drive_three_until(
    root: &mut App,
    relay: &mut App,
    leaf: &mut App,
    mut done: impl FnMut(&App, &App, &App) -> bool,
) {
    for _ in 0..MAX_STEPS {
        root.update();
        relay.update();
        leaf.update();
        if done(root, relay, leaf) {
            return;
        }
        std::thread::sleep(STEP);
    }
    panic!(
        "three-node operation timed out: root={:?}, relay={:?}, leaf={:?}",
        root.world().resource::<N2SessionStatus>(),
        relay.world().resource::<N2SessionStatus>(),
        leaf.world().resource::<N2SessionStatus>()
    );
}

pub fn publish_large_buffer(app: &mut App, fill: u8) -> (u64, Bytes) {
    let bytes = Bytes::from(vec![fill; 1024 * 1024]);
    let publish = bytes.clone();
    let id = app
        .world_mut()
        .run_system_once(move |mut publisher: N2BufferPublisher| {
            publisher
                .provision(
                    N2Buffer::new(publish.clone(), BufferClass::Image)
                        .with_delivery(BufferDelivery::OutOfBand),
                )
                .unwrap()
        })
        .unwrap();
    (id.raw(), bytes)
}
