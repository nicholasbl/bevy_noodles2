mod support;

use std::{io::Write, net::TcpStream, time::Duration};

use bevy::prelude::*;
use bevy_noodles2::prelude::*;
use support::{drive_pair_until, free_address};

#[test]
fn stalled_and_malformed_introductions_leave_the_listener_available() {
    let main = free_address();
    let mut root = App::new();
    root.insert_resource(N2TransportTimeouts {
        introduction: Duration::from_millis(200),
        ..Default::default()
    })
    .add_plugins((
        MinimalPlugins,
        bevy::asset::AssetPlugin::default(),
        N2Plugin,
        N2TransportPlugin::default().with_tcp(main.clone(), "127.0.0.1:0"),
    ));
    let dial = || {
        for _ in 0..support::MAX_STEPS {
            if let Ok(stream) = TcpStream::connect(&main) {
                return stream;
            }
            std::thread::sleep(support::STEP);
        }
        panic!("listener did not start");
    };
    let stalled = dial();
    let wait_for_error = |app: &mut App, expected: &str| {
        for _ in 0..support::MAX_STEPS {
            app.update();
            if app
                .world()
                .resource::<N2TransportStatus>()
                .last_error
                .as_deref()
                .is_some_and(|error| error.contains(expected))
            {
                return;
            }
            std::thread::sleep(support::STEP);
        }
        panic!("expected {expected}");
    };
    wait_for_error(&mut root, "introduction timed out");
    drop(stalled);
    let mut malformed = dial();
    malformed.write_all(&0u32.to_le_bytes()).unwrap();
    wait_for_error(&mut root, "invalid record length");

    let mut peer = support::app(
        N2SessionRole::Join {
            parent: N2ParentEndpoint::Tcp { address: main },
        },
        N2TransportPlugin::default(),
    );
    drive_pair_until(&mut root, &mut peer, |_, peer| {
        peer.world().resource::<N2SessionStatus>().phase == N2SessionPhase::Live
    });
}
