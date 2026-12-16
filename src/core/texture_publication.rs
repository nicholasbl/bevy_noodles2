use bevy::render::render_resource::{TextureDimension, TextureFormat};
use image::{ExtendedColorType, ImageEncoder, codecs::png::PngEncoder};

struct PublishedTexture {
    buffer: N2AssetId<N2Buffer>,
    image: N2AssetId<N2Image>,
    handle: Handle<N2Image>,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum MaterialTextureKind {
    Color,
    Linear,
    FlippedNormal,
}

type MaterialTextureKey = (AssetId<Image>, MaterialTextureKind);

#[derive(Resource, Default)]
struct BevyTexturePublicationCache {
    entries: HashMap<MaterialTextureKey, Option<PublishedTexture>>,
    dirty: HashSet<AssetId<Image>>,
    used: HashSet<MaterialTextureKey>,
}

#[derive(SystemParam)]
struct NativeTextures<'w, 's> {
    events: MessageReader<'w, 's, AssetEvent<Image>>,
    source: Res<'w, Assets<Image>>,
    cache: ResMut<'w, BevyTexturePublicationCache>,
    buffers: ResMut<'w, Assets<N2Buffer>>,
    images: ResMut<'w, Assets<N2Image>>,
    settings: Res<'w, BufferDeliverySettings>,
    oob: Option<ResMut<'w, OOBAssetResource>>,
    payloads: Option<ResMut<'w, Assets<OOBPayload>>>,
}

impl NativeTextures<'_, '_> {
    fn begin_frame(&mut self) {
        self.cache.used.clear();
        self.cache
            .dirty
            .extend(self.events.read().filter_map(|event| match *event {
                AssetEvent::Added { id }
                | AssetEvent::Modified { id }
                | AssetEvent::Removed { id } => Some(id),
                _ => None,
            }));
    }

    fn prepare(
        &mut self,
        id: AssetId<Image>,
        kind: MaterialTextureKind,
        core: &mut CoreAssets,
    ) -> Result<Option<Handle<N2Image>>> {
        let key = (id, kind);
        let first_user = self.cache.used.insert(key);
        if first_user && (self.cache.dirty.contains(&id) || !self.cache.entries.contains_key(&key)) {
            let prepared = self
                .source
                .get(id)
                .and_then(|image| match encode_texture(image, kind) {
                    Ok(value) => Some(value),
                    Err(error) => {
                        bevy::log::warn!(
                            "NOODLES2 could not publish {kind:?} texture {id:?}: {error}"
                        );
                        None
                    }
                });
            let previous = self.cache.entries.get(&key).and_then(Option::as_ref);
            let entry = if let Some((bytes, flags)) = prepared {
                let length = u64::try_from(bytes.len())?;
                let mut buffer = N2Buffer::new(bytes, BufferClass::Image);
                prepare_buffer(
                    &mut buffer,
                    &self.settings,
                    self.oob.as_deref_mut().zip(self.payloads.as_deref_mut()),
                )?;
                let buffer_id = if let Some(old) = previous {
                    core.buffers
                        .replace(&mut self.buffers, old.buffer, buffer)?;
                    old.buffer
                } else {
                    core.buffers.provision(&mut self.buffers, buffer)?
                };
                let buffer = core
                    .buffers
                    .resolve(&mut self.buffers, buffer_id)
                    .context("resolving a published texture buffer")?;
                let image = N2Image {
                    view: BufferSlice {
                        buffer,
                        offset: 0,
                        length,
                    },
                    flags,
                };
                let image_id = if let Some(old) = previous {
                    core.images.replace(&mut self.images, old.image, image)?;
                    old.image
                } else {
                    core.images.provision(&mut self.images, image)?
                };
                let handle = core
                    .images
                    .resolve(&mut self.images, image_id)
                    .context("resolving a published texture")?;
                Some(PublishedTexture {
                    buffer: buffer_id,
                    image: image_id,
                    handle,
                })
            } else {
                if let Some(entry) = previous {
                    core.images.delete(entry.image)?;
                    core.buffers.delete(entry.buffer)?;
                }
                None
            };
            self.cache.entries.insert(key, entry);
        }
        Ok(self
            .cache
            .entries
            .get(&key)
            .and_then(|entry| entry.as_ref().map(|entry| entry.handle.clone())))
    }

