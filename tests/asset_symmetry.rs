mod support;

use bevy::{
    asset::{Asset, Assets, Handle},
    ecs::system::RunSystemOnce,
    prelude::*,
};
use bevy_noodles2::{
    asset::{AssetTable, N2Asset},
    audio::{AUDIO_ASSET_TYPE, AudioAssets, N2Audio, N2AudioSource},
    core::{
        BufferSlice, IMAGE_ASSET_TYPE, N2Image, N2PbrMaterial, N2PbrMaterialFeatureSet,
        PBR_MATERIAL_ASSET_TYPE,
    },
    generated as wire,
    peer::replicated_asset_handle,
    prelude::*,
};
use support::{app, drive_pair_until, drive_three_until, free_address};

const PNG: &[u8] = &[
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 6, 0,
    0, 0, 31, 21, 196, 137, 0, 0, 0, 16, 73, 68, 65, 84, 120, 1, 1, 5, 0, 250, 255, 0, 255, 0, 0,
    255, 5, 0, 1, 255, 250, 92, 136, 209, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
];

fn provision<T: N2Asset>(
    table: &mut AssetTable<T>,
    assets: &mut Assets<T>,
    value: T,
) -> (N2AssetId<T>, Handle<T>) {
    let id = table.provision(assets, value).unwrap();
    (id, table.resolve(assets, id).unwrap())
}

fn asset<T: Asset>(app: &App, key: AssetTypeKey, id: u64) -> Handle<T> {
    replicated_asset_handle(app.world(), key, id).expect("mirrored asset handle")
}

