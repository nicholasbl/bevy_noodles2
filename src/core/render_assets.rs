use bevy::{
    color::Color,
    image::{
        CompressedImageFormats, Image, ImageAddressMode, ImageFilterMode, ImageSampler,
        ImageSamplerBorderColor, ImageSamplerDescriptor, ImageType,
    },
    mesh::UvChannel,
    pbr::StandardMaterial,
    prelude::AlphaMode,
    render::render_resource::Face,
};

use crate::peer::replicated_asset_handle;

fn init_render_asset_storage(app: &mut App) {
    if !app.world().contains_resource::<Assets<Image>>() {
        app.init_asset::<Image>();
    }
    if !app.world().contains_resource::<Assets<StandardMaterial>>() {
        app.init_asset::<StandardMaterial>();
    }
    app.add_systems(bevy::prelude::Update, refresh_render_dependencies);
}

fn refresh_render_dependencies(
    world: &mut World,
    mut buffers: bevy::prelude::Local<bevy::ecs::message::MessageCursor<AssetEvent<N2Buffer>>>,
    mut images: bevy::prelude::Local<bevy::ecs::message::MessageCursor<AssetEvent<N2Image>>>,
) {
    let dirty_buffers: HashSet<_> = buffers
        .read(world.resource())
        .filter_map(|event| match *event {
            AssetEvent::Modified { id } => Some(id),
            _ => None,
        })
        .collect();
    let mut dirty_images: HashSet<_> = images
        .read(world.resource())
        .filter_map(|event| match *event {
            AssetEvent::Modified { id } => Some(id),
            _ => None,
        })
        .collect();
    if !dirty_buffers.is_empty() {
        dirty_images.extend(world.resource::<Assets<N2Image>>().iter().filter_map(
            |(id, image)| {
                dirty_buffers
                    .contains(&image.view.buffer.id())
                    .then_some(id)
            },
        ));
        crate::peer::refresh_asset_projections::<IncomingImageCodec>(world, |image| {
            dirty_buffers.contains(&image.view.buffer.id())
        });
    }
    if !dirty_images.is_empty() {
        crate::peer::refresh_asset_projections::<IncomingMaterialCodec>(world, |material| {
            material
                .images
                .iter()
                .any(|image| dirty_images.contains(&image.id()))
        });
    }
}

fn project_asset<T: Asset>(
    world: &mut World,
    value: Result<T>,
    previous: Option<UntypedHandle>,
) -> Option<UntypedHandle> {
    let mut assets = world.resource_mut::<Assets<T>>();
    match value {
        Ok(value) => match previous {
            Some(handle) => {
                let id = handle.clone().typed::<T>().id();
                if let Err(error) = assets.insert(id, value) {
                    bevy::log::warn!(
                        "NOODLES2 could not update {}: {error}",
                        std::any::type_name::<T>()
                    );
                }
                Some(handle)
            }
            None => Some(assets.add(value).untyped()),
        },
        Err(error) => {
            bevy::log::warn!(
                "NOODLES2 could not project {}: {error}",
                std::any::type_name::<T>()
            );
            // Keep the handle reserved so a later supported revision uses the same ID.
            if let Some(handle) = &previous {
                assets.remove(handle.clone().typed::<T>().id());
            }
            previous
        }
    }
}

struct IncomingImageCodec;

impl N2IncomingAsset for IncomingImageCodec {
    type Asset = N2Image;
    const TYPE: AssetTypeKey = IMAGE_ASSET_TYPE;

    fn decode(
        reader: &mut Cursor<&[u8]>,
        context: &mut IncomingAssetDecodeContext<'_>,
    ) -> Result<N2Image> {
        let value = generated::ImageAsset::jaw_read(reader)?;
        Ok(N2Image {
            view: BufferSlice::from_wire(value.view, context)?,
            flags: value.flags,
        })
    }

    fn project(
        world: &mut World,
        value: &N2Image,
        previous: Option<UntypedHandle>,
    ) -> Option<UntypedHandle> {
        let image = decode_native_image(world, value);
        project_asset(world, image, previous)
    }