    fn finish_frame(&mut self, core: &mut CoreAssets) -> Result<()> {
        let cache = &mut *self.cache;
        let mut result = Ok(());
        cache.entries.retain(|id, entry| {
            if cache.used.contains(id) {
                return true;
            }
            if let Some(entry) = entry {
                let deleted = core
                    .images
                    .delete(entry.image)
                    .and_then(|_| core.buffers.delete(entry.buffer));
                if deleted.is_err() {
                    result = deleted;
                }
            }
            false
        });
        cache.dirty.clear();
        result
    }
}

fn encode_texture(image: &Image, kind: MaterialTextureKind) -> Result<(Vec<u8>, ImageFlags)> {
    let descriptor = &image.texture_descriptor;
    if descriptor.dimension != TextureDimension::D2 || descriptor.size.depth_or_array_layers != 1 {
        bail!("material textures must be 2D with a single layer");
    }
    let (color_type, semantic) = match (kind, descriptor.format) {
        (MaterialTextureKind::Color, TextureFormat::Rgba8UnormSrgb) => {
            (ExtendedColorType::Rgba8, generated::ImageSemantic::SRGB)
        }
        (MaterialTextureKind::Linear | MaterialTextureKind::FlippedNormal, TextureFormat::Rgba8Unorm) => {
            (ExtendedColorType::Rgba8, generated::ImageSemantic::Linear)
        }
        (MaterialTextureKind::Linear | MaterialTextureKind::FlippedNormal, TextureFormat::Rgba16Unorm) => {
            (ExtendedColorType::Rgba16, generated::ImageSemantic::Linear)
        }
        _ => bail!("unsupported pixel format {:?} for {kind:?} material texture", descriptor.format),
    };
    let width = descriptor.size.width;
    let height = descriptor.size.height;
    let pixel_size = usize::from(color_type.bits_per_pixel() / 8);
    let length = usize::try_from(u64::from(width) * u64::from(height))?
        .checked_mul(pixel_size)
        .context("texture size exceeds addressable memory")?;
    let bytes = image
        .data
        .as_deref()
        .and_then(|data| data.get(..length))
        .context("texture needs CPU-side pixel data")?;
    let default_sampler = ImageSamplerDescriptor::linear();
    let sampler = match &image.sampler {
        ImageSampler::Default => &default_sampler,
        ImageSampler::Descriptor(sampler) => sampler,
    };
    let address_mode = |mode| -> Result<_> {
        Ok(match mode {
            ImageAddressMode::ClampToEdge => generated::ImageAddressMode::ClampToEdge,
            ImageAddressMode::Repeat => generated::ImageAddressMode::Repeat,
            ImageAddressMode::MirrorRepeat => generated::ImageAddressMode::MirroredRepeat,
            ImageAddressMode::ClampToBorder => bail!("clamp-to-border textures are unsupported"),
        })
    };
    let filter = |mode| match mode {
        ImageFilterMode::Nearest => generated::ImageFilterMode::Nearest,
        ImageFilterMode::Linear => generated::ImageFilterMode::Linear,
    };
    let flags = generated::ImageFlagsUnpack {
        address_mode_u: address_mode(sampler.address_mode_u)?,
        address_mode_v: address_mode(sampler.address_mode_v)?,
        address_mode_w: address_mode(sampler.address_mode_w)?,
        border_color: generated::ImageSamplerBorderColor::TransparentBlack,
        mag_filter: filter(sampler.mag_filter),
        min_filter: filter(sampler.min_filter),
        mipmap_filter: filter(sampler.mipmap_filter),
        semantic,
    }
    .into();
    let mut flipped;
    let bytes = if kind == MaterialTextureKind::FlippedNormal {
        flipped = bytes.to_vec();
        // Invert every byte of the green channel. For 16-bit UNORM this
        // computes 65535 - green while preserving the native byte order.
        let channel_size = pixel_size / 4;
        for pixel in flipped.chunks_exact_mut(pixel_size) {
            for byte in &mut pixel[channel_size..channel_size * 2] {
                *byte = !*byte;
            }
        }
        &flipped
    } else {
        bytes
    };
    let mut png = Vec::new();
    PngEncoder::new(&mut png).write_image(bytes, width, height, color_type)?;
    Ok((png, flags))
}
