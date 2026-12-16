mod support;

use bevy::{ecs::system::RunSystemOnce, math::Isometry3d, prelude::*, transform::TransformPlugin};
use bevy_noodles2::{core::BufferSlice, prelude::*};
use support::{app, drive_pair_until, drive_three_until, free_address};

const TAG_PNG: &[u8] = &[
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 6, 0,
    0, 0, 31, 21, 196, 137, 0, 0, 0, 16, 73, 68, 65, 84, 120, 1, 1, 5, 0, 250, 255, 0, 255, 0, 0,
    255, 5, 0, 1, 255, 250, 92, 136, 209, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
];

#[test]
fn geographic_origin_uses_east_up_and_south_axes() {
    let origin = N2GeographicOrigin::new(0.0, 0.0, 0.0).unwrap();
    let offset = |longitude, latitude, height| {
        origin
            .resolve(&N2Geocoordinate::crs84h(longitude, latitude, height).unwrap())
            .unwrap()
            .translation
    };
    assert!((offset(0.001, 0.0, 0.0).x - 111.319).abs() < 0.01);
    assert!((offset(0.0, 0.001, 0.0).z + 110.574).abs() < 0.01);
    assert_eq!(offset(0.0, 0.0, 5.0).y, 5.0);
    assert!(
        origin
            .resolve(&N2Geocoordinate::crs84(0.0, 0.0).unwrap())
            .is_none()
    );
    assert!(N2Geocoordinate::crs84(181.0, 0.0).is_err());
    assert!(N2Geocoordinate::crs84(0.0, -91.0).is_err());
    assert!(N2Geocoordinate::crs84h(0.0, 0.0, f64::NAN).is_err());
    assert!(
        N2Geocoordinate::new(
            "OGC:CRS84h",
            N2GeocoordinatePosition::TwoDimensional([0.0, 0.0])
        )
        .is_err()
    );
}

#[test]
fn registered_placement_composes_hierarchy_and_restores_authored_transforms() {
    let mut app = app(N2SessionRole::Bookkeeper, N2TransportPlugin::default());
    app.add_plugins((TransformPlugin, N2RegistrationPlugin))
        .insert_resource(N2GeographicOrigin::new(0.0, 0.0, 0.0).unwrap());
    let authored = Transform::from_xyz(2.0, 0.0, 0.0);
    let root = app
        .world_mut()
        .spawn((N2Geocoordinate::crs84h(0.0, 0.0, 10.0).unwrap(), authored))
        .id();
    let child = app
        .world_mut()
        .spawn((ChildOf(root), Transform::from_xyz(0.0, 0.0, 3.0)))
        .id();
    app.update();
    assert_eq!(app.world().get::<Transform>(root), Some(&authored));
    assert_eq!(position(&app, root), Vec3::new(2.0, 10.0, 0.0));
    assert_eq!(position(&app, child), Vec3::new(2.0, 10.0, 3.0));

    let entity = app
        .world_mut()
        .spawn(Transform::from_xyz(0.0, 20.0, 0.0))
        .id();
    app.world_mut().entity_mut(root).insert(ChildOf(entity));
    app.update();
    assert_eq!(position(&app, child), Vec3::new(2.0, 20.0, 3.0));

    app.world_mut()
        .entity_mut(root)
        .remove::<(ChildOf, Transform)>();
    app.update();
    assert_eq!(position(&app, child), Vec3::new(0.0, 10.0, 3.0));
    assert_eq!(
        app.world().get::<Transform>(root),
        Some(&Transform::IDENTITY)
    );
    app.world_mut().entity_mut(root).remove::<N2Geocoordinate>();
    app.update();
    assert_eq!(position(&app, child), Vec3::new(0.0, 0.0, 3.0));
}

