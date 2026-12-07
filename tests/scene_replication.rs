#[path = "../examples/common/scene.rs"]
mod scene;
mod support;

use bevy::{color::ColorToPacked, prelude::*};
use bevy_noodles2::prelude::*;
use support::{app, drive_pair_until, drive_three_until, free_address};

#[test]
fn example_scene_replicates_over_tcp() {
    let address = free_address();
    let mut publisher = app(
        N2SessionRole::Bookkeeper,
        N2TransportPlugin::default().with_tcp(address.clone(), "127.0.0.1:0"),
    );
    publisher.add_systems(Startup, scene::spawn_axis_scene);
    publisher.update();

    let mut client = app(
        N2SessionRole::Join {
            parent: N2ParentEndpoint::Tcp { address },
        },
        N2TransportPlugin::default(),
    );
    drive_pair_until(&mut publisher, &mut client, |_, client| {
        client.world().resource::<N2SessionStatus>().phase == N2SessionPhase::Live
    });
    let local_shapes: Vec<_> = publisher
        .world_mut()
        .query::<(Entity, &Name, &Mesh3d, &MeshMaterial3d<StandardMaterial>)>()
        .iter(publisher.world())
        .map(|(entity, name, mesh, material)| {
            (
                entity,
                name.as_str().to_owned(),
                mesh.0.clone(),
                material.0.clone(),
            )
        })
        .collect();
    assert_eq!(local_shapes.len(), 3);
    assert_eq!(
        client
            .world_mut()
            .query::<&Mesh3d>()
            .iter(client.world())
            .count(),
        3
    );

    let publisher_entities = publisher.world().resource::<N2Entities>();
    let client_entities = client.world().resource::<N2Entities>();
    let local_meshes = publisher.world().resource::<Assets<Mesh>>();
    let remote_meshes = client.world().resource::<Assets<Mesh>>();
    let remote_materials = client.world().resource::<Assets<StandardMaterial>>();
    let mut mesh_ids = std::collections::HashSet::new();
    let mut sphere = None;
    for (local, name, source_mesh, source_material) in local_shapes {
        let (translation, color) = match name.as_str() {
            "Red sphere" => (Vec3::X, [255, 0, 0, 255]),
            "Green cube" => (Vec3::Y, [0, 255, 0, 255]),
            "Blue cone" => (Vec3::Z, [0, 0, 255, 255]),
            other => panic!("unexpected example entity {other:?}"),
        };
        let id = publisher_entities.get_live(local).unwrap();
        let remote = client_entities.resolve(id.to_bits()).unwrap();
        let world = client.world();
        assert_eq!(world.get::<Name>(remote).unwrap().as_str(), name);
        assert_eq!(
            world.get::<Transform>(remote).unwrap().translation,
            translation
        );
        let mesh = &world.get::<Mesh3d>(remote).unwrap().0;
        assert!(mesh_ids.insert(mesh.id()));
        let mesh = remote_meshes.get(mesh).unwrap();
        let source_mesh = local_meshes.get(&source_mesh).unwrap();
        for attribute in [Mesh::ATTRIBUTE_POSITION, Mesh::ATTRIBUTE_NORMAL] {
            let expected = source_mesh
                .attribute(attribute)
                .expect("example geometry attribute");
            assert_eq!(mesh.attribute(attribute), Some(expected), "{name}");
        }
        assert_eq!(
            mesh.indices().unwrap().iter().collect::<Vec<_>>(),
            source_mesh.indices().unwrap().iter().collect::<Vec<_>>(),
            "{name}",
        );
        let material = &world
            .get::<MeshMaterial3d<StandardMaterial>>(remote)
            .unwrap()
            .0;
        assert_eq!(
            remote_materials
                .get(material)
                .unwrap()
                .base_color
                .to_srgba()
                .to_u8_array(),
            color
        );
        if name == "Red sphere" {
            sphere = Some((local, remote, source_material, material.clone()));
        }
    }
    assert_eq!(
        client.world().resource::<N2BatchStats>().asset_operations,
        0
    );

    // Change the native assets and components in place after the initial snapshot.
    let (local, remote, source_material, remote_material) = sphere.unwrap();
    publisher
        .world_mut()
        .get_mut::<Transform>(local)
        .unwrap()
        .translation = Vec3::X * 1.25;
    publisher
        .world_mut()
        .resource_mut::<Assets<StandardMaterial>>()
        .get_mut(&source_material)
        .unwrap()
        .base_color = Color::srgb(1.0, 1.0, 0.0);
    drive_pair_until(&mut publisher, &mut client, |_, client| {
        let world = client.world();
        world.get::<Transform>(remote).unwrap().translation == Vec3::X * 1.25
            && world
                .resource::<Assets<StandardMaterial>>()
                .get(&remote_material)
                .unwrap()
                .base_color
                .to_srgba()
                .to_u8_array()
                == [255, 255, 0, 255]
    });
    assert_eq!(
        client
            .world()
            .get::<MeshMaterial3d<StandardMaterial>>(remote)
            .unwrap()
            .0,
        remote_material
    );
}