    fn remove_projection(world: &mut World, handle: UntypedHandle) {
        world
            .resource_mut::<Assets<Image>>()
            .remove(handle.typed::<Image>().id());
    }
}

fn decode_native_image(world: &World, image: &N2Image) -> Result<Image> {
    let buffer = world
        .resource::<Assets<N2Buffer>>()
        .get(&image.view.buffer)
        .context("image buffer is unavailable")?;
    let start = usize::try_from(image.view.offset)?;
    let end = start
        .checked_add(usize::try_from(image.view.length)?)
        .context("image buffer range overflow")?;
    let bytes = buffer
        .bytes()
        .get(start..end)
        .context("image buffer range is out of bounds")?;
    let extension = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "png"
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        "jpeg"
    } else {
        bail!("unsupported encoded image format");
    };
    let address = |mode: generated::ImageAddressMode| -> Result<ImageAddressMode> {
        use generated::ImageAddressModeValue::*;
        Ok(match mode.value()? {
            ClampToEdge => ImageAddressMode::ClampToEdge,
            Repeat => ImageAddressMode::Repeat,
            MirroredRepeat => ImageAddressMode::MirrorRepeat,
            ClampToBorder => bail!("clamp-to-border requires optional GPU support"),
        })
    };
    let filter = |mode: generated::ImageFilterMode| {
        if mode == generated::ImageFilterMode::Linear {
            ImageFilterMode::Linear
        } else {
            ImageFilterMode::Nearest
        }
    };
    let flags = image.flags;
    let sampler = ImageSamplerDescriptor {
        address_mode_u: address(flags.address_mode_u())?,
        address_mode_v: address(flags.address_mode_v())?,
        address_mode_w: address(flags.address_mode_w())?,
        mag_filter: filter(flags.mag_filter()),
        min_filter: filter(flags.min_filter()),
        mipmap_filter: filter(flags.mipmap_filter()),
        border_color: None::<ImageSamplerBorderColor>,
        ..Default::default()
    };
    Ok(Image::from_buffer(
        bytes,
        ImageType::Extension(extension),
        CompressedImageFormats::NONE,
        flags.semantic() == generated::ImageSemantic::SRGB,
        ImageSampler::Descriptor(sampler),
        RenderAssetUsages::default(),
    )?)
}

struct IncomingMaterialFeatureSetCodec;

impl N2IncomingAsset for IncomingMaterialFeatureSetCodec {
    type Asset = N2PbrMaterialFeatureSet;
    const TYPE: AssetTypeKey = PBR_MATERIAL_FEATURE_SET_ASSET_TYPE;

    fn decode(
        reader: &mut Cursor<&[u8]>,
        _: &mut IncomingAssetDecodeContext<'_>,
    ) -> Result<Self::Asset> {
        let value = generated::PBRMaterialFeatureSetAsset::jaw_read(reader)?;
        Ok(N2PbrMaterialFeatureSet {
            base: value.base,
            extension: value.extension,
        })
    }
}

struct IncomingMaterialCodec;

impl N2IncomingAsset for IncomingMaterialCodec {
    type Asset = N2PbrMaterial;
    const TYPE: AssetTypeKey = PBR_MATERIAL_ASSET_TYPE;

