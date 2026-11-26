mod support;

use bevy::{ecs::system::RunSystemOnce, prelude::*};
use bevy_noodles2::{generated::Any, prelude::*};
use support::{app, drive_pair_until, drive_three_until, free_address};

const PULSE: u16 = 7;

#[derive(Resource, Default)]
struct Received(Vec<(u32, u16, Vec<Any>)>);

fn collect(event: On<N2Event>, mut received: ResMut<Received>) {
    received
        .0
        .push((event.source, event.definition, event.arguments.clone()));
}

fn join(address: String, transport: N2TransportPlugin) -> App {
    let mut peer = app(
        N2SessionRole::Join {
            parent: N2ParentEndpoint::Tcp { address },
        },
        transport,
    );
    peer.init_resource::<Received>();
    peer
}

fn live(app: &App) -> bool {
    app.world().resource::<N2SessionStatus>().phase == N2SessionPhase::Live
}

fn observe_registry(app: &mut App, id: N2Entity) -> Entity {
    let entity = app
        .world()
        .resource::<N2Entities>()
        .resolve(id.to_bits())
        .unwrap();
    let registry = app.world().get::<N2EventRegistry>(entity).unwrap();
    assert_eq!(registry.definition(PULSE).unwrap().name.0, b"Pulse");
    app.world_mut().entity_mut(entity).observe(collect);
    entity
}

#[test]
fn events_visit_every_peer_once_in_order_and_are_not_replayed() {
    let root_address = free_address();
    let relay_address = free_address();
    let mut root = app(
        N2SessionRole::Bookkeeper,
        N2TransportPlugin::default().with_tcp(root_address.clone(), "127.0.0.1:0"),
    );
    root.init_resource::<Received>();
    let registry_entity = root
        .world_mut()
        .spawn(N2EventRegistry::new([N2EventDefinition::new(
            PULSE, "Pulse",
        )]))
        .observe(collect)
        .id();
    root.update();
    let registry = root
        .world()
        .resource::<N2Entities>()
        .get_live(registry_entity)
        .unwrap();

    let mut relay = join(
        root_address.clone(),
        N2TransportPlugin::default().with_tcp(relay_address.clone(), "127.0.0.1:0"),
    );
    drive_pair_until(&mut root, &mut relay, |_, relay| live(relay));
    let mut leaf = join(relay_address, N2TransportPlugin::default());
    drive_three_until(&mut root, &mut relay, &mut leaf, |root, _, leaf| {
        live(leaf) && root.world().resource::<N2SessionRoster>().is_connected(2)
    });
    observe_registry(&mut relay, registry);
    let leaf_registry = observe_registry(&mut leaf, registry);
    leaf.world_mut()
        .run_system_once(move |mut writer: N2EventWriter| {
            assert!(writer.emit(leaf_registry, PULSE + 1, vec![]).is_err());
            writer.emit(leaf_registry, PULSE, vec![Any::U8(1)]).unwrap();
            writer.emit(leaf_registry, PULSE, vec![Any::U8(2)]).unwrap();
        })
        .unwrap();
    drive_three_until(&mut root, &mut relay, &mut leaf, |root, relay, leaf| {
        [root, relay, leaf]
            .into_iter()
            .all(|app| app.world().resource::<Received>().0.len() >= 2)
    });
    let expected = [(2, PULSE, vec![Any::U8(1)]), (2, PULSE, vec![Any::U8(2)])];
    for app in [&root, &relay, &leaf] {
        assert_eq!(app.world().resource::<Received>().0, expected);
    }

    let mut late = join(root_address, N2TransportPlugin::default());
    // Begin observing before join to catch any event erroneously sent in a snapshot.
    late.add_observer(collect);
    drive_pair_until(&mut root, &mut late, |_, late| live(late));
    let replica = late
        .world()
        .resource::<N2Entities>()
        .resolve(registry.to_bits())
        .unwrap();
    assert!(late.world().get::<N2EventRegistry>(replica).is_some());
    assert!(late.world().resource::<Received>().0.is_empty());

    root.world_mut()
        .run_system_once(move |mut writer: N2EventWriter| {
            writer
                .emit(registry_entity, PULSE, vec![Any::U8(3)])
                .unwrap();
        })
        .unwrap();
    drive_pair_until(&mut root, &mut late, |_, late| {
        !late.world().resource::<Received>().0.is_empty()
    });
    drive_three_until(&mut root, &mut relay, &mut leaf, |_, relay, leaf| {
        [relay, leaf]
            .into_iter()
            .all(|app| app.world().resource::<Received>().0.len() >= 3)
    });
    let fresh = (0, PULSE, vec![Any::U8(3)]);
    for app in [&root, &relay, &leaf] {
        assert_eq!(
            app.world().resource::<Received>().0,
            [expected[0].clone(), expected[1].clone(), fresh.clone()]
        );
    }
    assert_eq!(late.world().resource::<Received>().0, [fresh]);
}