#[test]
fn explicit_instances_replicate_through_a_snapshot_and_buffer_updates() {
    let address = free_address();
    let mut root = app(
        N2SessionRole::Bookkeeper,
        N2TransportPlugin::default().with_tcp(address.clone(), "127.0.0.1:0"),
    );
    let join = || {
        app(
            N2SessionRole::Join {
                parent: N2ParentEndpoint::Tcp {
                    address: address.clone(),
                },
            },
            N2TransportPlugin::default(),
        )
    };
    let mut publisher = join();
    drive_pair_until(&mut root, &mut publisher, |_, publisher| {
        publisher.world().resource::<N2SessionStatus>().phase == N2SessionPhase::Live
    });

    let mesh = publisher
        .world_mut()
        .resource_mut::<Assets<Mesh>>()
        .add(Cuboid::default());
    let material = publisher
        .world_mut()
        .resource_mut::<Assets<StandardMaterial>>()
        .add(Color::srgb(0.2, 0.6, 0.9));
    let instance = pack_instance(
        Vec3::X,
        Quat::IDENTITY,
        Vec3::ONE,
        Vec2::splat(0.25),
        Vec2::splat(0.5),
    );
    let count = 4_097;
    let translation = Vec3::Y * 2.0;
    let local = publisher
        .world_mut()
        .spawn((
            Mesh3d(mesh),
            InstanceMaterial3d(material),
            InstanceList::new(vec![instance; count]),
            Transform::from_translation(translation),
        ))
        .id();
    let resolve = |app: &App, id: u64| app.world().resource::<N2Entities>().resolve(id);
    let published_id = |publisher: &App| {
        publisher
            .world()
            .resource::<N2Entities>()
            .get_live(local)
            .map(|id| id.to_bits())
    };
    drive_pair_until(&mut root, &mut publisher, |root, publisher| {
        published_id(publisher)
            .and_then(|id| resolve(root, id))
            .is_some_and(|entity| root.world().get::<InstanceList>(entity).is_some())
    });
    let id = published_id(&publisher).unwrap();

    let mut late = join();
    drive_three_until(&mut root, &mut publisher, &mut late, |_, _, late| {
        late.world().resource::<N2SessionStatus>().phase == N2SessionPhase::Live
            && resolve(late, id)
                .is_some_and(|entity| late.world().get::<InstanceList>(entity).is_some())
    });
    let remote = resolve(&late, id).unwrap();
    let world = late.world();
    let instances = world.get::<InstanceList>(remote).unwrap();
    assert_eq!(instances.len(), count);
    assert_eq!(instances[0], instance);
    assert_eq!(
        world.get::<Transform>(remote).unwrap().translation,
        translation
    );
    assert!(world.get::<Mesh3d>(remote).is_some());
    let material = world.get::<InstanceMaterial3d>(remote).unwrap().0.clone();
    assert!(
        world
            .resource::<Assets<StandardMaterial>>()
            .contains(material.id())
    );
    assert!(
        world
            .get::<MeshMaterial3d<StandardMaterial>>(remote)
            .is_none()
    );
    assert!(world.resource::<N2TransportStatus>().fetched_oob_bytes >= (count * 64) as u64);

    // Same-size edits update the buffer without changing the component's view.
    let replacement = pack_instance(
        Vec3::Z,
        Quat::IDENTITY,
        Vec3::splat(3.0),
        Vec2::ZERO,
        Vec2::ONE,
    );
    publisher
        .world_mut()
        .get_mut::<InstanceList>(local)
        .unwrap()
        .set(0, replacement)
        .unwrap();
    drive_three_until(&mut root, &mut publisher, &mut late, |_, _, late| {
        late.world()
            .get::<InstanceList>(remote)
            .is_some_and(|instances| instances[0] == replacement)
    });
    assert_eq!(
        late.world().get::<InstanceList>(remote).unwrap()[1],
        instance
    );

    publisher
        .world_mut()
        .entity_mut(local)
        .remove::<InstanceList>();
    drive_three_until(&mut root, &mut publisher, &mut late, |_, _, late| {
        late.world().get::<InstanceList>(remote).is_none()
    });
    assert!(late.world().get::<InstanceMaterial3d>(remote).is_none());
    assert_eq!(
        late.world()
            .get::<MeshMaterial3d<StandardMaterial>>(remote)
            .unwrap()
            .0,
        material
    );
}