    fn decode(
        reader: &mut Cursor<&[u8]>,
        context: &mut IncomingAssetDecodeContext<'_>,
    ) -> Result<Self::Asset> {
        let value = generated::PBRMaterialAsset::jaw_read(reader)?;
        let feature_set = context
            .handle(PBR_MATERIAL_FEATURE_SET_ASSET_TYPE, value.feature_set.id.id)
            .context("material references an unavailable feature set")?;
        let images = value
            .table
            .0
            .into_iter()
            .map(|id| {
                context
                    .handle(IMAGE_ASSET_TYPE, id.id.id)
                    .context("material references an unavailable image")
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(N2PbrMaterial {
            feature_set,
            base: value.base,
            extension: value.extension,
            images,
        })
    }

    fn project(
        world: &mut World,
        value: &N2PbrMaterial,
        previous: Option<UntypedHandle>,
    ) -> Option<UntypedHandle> {
        let material = decode_native_material(world, value);
        // Keep a binding even when this revision cannot be rendered. The same
        // handle can acquire a native value on a later supported revision.
        let previous = previous.or_else(|| {
            material.is_err().then(|| {
                world
                    .resource::<Assets<StandardMaterial>>()
                    .reserve_handle()
                    .untyped()
            })
        });
        project_asset(world, material, previous)
    }

    fn remove_projection(world: &mut World, handle: UntypedHandle) {
        world
            .resource_mut::<Assets<StandardMaterial>>()
            .remove(handle.typed::<StandardMaterial>().id());
    }
}

fn decode_native_material(world: &World, material: &N2PbrMaterial) -> Result<StandardMaterial> {
    let features = world
        .resource::<Assets<N2PbrMaterialFeatureSet>>()
        .get(&material.feature_set)
        .context("material feature set is unavailable")?;
    if !matches!(
        (&features.extension, &material.extension),
        (
            MaybePBRMaterialExtendedFeatures::BaseOnly,
            MaybePBRMaterialExtended::BaseOnly
        )
    ) {
        bail!("extended PBR material projection is unsupported");
    }
    let flags = features.base;
    let base = material.base;
    let normalized = |value| f32::from(value) / 65535.0;
    let cull_mode = match flags.culling().value()? {
        generated::FaceCullingValue::Front => Some(Face::Front),
        generated::FaceCullingValue::Back => Some(Face::Back),
        generated::FaceCullingValue::None => None,
    };
    let alpha_mode = match flags.alpha().value()? {
        generated::AlphaModeValue::Opaque => AlphaMode::Opaque,
        generated::AlphaModeValue::Mask => AlphaMode::Mask(normalized(base.alpha_cutoff.value)),
        generated::AlphaModeValue::Blend => AlphaMode::Blend,
        generated::AlphaModeValue::Premultiplied => AlphaMode::Premultiplied,
    };
    let texture = |enabled: bool, reference: generated::TextureReference| -> Result<_> {
        if !enabled {
            return Ok((None, UvChannel::Uv0));
        }
        let image = material
            .images
            .get(usize::from(reference.image_id()))
            .context("invalid material texture index")?;
        let channel = match reference.channel() {
            0 => UvChannel::Uv0,
            1 => UvChannel::Uv1,
            _ => bail!("invalid material UV channel"),
        };
        let id = crate::peer::replicated_asset_id(world, IMAGE_ASSET_TYPE, image)
            .context("material image is unavailable")?;
        let native = replicated_asset_handle::<Image>(world, IMAGE_ASSET_TYPE, id)
            .context("material texture has no native projection")?;
        Ok((Some(native), channel))
    };
    let (base_color_texture, base_color_channel) =
        texture(flags.has_color_texture() != 0, base.color_map)?;
    let lit = flags.unlit() == 0;
    let (metallic_roughness_texture, metallic_roughness_channel) =
        texture(lit && flags.has_rm_texture() != 0, base.rm_map)?;
    let (occlusion_texture, occlusion_channel) =
        texture(lit && flags.has_occ_texture() != 0, base.occ_map)?;
    let (normal_map_texture, normal_map_channel) =
        texture(lit && flags.has_normal_map() != 0, base.normal_map)?;
    let color = base.base_color;
    Ok(StandardMaterial {
        base_color: Color::srgba_u8(color.r, color.g, color.b, color.a),
        perceptual_roughness: normalized(base.roughness.value),
        metallic: normalized(base.metallic.value),
        ior: 1.0 + 4.0 * normalized(base.ior),
        unlit: flags.unlit() != 0,
        fog_enabled: flags.fog_disabled() == 0,
        alpha_mode,
        cull_mode,
        // Match peers that light both faces when the material renders both.
        double_sided: cull_mode.is_none(),
        base_color_texture,
        base_color_channel,
        metallic_roughness_texture,
        metallic_roughness_channel,
        occlusion_texture,
        occlusion_channel,
        normal_map_texture,
        normal_map_channel,
        ..Default::default()
    })
}
