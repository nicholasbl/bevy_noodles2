#[path = "../examples/common/gltf.rs"]
mod gltf;
mod support;

use std::path::PathBuf;

use bevy::{
    asset::{AssetPlugin, LoadContext},
    gltf::{
        GltfMaterial, GltfPlugin,
        extensions::{ErasedGltfExtensionHandler, GltfExtensionHandler, GltfExtensionHandlers},
    },
    image::{ImageAddressMode, ImageFilterMode, ImageSampler},
    pbr::gltf::standard_material_from_gltf_material,
    prelude::*,
    world_serialization::WorldSerializationPlugin,
};
use bevy_noodles2::prelude::*;
use support::{MAX_STEPS, STEP, app, drive_pair_until, free_address};

#[test]
fn gltf_publisher_replicates_the_imported_default_scene() {
    let address = free_address();
    let mut publisher = gltf_peer(
        N2SessionRole::Bookkeeper,
        N2TransportPlugin::default().with_tcp(address.clone(), "127.0.0.1:0"),
    );
    let mut meshes = publisher
        .world_mut()
        .query::<(Entity, &MeshMaterial3d<StandardMaterial>)>();
    for _ in 0..MAX_STEPS {
        publisher.update();
        if meshes.iter(publisher.world()).any(|(entity, _)| {
            publisher
                .world()
                .resource::<N2Entities>()
                .get_live(entity)
                .is_some()
        }) {
            break;
        }
        std::thread::sleep(STEP);
    }
    assert!(meshes.iter(publisher.world()).any(|(entity, _)| {
        publisher
            .world()
            .resource::<N2Entities>()
            .get_live(entity)
            .is_some()
    }));
    let mut client = app(
        N2SessionRole::Join {
            parent: N2ParentEndpoint::Tcp { address },
        },
        N2TransportPlugin::default(),
    );
    let (source, replica) = receive_scene(&mut publisher, &mut client, 0);
    let original = texture_handle(&client, replica);
    let source = texture_handle(&publisher, source);
    publisher
        .world_mut()
        .resource_mut::<Assets<Image>>()
        .get_mut(&source)
        .unwrap()
        .data
        .as_mut()
        .unwrap()[0] = 64;
    drive_pair_until(&mut publisher, &mut client, |_, client| {
        client
            .world()
            .resource::<Assets<Image>>()
            .get(&original)
            .is_some_and(|image| image.data.as_ref().unwrap()[0] == 64)
    });
    assert_eq!(texture_handle(&client, replica), original);
}

#[test]
fn gltf_client_publishes_to_its_server() {
    let address = free_address();
    let mut server = app(
        N2SessionRole::Bookkeeper,
        N2TransportPlugin::default().with_tcp(address.clone(), "127.0.0.1:0"),
    );
    server.update();
    let mut client = gltf_peer(
        N2SessionRole::Join {
            parent: N2ParentEndpoint::Tcp { address },
        },
        N2TransportPlugin::default(),
    );
    // The server must fetch both the geometry and texture from the joining
    // peer before it can apply the live content batch.
    {
        let mut delivery = client.world_mut().resource_mut::<BufferDeliverySettings>();
        delivery.geometry_inline_max = 0;
        delivery.image_inline_max = 0;
    }
    receive_scene(&mut client, &mut server, 1);
    assert_eq!(
        client.world().resource::<N2SessionStatus>().local_node,
        Some(1)
    );
    assert!(
        server
            .world()
            .resource::<N2TransportStatus>()
            .fetched_oob_bytes
            > 120
    );
}

fn gltf_peer(role: N2SessionRole, transport: N2TransportPlugin) -> App {
    let mut publisher = App::new();
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/hierarchy.gltf");
    gltf::register_files(&mut publisher, vec![fixture]).unwrap();
    publisher.insert_resource(role).add_plugins((
        MinimalPlugins,
        AssetPlugin::default(),
        WorldSerializationPlugin,
        GltfPlugin::default(),
        N2Plugin,
        transport,
    ));
    publisher.register_type::<MeshMaterial3d<StandardMaterial>>();
    publisher
        .world()
        .resource::<GltfExtensionHandlers>()
        .0
        .write_blocking()
        .push(Box::new(HeadlessGltfMaterials));
    publisher.finish();
    publisher.cleanup();
    publisher
}

