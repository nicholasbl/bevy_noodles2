mod support;

use bevy_noodles2::prelude::*;
use support::{app, drive_pair_until, free_address, publish_large_buffer};

#[test]
fn websocket_snapshot_fetches_oob_before_becoming_live() {
    let main = free_address();
    let oob = free_address();
    let url = format!("ws://{main}/main");
    let mut root = app(
        N2SessionRole::Bookkeeper,
        N2TransportPlugin::default().with_websocket(main, oob, "/oob"),
    );
    root.update();
    let (_, payload) = publish_large_buffer(&mut root, 0x5c);
    root.update();

    let mut child = app(
        N2SessionRole::Join {
            parent: N2ParentEndpoint::WebSocket { url },
        },
        N2TransportPlugin::default(),
    );
    drive_pair_until(&mut root, &mut child, |_, child| {
        child.world().resource::<N2SessionStatus>().phase == N2SessionPhase::Live
            && child
                .world()
                .resource::<N2TransportStatus>()
                .fetched_oob_bytes
                >= payload.len() as u64
    });
    assert_eq!(
        child.world().resource::<N2SessionStatus>().local_node,
        Some(1)
    );
}
