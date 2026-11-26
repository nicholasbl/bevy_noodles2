#[path = "../examples/common/global_spacing.rs"]
mod global_spacing;
#[allow(dead_code)]
#[path = "../examples/common/interaction_demo.rs"]
mod interaction_demo;
#[path = "../examples/common/proposal_authority.rs"]
mod proposal_authority;
#[path = "../examples/common/rpc_recolor.rs"]
mod rpc_recolor;
mod support;
#[path = "../examples/common/transform_proposal.rs"]
mod transform_proposal;

use std::time::Duration;

use bevy::{prelude::*, time::TimeUpdateStrategy};
use bevy_noodles2::{generated as wire, prelude::*};
use interaction_demo::DemoStatus;
use support::{app, drive_pair_until, free_address};

fn peers(configure: fn(&mut App)) -> (App, App) {
    let address = free_address();
    let mut host = app(
        N2SessionRole::Bookkeeper,
        N2TransportPlugin::default().with_tcp(address.clone(), "127.0.0.1:0"),
    );
    let mut client = app(
        N2SessionRole::Join {
            parent: N2ParentEndpoint::Tcp { address },
        },
        N2TransportPlugin::default(),
    );
    for peer in [&mut host, &mut client] {
        peer.init_resource::<ButtonInput<KeyCode>>();
        interaction_demo::install(peer);
        configure(peer);
    }
    host.update();
    drive_pair_until(&mut host, &mut client, |_, client| {
        client.world().resource::<N2SessionStatus>().phase == N2SessionPhase::Live
    });
    (host, client)
}

fn named(app: &mut App, name: &str) -> Entity {
    app.world_mut()
        .query::<(Entity, &Name)>()
        .iter(app.world())
        .find(|(_, candidate)| candidate.as_str() == name)
        .map(|(entity, _)| entity)
        .unwrap()
}

fn press(app: &mut App, key: KeyCode) {
    app.world_mut()
        .resource_mut::<ButtonInput<KeyCode>>()
        .press(key);
}

fn release(app: &mut App, key: KeyCode) {
    let mut keys = app.world_mut().resource_mut::<ButtonInput<KeyCode>>();
    keys.release(key);
    // The graphical InputPlugin clears edge flags each frame.
    keys.clear_just_pressed(key);
}

fn color(app: &App, entity: Entity) -> Color {
    let world = app.world();
    let material = world
        .get::<MeshMaterial3d<StandardMaterial>>(entity)
        .unwrap();
    world
        .resource::<Assets<StandardMaterial>>()
        .get(&material.0)
        .unwrap()
        .base_color
}

#[test]
fn rpc_example_gets_a_reply_and_replicates_the_recolor() {
    let (mut host, mut client) = peers(rpc_recolor::install);
    let host_sphere = named(&mut host, "Red sphere");
    let client_sphere = named(&mut client, "Red sphere");
    assert_eq!(color(&client, client_sphere), Color::srgb(1.0, 0.0, 0.0));
    press(&mut client, KeyCode::KeyR);
    client.update();
    release(&mut client, KeyCode::KeyR);
    assert_eq!(color(&client, client_sphere), Color::srgb(1.0, 0.0, 0.0));
    drive_pair_until(&mut host, &mut client, |host, client| {
        client.world().resource::<DemoStatus>().0 == "Recolor RPC completed"
            && color(host, host_sphere) == rpc_recolor::RECOLORED
            && color(client, client_sphere) == rpc_recolor::RECOLORED
    });
}

fn spacing(app: &App, entity: Entity) -> Option<f64> {
    global_spacing::spacing_value(&app.world().get::<N2ParamState>(entity)?.0)
}

