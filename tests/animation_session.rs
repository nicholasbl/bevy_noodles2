#[allow(dead_code)]
#[path = "../examples/common/interaction_demo.rs"]
mod interaction_demo;
#[path = "../examples/common/looping_animation.rs"]
mod looping_animation;
mod support;

use bevy::{prelude::*, transform::TransformPlugin};
use bevy_noodles2::prelude::*;
use support::{MAX_STEPS, STEP, app, drive_pair_until, free_address};

#[test]
fn late_join_samples_the_running_clip_without_republishing_its_pose() {
    let address = free_address();
    let mut host = app(
        N2SessionRole::Bookkeeper,
        N2TransportPlugin::default().with_tcp(address.clone(), "127.0.0.1:0"),
    );
    host.add_plugins(TransformPlugin);
    interaction_demo::install(&mut host);
    looping_animation::install(&mut host);
    host.update();
    host.update();
    let (animated, animator) = host
        .world_mut()
        .query::<(Entity, &N2Animator)>()
        .single(host.world())
        .unwrap();
    let start = animator.0[0].start_time;
    let entity_id = host
        .world()
        .resource::<N2Entities>()
        .get_live(animated)
        .unwrap();
    for _ in 0..MAX_STEPS {
        host.update();
        if phase(&host, start) >= 0.6 {
            break;
        }
        std::thread::sleep(STEP);
    }
    assert!(phase(&host, start) >= 0.6);

    let mut client = app(
        N2SessionRole::Join {
            parent: N2ParentEndpoint::Tcp { address },
        },
        N2TransportPlugin::default(),
    );
    client
        .add_plugins((TransformPlugin, N2RegistrationPlugin))
        .insert_resource(N2GeographicOrigin::new(0.0, 0.0, 0.0).unwrap());
    drive_pair_until(&mut host, &mut client, |_, client| {
        client.world().resource::<N2SessionStatus>().phase == N2SessionPhase::Live
    });
    let remote = client
        .world()
        .resource::<N2Entities>()
        .resolve(entity_id.to_bits())
        .unwrap();
    assert!(client.world().get::<N2Animator>(remote).is_some());
    assert!(
        height(&client, remote) > 0.55,
        "client restarted the clip from its first key"
    );
    assert_pose_matches(&host, &client, animated, remote);

    let old = height(&client, remote);
    drive_pair_until(&mut host, &mut client, |_, client| {
        (height(client, remote) - old).abs() > 0.12
    });
    assert_pose_matches(&host, &client, animated, remote);
    assert_eq!(
        host.world().get::<Transform>(animated).unwrap().translation,
        Vec3::X
    );
    assert_eq!(
        client.world().get::<Transform>(remote).unwrap().translation,
        Vec3::X
    );
    assert_eq!(
        client
            .world()
            .resource::<N2BatchStats>()
            .modified_components,
        0
    );

    host.world_mut()
        .entity_mut(animated)
        .insert(N2Geocoordinate::crs84h(0.0, 0.0, 10.0).unwrap());
    drive_pair_until(&mut host, &mut client, |host, client| {
        let expected = height(host, animated) + 10.0;
        (height(client, remote) - expected).abs() < 0.15
    });
    assert_eq!(
        client.world().get::<Transform>(remote).unwrap().translation,
        Vec3::X
    );

    host.world_mut().entity_mut(animated).remove::<N2Animator>();
    drive_pair_until(&mut host, &mut client, |host, client| {
        host.world().get::<N2Animator>(animated).is_none()
            && client.world().get::<N2Animator>(remote).is_none()
            && height(host, animated) == 0.0
            && height(client, remote) == 10.0
    });
}

fn phase(app: &App, start: f64) -> f64 {
    (app.world().resource::<N2SessionClock>().seconds().unwrap() - start)
        .rem_euclid(looping_animation::DURATION)
}

fn height(app: &App, entity: Entity) -> f32 {
    app.world()
        .get::<GlobalTransform>(entity)
        .unwrap()
        .translation()
        .y
}

fn assert_pose_matches(host: &App, client: &App, animated: Entity, remote: Entity) {
    let publisher = height(host, animated);
    let receiver = height(client, remote);
    assert!(
        (publisher - receiver).abs() < 0.15,
        "host height {publisher}, client height {receiver}"
    );
}