#[test]
fn registration_replicates_upstream_and_in_late_snapshots() {
    let address = free_address();
    let mut host = app(
        N2SessionRole::Bookkeeper,
        N2TransportPlugin::default().with_tcp(address.clone(), "127.0.0.1:0"),
    );
    let connect = || {
        app(
            N2SessionRole::Join {
                parent: N2ParentEndpoint::Tcp {
                    address: address.clone(),
                },
            },
            N2TransportPlugin::default(),
        )
    };
    let mut publisher = connect();
    drive_pair_until(&mut host, &mut publisher, |_, publisher| {
        publisher.world().resource::<N2SessionStatus>().phase == N2SessionPhase::Live
    });

    let image = publish_reference_image(publisher.world_mut());
    assert!(N2WorldTag::new(image, 0.0, 0.3).is_err());
    let tag = N2WorldTag::new(image, 0.2, 0.3).unwrap();
    let coordinate = N2Geocoordinate::crs84h(12.345_678_901, -43.21, 750.5).unwrap();
    let tag_root = publisher
        .world_mut()
        .spawn((tag, Transform::from_xyz(0.0, 2.0, 0.0)))
        .id();
    let geo_root = publisher.world_mut().spawn(coordinate.clone()).id();
    assert_eq!(tag.reference_image(publisher.world()), Some(TAG_PNG));
    drive_pair_until(&mut publisher, &mut host, |publisher, host| {
        remote(publisher, host, tag_root)
            .and_then(|entity| host.world().get::<N2WorldTag>(entity))
            .is_some_and(|received| {
                received == &tag && received.reference_image(host.world()) == Some(TAG_PNG)
            })
    });

    let mut observer = connect();
    observer.add_plugins((TransformPlugin, N2RegistrationPlugin));
    drive_three_until(
        &mut host,
        &mut publisher,
        &mut observer,
        |_, publisher, observer| {
            remote(publisher, observer, geo_root)
                .and_then(|entity| observer.world().get::<N2Geocoordinate>(entity))
                == Some(&coordinate)
        },
    );
    let observed = remote(&publisher, &observer, tag_root).unwrap();
    let observed_tag = observer.world().get::<N2WorldTag>(observed).unwrap();
    assert_eq!(*observed_tag, tag);
    assert_eq!(
        observed_tag.reference_image(observer.world()),
        Some(TAG_PNG)
    );

    let track_pose = |observer: &mut App| {
        observer
            .world_mut()
            .resource_mut::<N2RegistrationPoses>()
            .set(
                observed,
                Isometry3d::new(Vec3::X, Quat::from_rotation_z(std::f32::consts::FRAC_PI_2)),
            );
        observer.update();
    };
    track_pose(&mut observer);
    assert!(position(&observer, observed).abs_diff_eq(-Vec3::X, 1e-5));
    observer.update();
    assert_eq!(position(&observer, observed), Vec3::Y * 2.0);

    observer.world_mut().entity_mut(observed).insert(coordinate);
    track_pose(&mut observer);
    assert_eq!(position(&observer, observed), Vec3::Y * 2.0);
    observer
        .world_mut()
        .entity_mut(observed)
        .remove::<N2Geocoordinate>();

    let resized = N2WorldTag::new(image, 0.4, 0.6).unwrap();
    publisher.world_mut().entity_mut(tag_root).insert(resized);
    drive_three_until(
        &mut host,
        &mut publisher,
        &mut observer,
        |_, _, observer| observer.world().get::<N2WorldTag>(observed) == Some(&resized),
    );
    publisher
        .world_mut()
        .entity_mut(tag_root)
        .remove::<N2WorldTag>();
    drive_three_until(
        &mut host,
        &mut publisher,
        &mut observer,
        |_, _, observer| observer.world().get::<N2WorldTag>(observed).is_none(),
    );
}

fn publish_reference_image(world: &mut World) -> N2AssetId<N2Image> {
    let buffer = world
        .run_system_once(|mut buffers: N2BufferPublisher| {
            buffers
                .provision(N2Buffer::new(TAG_PNG, BufferClass::Image))
                .unwrap()
        })
        .unwrap();
    world.resource_scope(|world, mut core: Mut<CoreAssets>| {
        let buffer = core
            .buffers
            .resolve(&mut world.resource_mut::<Assets<N2Buffer>>(), buffer)
            .unwrap();
        core.images
            .provision(
                &mut world.resource_mut::<Assets<N2Image>>(),
                N2Image {
                    view: BufferSlice {
                        buffer,
                        offset: 0,
                        length: TAG_PNG.len() as u64,
                    },
                    flags: Default::default(),
                },
            )
            .unwrap()
    })
}

fn remote(publisher: &App, receiver: &App, source: Entity) -> Option<Entity> {
    let id = publisher
        .world()
        .resource::<N2Entities>()
        .get_live(source)?;
    receiver
        .world()
        .resource::<N2Entities>()
        .resolve(id.to_bits())
}

fn position(app: &App, entity: Entity) -> Vec3 {
    app.world()
        .get::<GlobalTransform>(entity)
        .unwrap()
        .translation()
}
