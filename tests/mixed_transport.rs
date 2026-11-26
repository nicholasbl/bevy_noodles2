#![cfg(any(target_os = "macos", target_os = "linux"))]

mod support;

use bevy_noodles2::prelude::*;
use support::{app, drive_pair_until, free_address, publish_large_buffer};

#[test]
fn unix_main_and_oob_are_independent() {
    let directory = std::path::PathBuf::from(format!("/tmp/n2-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir(&directory).unwrap();
    let main_path = directory.join("main");
    let oob_path = directory.join("oob");
    let tcp = free_address();
    let mut parent = app(
        N2SessionRole::Bookkeeper,
        N2TransportPlugin::default()
            .listen_main_tcp(tcp.clone())
            .listen_main_unix(main_path.clone())
            .listen_oob_unix(oob_path.clone())
            .listen_oob_websocket("127.0.0.1:0", "/assets"),
    );
    parent.update();
    let (_, bytes) = publish_large_buffer(&mut parent, 0x7b);
    let mut unix_main = app(
        N2SessionRole::Join {
            parent: N2ParentEndpoint::Unix {
                path: main_path.clone(),
            },
        },
        N2TransportPlugin::default(),
    );
    drive_pair_until(&mut parent, &mut unix_main, |_, child| {
        child.world().resource::<N2SessionStatus>().phase == N2SessionPhase::Live
    });
    assert_eq!(
        unix_main
            .world()
            .resource::<N2TransportStatus>()
            .fetched_oob_bytes,
        bytes.len() as u64
    );
    drop(unix_main);

    let mut unix_oob = app(
        N2SessionRole::Join {
            parent: N2ParentEndpoint::Tcp { address: tcp },
        },
        N2TransportPlugin::default().allow_unix_oob(),
    );
    drive_pair_until(&mut parent, &mut unix_oob, |_, child| {
        child.world().resource::<N2SessionStatus>().phase == N2SessionPhase::Live
    });
    assert_eq!(
        unix_oob
            .world()
            .resource::<N2TransportStatus>()
            .fetched_oob_bytes,
        bytes.len() as u64
    );
    drop(unix_oob);
    drop(parent);
    for _ in 0..100 {
        if !main_path.exists() && !oob_path.exists() {
            std::fs::remove_dir(&directory).unwrap();
            return;
        }
        std::thread::sleep(support::STEP);
    }
    panic!("Unix socket paths remained after shutdown");
}