fn receive_scene(publisher: &mut App, client: &mut App, owner: u32) -> (Entity, Entity) {
    let mut meshes = client.world_mut().query::<(Entity, &Mesh3d)>();
    drive_pair_until(publisher, client, |_, client| {
        client.world().resource::<N2SessionStatus>().phase == N2SessionPhase::Live
            && meshes.iter(client.world()).next().is_some()
    });
    let (entity, mesh) = meshes.single(client.world()).unwrap();
    let client_world = client.world();
    let entities = client_world.resource::<N2Entities>();
    assert_eq!(entities.get_live(entity).unwrap().allocator(), owner);
    let triangle = client_world.get::<ChildOf>(entity).unwrap().parent();
    let parent = client_world.get::<ChildOf>(triangle).unwrap().parent();
    assert_eq!(
        client_world.get::<Name>(triangle).unwrap().as_str(),
        "Imported triangle"
    );
    assert_eq!(
        client_world.get::<Name>(parent).unwrap().as_str(),
        "Imported parent"
    );
    for entity in [triangle, parent] {
        let id = client_world
            .resource::<N2Entities>()
            .get_live(entity)
            .unwrap();
        assert_eq!(id.allocator(), owner);
        let publisher_entity = publisher
            .world()
            .resource::<N2Entities>()
            .resolve(id.to_bits())
            .unwrap();
        assert_eq!(
            client_world.get::<Transform>(entity).unwrap(),
            publisher
                .world()
                .get::<Transform>(publisher_entity)
                .unwrap(),
        );
    }
    let assets = client_world.resource::<Assets<Mesh>>();
    let mesh = assets.get(&mesh.0).unwrap();
    assert_eq!(mesh.count_vertices(), 3);
    assert!(mesh.attribute(Mesh::ATTRIBUTE_NORMAL).is_some());
    let id = entities.get_live(entity).unwrap();
    let source = publisher
        .world()
        .resource::<N2Entities>()
        .resolve(id.to_bits())
        .unwrap();
    let source_mesh = &publisher.world().get::<Mesh3d>(source).unwrap().0;
    let originals = publisher.world().resource::<Assets<Mesh>>();
    for attribute in [Mesh::ATTRIBUTE_UV_0, Mesh::ATTRIBUTE_UV_1] {
        let uvs = originals
            .get(source_mesh)
            .unwrap()
            .attribute(attribute)
            .unwrap();
        assert_eq!(mesh.attribute(attribute), Some(uvs));
    }

    let texture = texture_handle(client, entity);
    let binding = client_world
        .get::<MeshMaterial3d<StandardMaterial>>(entity)
        .unwrap();
    let materials = client_world.resource::<Assets<StandardMaterial>>();
    assert_eq!(
        materials.get(&binding.0).unwrap().base_color_channel,
        bevy::mesh::UvChannel::Uv1
    );
    let images = client_world.resource::<Assets<Image>>();
    let image = images.get(&texture).unwrap();
    assert_eq!((image.width(), image.height()), (2, 1));
    assert_eq!(
        image.data.as_deref(),
        Some(&[255, 0, 0, 255, 0, 0, 255, 255][..])
    );
    let ImageSampler::Descriptor(sampler) = &image.sampler else {
        panic!("missing texture sampler");
    };
    assert_eq!(sampler.address_mode_u, ImageAddressMode::Repeat);
    assert_eq!(sampler.address_mode_v, ImageAddressMode::ClampToEdge);
    assert_eq!(sampler.mag_filter, ImageFilterMode::Nearest);
    (source, entity)
}

fn texture_handle(app: &App, entity: Entity) -> Handle<Image> {
    let world = app.world();
    let binding = world
        .get::<MeshMaterial3d<StandardMaterial>>(entity)
        .unwrap();
    world
        .resource::<Assets<StandardMaterial>>()
        .get(&binding.0)
        .unwrap()
        .base_color_texture
        .clone()
        .expect("imported base-color texture")
}

// DefaultPlugins registers the PBR glTF adapter with the renderer. Headless
// apps call Bevy's same material converter without initializing a GPU.
#[derive(Clone)]
struct HeadlessGltfMaterials;

impl GltfExtensionHandler for HeadlessGltfMaterials {
    fn dyn_clone(&self) -> Box<dyn ErasedGltfExtensionHandler> {
        Box::new(self.clone())
    }

    fn on_material(
        &mut self,
        context: &mut LoadContext<'_>,
        _: &bevy::gltf::gltf::Material,
        _: Handle<GltfMaterial>,
        material: &GltfMaterial,
        label: &str,
    ) {
        context.add_labeled_asset(
            format!("{label}/std"),
            standard_material_from_gltf_material(material),
        );
    }

    fn on_spawn_mesh_and_material(
        &mut self,
        context: &mut LoadContext<'_>,
        _: &bevy::gltf::gltf::Primitive,
        _: &bevy::gltf::gltf::Mesh,
        _: &bevy::gltf::gltf::Material,
        entity: &mut EntityWorldMut,
        label: &str,
    ) {
        entity.insert(MeshMaterial3d(
            context.get_label_handle::<StandardMaterial>(format!("{label}/std")),
        ));
    }
}
