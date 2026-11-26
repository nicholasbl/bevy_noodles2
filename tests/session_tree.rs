mod support;

use bevy::prelude::{App, Name};
use bevy_noodles2::prelude::*;
use support::{app, drive_pair_until, drive_three_until, free_address, publish_large_buffer};

fn has_name(app: &App, id: u64, expected: &str) -> bool {
    app.world()
        .resource::<N2Entities>()
        .resolve(id)
        .and_then(|entity| app.world().get::<Name>(entity))
        .is_some_and(|name| name.as_str() == expected)
}

#[test]
fn tcp_three_node_session_replicates_routes_oob_and_transfers_ownership() {
    let root_main = free_address();
    let root_oob = free_address();
    let relay_main = free_address();
    let relay_oob = free_address();

    let mut root = app(
        N2SessionRole::Bookkeeper,
        N2TransportPlugin::default().with_tcp(root_main.clone(), root_oob),
    );
    root.update();
    let root_entity = root
        .world_mut()
        .spawn((Name::new("present before joins"), N2Publish))
        .id();
    let (_, root_payload) = publish_large_buffer(&mut root, 0x31);
    root.update();
    let root_entity_id = root
        .world()
        .resource::<N2Entities>()
        .get(root_entity)
        .unwrap()
        .to_bits();

    let mut relay = app(
        N2SessionRole::Join {
            parent: N2ParentEndpoint::Tcp { address: root_main },
        },
        N2TransportPlugin::default().with_tcp(relay_main.clone(), relay_oob),
    );
    drive_pair_until(&mut root, &mut relay, |_, relay| {
        relay.world().resource::<N2SessionStatus>().phase == N2SessionPhase::Live
            && relay
                .world()
                .resource::<N2TransportStatus>()
                .fetched_oob_bytes
                >= root_payload.len() as u64
    });

    let mut leaf = app(
        N2SessionRole::Join {
            parent: N2ParentEndpoint::Tcp {
                address: relay_main,
            },
        },
        N2TransportPlugin::default(),
    );
    drive_three_until(&mut root, &mut relay, &mut leaf, |root, relay, leaf| {
        leaf.world().resource::<N2SessionStatus>().phase == N2SessionPhase::Live
            && root.world().resource::<N2SessionRoster>().is_connected(2)
            && relay.world().resource::<N2SessionRoster>().is_connected(2)
            && has_name(leaf, root_entity_id, "present before joins")
            && leaf
                .world()
                .resource::<N2TransportStatus>()
                .fetched_oob_bytes
                >= root_payload.len() as u64
    });

    let leaf_entity = leaf
        .world_mut()
        .spawn((Name::new("published by leaf"), N2Publish))
        .id();
    leaf.update();
    let leaf_entity_id = leaf
        .world()
        .resource::<N2Entities>()
        .get(leaf_entity)
        .unwrap()
        .to_bits();
    let root_fetched_before = root
        .world()
        .resource::<N2TransportStatus>()
        .fetched_oob_bytes;
    let (_, leaf_payload) = publish_large_buffer(&mut leaf, 0xa7);

    drive_three_until(&mut root, &mut relay, &mut leaf, |root, _, _| {
        has_name(root, leaf_entity_id, "published by leaf")
            && root
                .world()
                .resource::<N2TransportStatus>()
                .fetched_oob_bytes
                >= root_fetched_before + leaf_payload.len() as u64
    });

    let leaf_node = leaf
        .world()
        .resource::<N2SessionStatus>()
        .local_node
        .unwrap();
    drop(leaf);
    drive_pair_until(&mut root, &mut relay, |root, relay| {
        !root
            .world()
            .resource::<N2SessionRoster>()
            .is_connected(leaf_node)
            && !relay
                .world()
                .resource::<N2SessionRoster>()
                .is_connected(leaf_node)
    });
    assert_eq!(
        root.world()
            .resource::<N2Ownership>()
            .current_owner(leaf_node, root.world().resource::<N2SessionRoster>()),
        Some(0)
    );

    let relay_node = relay
        .world()
        .resource::<N2SessionStatus>()
        .local_node
        .unwrap();
    drop(relay);
    for _ in 0..support::MAX_STEPS {
        root.update();
        if !root
            .world()
            .resource::<N2SessionRoster>()
            .is_connected(relay_node)
        {
            break;
        }
        std::thread::sleep(support::STEP);
    }
    assert!(
        !root
            .world()
            .resource::<N2SessionRoster>()
            .is_connected(relay_node)
    );
    assert_eq!(
        root.world()
            .resource::<N2Ownership>()
            .current_owner(relay_node, root.world().resource::<N2SessionRoster>()),
        Some(0)
    );
}
