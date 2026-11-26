#[path = "../examples/common/scene.rs"]
mod scene;
mod support;

use bevy::{color::ColorToPacked, prelude::*};
use bevy_noodles2::prelude::*;
use support::{app, drive_pair_until, free_address};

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