#[test]
fn global_spacing_example_replicates_the_graph_and_owner_clamped_value() {
    let (mut host, mut client) = peers(global_spacing::install);
    let host_parameter = named(&mut host, global_spacing::SPACING);
    let client_parameter = named(&mut client, global_spacing::SPACING);
    let client_root = named(&mut client, "Scene settings");
    assert!(client.world().get::<N2Global>(client_root).is_some());
    assert!(client.world().get::<N2ParameterRoot>(client_root).is_some());
    assert!(matches!(
        client.world().get::<N2ParamDefinition>(client_root),
        Some(N2ParamDefinition::Container { children, .. }) if children == &[client_parameter]
    ));
    let client_sphere = named(&mut client, "Red sphere");
    press(&mut client, KeyCode::ArrowUp);
    client.update();
    release(&mut client, KeyCode::ArrowUp);
    assert_eq!(spacing(&client, client_parameter), Some(1.0));
    drive_pair_until(&mut host, &mut client, |host, client| {
        spacing(host, host_parameter) == Some(1.25)
            && spacing(client, client_parameter) == Some(1.25)
            && client
                .world()
                .get::<Transform>(client_sphere)
                .unwrap()
                .translation
                == Vec3::X * 1.25
    });
    let proposal = client
        .world_mut()
        .query_filtered::<Entity, With<N2ParameterValueProposal>>()
        .single(client.world())
        .unwrap();
    client
        .world_mut()
        .entity_mut(proposal)
        .insert(N2ParameterValueProposal(wire::ParamStateComponent::Range(
            wire::RangeState {
                value: wire::ParamValue::F64(50.0),
            },
        )));
    drive_pair_until(&mut host, &mut client, |host, client| {
        spacing(host, host_parameter) == Some(2.25)
            && spacing(client, client_parameter) == Some(2.25)
            && client
                .world()
                .get::<Transform>(client_sphere)
                .unwrap()
                .translation
                == Vec3::X * 2.25
    });
}

fn local_x(app: &App, entity: Entity) -> f32 {
    app.world().get::<Transform>(entity).unwrap().translation.x
}

#[test]
fn transform_example_preserves_owner_authority_and_withdraws_the_proposal() {
    let (mut host, mut client) = peers(transform_proposal::install);
    client.insert_resource(TimeUpdateStrategy::ManualDuration(Duration::from_millis(
        100,
    )));
    let host_cube = named(&mut host, "Green cube");
    let client_cube = named(&mut client, "Green cube");
    let client_parent = client.world().get::<ChildOf>(client_cube).unwrap().parent();
    assert_ne!(
        client
            .world()
            .get::<Transform>(client_parent)
            .unwrap()
            .rotation,
        Quat::IDENTITY
    );
    assert_eq!(
        client
            .world()
            .resource::<N2Entities>()
            .get_live(client_cube)
            .unwrap()
            .allocator(),
        0
    );
    press(&mut client, KeyCode::ArrowRight);
    for _ in 0..8 {
        client.update();
    }
    let preview = named(&mut client, "Local proposal preview");
    assert!(local_x(&client, preview) > transform_proposal::LIMIT);
    assert_eq!(
        client.world().get::<ChildOf>(preview).unwrap().parent(),
        client_parent
    );
    assert!(
        client
            .world()
            .resource::<N2Entities>()
            .get_live(preview)
            .is_none()
    );
    assert_eq!(local_x(&client, client_cube), 0.0);
    assert_eq!(local_x(&host, host_cube), 0.0);
    drive_pair_until(&mut host, &mut client, |host, client| {
        local_x(host, host_cube) == transform_proposal::LIMIT
            && local_x(client, client_cube) == transform_proposal::LIMIT
    });
    let proposal = host
        .world_mut()
        .query_filtered::<Entity, With<N2TransformProposal>>()
        .single(host.world())
        .unwrap();
    assert_eq!(
        host.world()
            .resource::<N2Entities>()
            .get_live(proposal)
            .unwrap()
            .allocator(),
        1
    );
    release(&mut client, KeyCode::ArrowRight);
    drive_pair_until(&mut host, &mut client, |host, client| {
        !host.world().entities().contains(proposal) && !client.world().entities().contains(preview)
    });
    assert_eq!(local_x(&host, host_cube), transform_proposal::LIMIT);
    assert_eq!(local_x(&client, client_cube), transform_proposal::LIMIT);
}