#[test]
fn world_space_text_replicates_and_renders_on_a_text_enabled_peer() {
    let address = free_address();
    let mut publisher = app(
        N2SessionRole::Bookkeeper,
        N2TransportPlugin::default().with_tcp(address.clone(), "127.0.0.1:0"),
    );
    let authored = Transform::from_xyz(1.0, 2.0, 3.0)
        .with_rotation(Quat::from_rotation_z(0.4))
        .with_scale(Vec3::new(2.0, 3.0, 1.0));
    let color = Color::srgba_u8(20, 90, 160, 180);
    let label = publisher
        .world_mut()
        .spawn((
            authored,
            N2Text::new("NOODLES\npeer", 0.2, color),
            N2Billboard::FaceCamera,
        ))
        .id();
    publisher.update();
    let id = publisher
        .world()
        .resource::<N2Entities>()
        .get_live(label)
        .unwrap();
    assert!(publisher.world().get::<Children>(label).is_none());

    let mut client = app(
        N2SessionRole::Join {
            parent: N2ParentEndpoint::Tcp { address },
        },
        N2TransportPlugin::default(),
    );
    client.add_plugins((bevy::text::TextPlugin, bevy::transform::TransformPlugin));
    let camera_rotation = Quat::from_euler(EulerRot::YXZ, 0.7, -0.3, 0.0);
    client.world_mut().spawn((
        Camera3d::default(),
        Transform::from_xyz(5.0, 6.0, 7.0).with_rotation(camera_rotation),
    ));

    drive_pair_until(&mut publisher, &mut client, |_, client| {
        let world = client.world();
        world
            .resource::<N2Entities>()
            .resolve(id.to_bits())
            .is_some_and(|entity| world.get::<Children>(entity).is_some())
    });

    let world = client.world();
    let remote = world
        .resource::<N2Entities>()
        .resolve(id.to_bits())
        .unwrap();
    assert_eq!(
        world.get::<N2Text>(remote),
        Some(&N2Text::new("NOODLES\npeer", 0.2, color))
    );
    assert_eq!(
        world.get::<N2Billboard>(remote),
        Some(&N2Billboard::FaceCamera)
    );
    let received = world.get::<Transform>(remote).unwrap();
    assert!(received.rotation.abs_diff_eq(authored.rotation, 0.001));
    assert_eq!(received.translation, authored.translation);
    assert_eq!(received.scale, authored.scale);

    let child = world.get::<Children>(remote).unwrap()[0];
    assert!(world.get::<NoN2Publish>(child).is_some());
    assert!(world.resource::<N2Entities>().get_live(child).is_none());
    let quad = *world.get::<Transform>(child).unwrap();
    assert!(quad.translation.y + quad.scale.y / 2.0 > 0.0);
    assert!(quad.translation.y - quad.scale.y / 2.0 < -0.2);
    let forward = world
        .get::<GlobalTransform>(child)
        .unwrap()
        .affine()
        .matrix3
        .z_axis;
    assert!(Vec3::from(forward).abs_diff_eq(camera_rotation * Vec3::Z, 0.001));

    let material_id = world
        .get::<MeshMaterial3d<StandardMaterial>>(child)
        .unwrap()
        .id();
    let material = world
        .resource::<Assets<StandardMaterial>>()
        .get(material_id)
        .unwrap();
    assert_eq!(material.base_color, color);
    assert!(material.unlit);
    let texture = material.base_color_texture.clone().unwrap();
    let image = world.resource::<Assets<Image>>().get(&texture).unwrap();
    assert!(
        image
            .data
            .as_ref()
            .unwrap()
            .chunks_exact(4)
            .any(|pixel| pixel[3] > 0)
    );

    publisher
        .world_mut()
        .get_mut::<N2Text>(label)
        .unwrap()
        .height = 0.4;
    publisher
        .world_mut()
        .entity_mut(label)
        .insert(N2Billboard::YAxisOnly);
    drive_pair_until(&mut publisher, &mut client, |_, client| {
        client
            .world()
            .get::<Transform>(child)
            .is_some_and(|transform| {
                transform
                    .scale
                    .xy()
                    .abs_diff_eq(quad.scale.xy() * 2.0, 0.001)
            })
            && client.world().get::<N2Billboard>(remote) == Some(&N2Billboard::YAxisOnly)
    });
    let world = client.world();
    let forward = world
        .get::<GlobalTransform>(child)
        .unwrap()
        .affine()
        .matrix3
        .z_axis;
    assert!(Vec3::from(forward).abs_diff_eq(Vec3::new(1.0, 0.0, 1.0).normalize(), 0.001));
    assert_eq!(
        world
            .resource::<Assets<StandardMaterial>>()
            .get(material_id)
            .unwrap()
            .base_color_texture,
        Some(texture)
    );

    publisher
        .world_mut()
        .entity_mut(label)
        .remove::<N2Billboard>();
    drive_pair_until(&mut publisher, &mut client, |_, client| {
        client.world().get::<N2Billboard>(remote).is_none()
    });
    let world = client.world();
    assert_eq!(
        *world.get::<GlobalTransform>(child).unwrap(),
        world
            .get::<GlobalTransform>(remote)
            .unwrap()
            .mul_transform(*world.get::<Transform>(child).unwrap()),
    );

    publisher.world_mut().entity_mut(label).remove::<N2Text>();
    drive_pair_until(&mut publisher, &mut client, |_, client| {
        client.world().get_entity(child).is_err()
    });
}