#[test]
fn relayed_snapshot_preserves_native_and_protocol_assets() {
    let root_addr = free_address();
    let relay_addr = free_address();
    let mut root = app(
        N2SessionRole::Bookkeeper,
        N2TransportPlugin::default().with_tcp(root_addr.clone(), free_address()),
    );
    root.update();
    let (image, material, audio) = root
        .world_mut()
        .run_system_once(|mut buffers: N2BufferPublisher| {
            buffers
                .provision(N2Buffer::new(PNG, BufferClass::Image))
                .unwrap()
        })
        .map(|id| {
            let world = root.world_mut();
            let (image, material, view) =
                world.resource_scope(|world, mut core: Mut<CoreAssets>| {
                    let buffer = core
                        .buffers
                        .resolve(&mut world.resource_mut::<Assets<N2Buffer>>(), id)
                        .unwrap();
                    let view = BufferSlice {
                        buffer,
                        offset: 0,
                        length: PNG.len() as u64,
                    };
                    let (image_id, image) = provision(
                        &mut core.images,
                        &mut world.resource_mut::<Assets<N2Image>>(),
                        N2Image {
                            view: view.clone(),
                            flags: Default::default(),
                        },
                    );
                    let (unsupported_id, _) = provision(
                        &mut core.images,
                        &mut world.resource_mut::<Assets<N2Image>>(),
                        N2Image {
                            view: BufferSlice {
                                offset: 8,
                                length: 4,
                                ..view.clone()
                            },
                            flags: Default::default(),
                        },
                    );
                    let mut features = wire::PBRMaterialBaseFeatures::default();
                    features.set_has_color_texture(1);
                    let (_, feature_set) = provision(
                        &mut core.pbr_material_feature_sets,
                        &mut world.resource_mut::<Assets<N2PbrMaterialFeatureSet>>(),
                        N2PbrMaterialFeatureSet {
                            base: features,
                            extension: wire::MaybePBRMaterialExtendedFeatures::BaseOnly,
                        },
                    );
                    let (material_id, _) = provision(
                        &mut core.pbr_materials,
                        &mut world.resource_mut::<Assets<N2PbrMaterial>>(),
                        N2PbrMaterial {
                            feature_set,
                            base: wire::PBRMaterialBase::default(),
                            extension: wire::MaybePBRMaterialExtended::BaseOnly,
                            images: vec![image],
                        },
                    );
                    ((image_id, unsupported_id), material_id, view)
                });
            let (audio_id, audio) = world.resource_scope(|world, mut audio: Mut<AudioAssets>| {
                provision(
                    &mut audio.audio,
                    &mut world.resource_mut::<Assets<N2Audio>>(),
                    N2Audio { view },
                )
            });
            let source = world
                .spawn(N2AudioSource {
                    audio,
                    start_time: 12.0,
                    audio_time_offset: 0.0,
                    gain: 1.0,
                    playback_rate: 1.0,
                    min_distance: 1.0,
                    max_distance: 20.0,
                    playing: true,
                    looping: false,
                })
                .id();
            (image, material, (audio_id, source))
        })
        .unwrap();
    root.update();
    let source = root
        .world()
        .resource::<N2Entities>()
        .get_live(audio.1)
        .unwrap();
    let mut relay = app(
        N2SessionRole::Join {
            parent: N2ParentEndpoint::Tcp { address: root_addr },
        },
        N2TransportPlugin::default().with_tcp(relay_addr.clone(), free_address()),
    );
    drive_pair_until(&mut root, &mut relay, |_, relay| {
        relay.world().resource::<N2SessionStatus>().phase == N2SessionPhase::Live
    });
    let mut leaf = app(
        N2SessionRole::Join {
            parent: N2ParentEndpoint::Tcp {
                address: relay_addr,
            },
        },
        N2TransportPlugin::default(),
    );
    drive_three_until(&mut root, &mut relay, &mut leaf, |_, _, leaf| {
        leaf.world().resource::<N2SessionStatus>().phase == N2SessionPhase::Live
    });
    let native = asset::<Image>(&leaf, IMAGE_ASSET_TYPE, image.0.raw());
    let protocol = asset::<N2Image>(&leaf, IMAGE_ASSET_TYPE, image.0.raw());
    assert!(
        leaf.world()
            .resource::<Assets<N2Image>>()
            .contains(protocol.id())
    );
    assert!(
        replicated_asset_handle::<N2Image>(leaf.world(), IMAGE_ASSET_TYPE, image.1.raw()).is_some()
    );
    assert!(
        replicated_asset_handle::<Image>(leaf.world(), IMAGE_ASSET_TYPE, image.1.raw()).is_none()
    );
    let native_material = asset::<StandardMaterial>(&leaf, PBR_MATERIAL_ASSET_TYPE, material.raw());
    assert_eq!(
        leaf.world()
            .resource::<Assets<StandardMaterial>>()
            .get(&native_material)
            .unwrap()
            .base_color_texture
            .as_ref(),
        Some(&native)
    );
    let source_entity = leaf
        .world()
        .resource::<N2Entities>()
        .resolve(source.to_bits())
        .unwrap();
    let audio_source = leaf.world().get::<N2AudioSource>(source_entity).unwrap();
    assert_eq!(
        audio_source.audio,
        asset::<N2Audio>(&leaf, AUDIO_ASSET_TYPE, audio.0.raw())
    );
    assert!(audio_source.playing);

    root.world_mut()
        .resource_scope(|world, mut core: Mut<CoreAssets>| {
            let mut images = world.resource_mut::<Assets<N2Image>>();
            let handle = core.images.resolve(&mut images, image.0).unwrap();
            let mut value = images.get(&handle).unwrap().clone();
            value.flags.set_semantic(wire::ImageSemantic::Linear);
            core.images.replace(&mut images, image.0, value).unwrap();
        });
    drive_three_until(&mut root, &mut relay, &mut leaf, |_, _, leaf| {
        leaf.world()
            .resource::<Assets<N2Image>>()
            .get(&protocol)
            .is_some_and(|image| image.flags.semantic() == wire::ImageSemantic::Linear)
    });
    assert_eq!(
        asset::<Image>(&leaf, IMAGE_ASSET_TYPE, image.0.raw()),
        native
    );
}
