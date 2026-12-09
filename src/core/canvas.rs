//! Core SVG canvas assets, components, and Bevy world-space presentation.
use std::io::Cursor;

use bevy::{
    asset::{AssetApp, RenderAssetUsages},
    camera::visibility::VisibilitySystems,
    ecs::{bail, error::Result},
    image::ImageSampler,
    prelude::*,
    render::render_resource::{Extent3d, TextureDimension, TextureFormat},
    transform::TransformSystems,
};
use bytes::Bytes;
use resvg::{tiny_skia, usvg};

use super::{BUFFER_ASSET_TYPE, CoreAssets, N2Buffer, N2Image};
use crate::{
    asset::{AssetTable, AssetTypeKey, N2Asset, N2AssetId},
    component::{ComponentTypeKey, N2Component, N2ComponentAppExt, NoN2Publish},
    entity::N2Entity,
    generated::{self as wire, EXTENSION_CORE, JawRead, JawWrite},
    peer::{
        IncomingAssetDecodeContext, IncomingDecodeContext, IncomingMirrorContext, N2IncomingAppExt,
        N2IncomingAsset, N2IncomingAssetAppExt, N2IncomingComponent, UpstreamEncodeContext,
        replicated_asset_handle, replicated_asset_id,
    },
};

pub const SVG_ASSET_TYPE: AssetTypeKey = AssetTypeKey::new(EXTENSION_CORE, wire::CORE_ASSET_SVG);

/// SVG document stored in a byte range of a Core buffer.
#[derive(Asset, TypePath, Clone, Debug)]
pub struct N2Svg(pub wire::SVGAsset);

impl N2Svg {
    pub fn from_buffer(buffer: N2AssetId<N2Buffer>, offset: u64, length: u64) -> Self {
        Self(wire::SVGAsset {
            view: wire::BufferView {
                asset_id: wire::BufferAssetID {
                    id: wire::AssetID { id: buffer.raw() },
                },
                offset,
                length,
            },
        })
    }

    fn validate(&self) -> Result<()> {
        shared_id(self.0.view.asset_id.id.id)?;
        Ok(())
    }
}

impl N2Asset for N2Svg {
    const TYPE: AssetTypeKey = SVG_ASSET_TYPE;

    fn encode(&self, _: &World, output: &mut Vec<u8>) -> Result<()> {
        self.validate()?;
        self.0.jaw_write(output)?;
        Ok(())
    }
}

impl N2IncomingAsset for N2Svg {
    type Asset = Self;
    const TYPE: AssetTypeKey = SVG_ASSET_TYPE;

    fn decode(reader: &mut Cursor<&[u8]>, _: &mut IncomingAssetDecodeContext<'_>) -> Result<Self> {
        let svg = Self(wire::SVGAsset::jaw_read(reader)?);
        svg.validate()?;
        Ok(svg)
    }
}

fn shared_id(raw: u64) -> Result<()> {
    if (raw >> 32) as u32 == wire::LOCAL_ALLOCATOR {
        bail!("replicated canvas references a peer-local ID");
    }
    Ok(())
}

// The canvas references remain protocol IDs so they can outlive missing dependencies.
macro_rules! canvas_component {
    ($name:ident, $wire:ident, $tag:ident) => {
        #[derive(Component, Clone, Debug, PartialEq)]
        pub struct $name(pub wire::$wire);

        impl N2Component for $name {
            const TYPE: ComponentTypeKey = ComponentTypeKey::new(EXTENSION_CORE, wire::$tag);

            fn encode(&self, _: &World, output: &mut Vec<u8>) -> Result<()> {
                self.write(output)
            }
        }

        impl N2IncomingComponent for $name {
            type Component = Self;
            const TYPE: ComponentTypeKey = <Self as N2Component>::TYPE;

            fn decode(reader: &mut Cursor<&[u8]>, _: &IncomingDecodeContext<'_>) -> Result<Self> {
                let value = Self(wire::$wire::jaw_read(reader)?);
                value.validate()?;
                Ok(value)
            }

            fn mirror(source: &Self, _: &IncomingMirrorContext<'_>) -> Result<Self> {
                Ok(source.clone())
            }

            fn encode_upstream(
                source: &Self,
                _: &UpstreamEncodeContext<'_>,
                output: &mut Vec<u8>,
            ) -> Result<()> {
                source.write(output)
            }
        }

        impl $name {
            fn write(&self, output: &mut Vec<u8>) -> Result<()> {
                self.validate()?;
                self.0.jaw_write(output)?;
                Ok(())
            }
        }
    };
}

canvas_component!(N2Canvas, CanvasComponent, CORE_COMP_CANVAS);
canvas_component!(
    N2CanvasImageBindings,
    CanvasImageBindingsComponent,
    CORE_COMP_CANVAS_IMAGE_BINDINGS
);
canvas_component!(
    N2CanvasHitBounds,
    CanvasHitBoundsComponent,
    CORE_COMP_CANVAS_HIT_BOUNDS
);
canvas_component!(
    N2PreferredCanvas,
    PreferredCanvasComponent,
    CORE_COMP_PREFERRED_CANVAS
);
canvas_component!(
    N2CanvasWorldPlacement,
    CanvasWorldPlacementComponent,
    CORE_COMP_CANVAS_WORLD_PLACEMENT
);

impl N2Canvas {
    pub fn inline(svg: impl Into<Vec<u8>>) -> Self {
        Self(wire::CanvasComponent::Inline(wire::InlineCanvasSVG(
            svg.into(),
        )))
    }

    pub fn asset(svg: N2AssetId<N2Svg>) -> Self {
        Self(wire::CanvasComponent::Asset(wire::SVGAssetID {
            id: wire::AssetID { id: svg.raw() },
        }))
    }

    fn validate(&self) -> Result<()> {
        match &self.0 {
            wire::CanvasComponent::Inline(svg) if svg.0.len() > u16::MAX as usize => {
                bail!("inline SVG exceeds the 65535-byte limit");
            }
            wire::CanvasComponent::Asset(svg) => shared_id(svg.id.id)?,
            _ => {}
        }
        Ok(())
    }
}

impl N2CanvasImageBindings {
    pub fn new<'a>(images: impl IntoIterator<Item = (&'a str, N2AssetId<N2Image>)>) -> Self {
        Self(wire::CanvasImageBindingsComponent(
            images
                .into_iter()
                .map(|(name, image)| wire::CanvasImageBinding {
                    name: wire::CanvasImageName(name.as_bytes().to_vec()),
                    image: wire::ImageAssetID {
                        id: wire::AssetID { id: image.raw() },
                    },
                })
                .collect(),
        ))
    }

    fn validate(&self) -> Result<()> {
        let mut names = std::collections::HashSet::new();
        for binding in &self.0.0 {
            let name = binding.name.0.as_slice();
            if name.is_empty()
                || name.len() > u8::MAX as usize
                || !name
                    .iter()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
                || !names.insert(name)
            {
                bail!("invalid or duplicate canvas image binding name");
            }
            shared_id(binding.image.id.id)?;
        }
        Ok(())
    }
}

impl N2CanvasHitBounds {
    pub fn new(min: Vec2, max: Vec2) -> Self {
        Self(wire::CanvasHitBoundsComponent {
            min: wire::Vec2 { x: min.x, y: min.y },
            max: wire::Vec2 { x: max.x, y: max.y },
        })
    }

    fn validate(&self) -> Result<()> {
        let min = Vec2::new(self.0.min.x, self.0.min.y);
        let max = Vec2::new(self.0.max.x, self.0.max.y);
        if !min.is_finite() || !max.is_finite() || !min.cmplt(max).all() {
            bail!("canvas hit bounds must be finite and nonempty");
        }
        Ok(())
    }
}

impl N2PreferredCanvas {
    pub fn new(canvas: N2Entity) -> Self {
        Self(wire::PreferredCanvasComponent {
            canvas: wire::EntityID {
                id: canvas.to_bits(),
            },
        })
    }

    fn validate(&self) -> Result<()> {
        shared_id(self.0.canvas.id)
    }
}

impl N2CanvasWorldPlacement {
    pub fn new(world_units_per_canvas_unit: f32) -> Self {
        Self(wire::CanvasWorldPlacementComponent {
            world_units_per_canvas_unit,
        })
    }

    fn validate(&self) -> Result<()> {
        let scale = self.0.world_units_per_canvas_unit;
        if !scale.is_finite() || scale <= 0.0 {
            bail!("canvas world scale must be finite and positive");
        }
        Ok(())
    }
}

pub(super) fn install(app: &mut App) {
    app.init_asset::<N2Svg>()
        .register_n2_incoming_asset::<N2Svg>()
        .register_n2_component::<N2Canvas>()
        .register_n2_component::<N2CanvasImageBindings>()
        .register_n2_component::<N2CanvasHitBounds>()
        .register_n2_component::<N2PreferredCanvas>()
        .register_n2_component::<N2CanvasWorldPlacement>()
        .register_n2_incoming_component::<N2Canvas>()
        .register_n2_incoming_component::<N2CanvasImageBindings>()
        .register_n2_incoming_component::<N2CanvasHitBounds>()
        .register_n2_incoming_component::<N2PreferredCanvas>()
        .register_n2_incoming_component::<N2CanvasWorldPlacement>();
}

pub(super) fn install_renderer(app: &mut App) {
    app.init_resource::<CanvasVisibilityMask>().add_systems(
        PostUpdate,
        (
            update_panels.before(TransformSystems::Propagate),
            restore_canvas_visibility.before(VisibilitySystems::VisibilityPropagate),
            hide_canvas_contents
                .after(VisibilitySystems::VisibilityPropagate)
                .after(crate::code::CodeSystems::VisibilityOverrides)
                .before(VisibilitySystems::CheckVisibility),
        ),
    );
}

// Presentation limits do not constrain replication or snapshots.
const MAX_SVG_BYTES: u64 = 4 * 1024 * 1024;
const MAX_RASTER_SIDE: f32 = 2048.0;
const MAX_BOUND_IMAGE_PIXELS: u64 = 16 * 1024 * 1024;

#[derive(PartialEq)]
struct CanvasInput {
    svg: Bytes,
    images: Vec<(String, Bytes)>,
}

#[derive(Component)]
struct CanvasPanel {
    input: CanvasInput,
    visual: Option<(Entity, Vec2)>,
}

#[derive(Component)]
struct CanvasPanelVisual;

#[derive(Resource, Default)]
struct CanvasVisibilityMask(Vec<Entity>);

fn restore_canvas_visibility(world: &mut World) {
    world.resource_scope(|world, mut mask: Mut<CanvasVisibilityMask>| {
        for entity in mask.0.drain(..) {
            if let Some(mut visibility) = world.get_mut::<InheritedVisibility>(entity) {
                *visibility.bypass_change_detection() = InheritedVisibility::VISIBLE;
            }
        }
    });
}

fn hide_canvas_contents(world: &mut World) {
    if world
        .query_filtered::<(), With<N2Canvas>>()
        .iter(world)
        .next()
        .is_none()
    {
        return;
    }
    world.resource_scope(|world, mut mask: Mut<CanvasVisibilityMask>| {
        let mut drawables = world.query_filtered::<(
            Entity, &InheritedVisibility, Option<&CanvasPanelVisual>,
        ), With<Mesh3d>>();
        mask.0.extend(
            drawables
                .iter(world)
                .filter_map(|(entity, visible, panel)| {
                    (visible.get()
                        && if panel.is_some() {
                            has_hidden_ancestor(world, entity)
                        } else {
                            has_canvas_ancestor(world, entity)
                        })
                    .then_some(entity)
                }),
        );
        for &entity in &mask.0 {
            *world
                .get_mut::<InheritedVisibility>(entity)
                .expect("drawable with visibility")
                .bypass_change_detection() = InheritedVisibility::HIDDEN;
        }
    });
}

fn has_hidden_ancestor(world: &World, entity: Entity) -> bool {
    any_ancestor(world, entity, |ancestor| {
        world.get::<Visibility>(ancestor) == Some(&Visibility::Hidden)
    })
}

fn lookup<'a, T: N2Asset>(world: &'a World, table: &AssetTable<T>, raw: u64) -> Option<&'a T> {
    let id = table
        .storage_id(raw)
        .or_else(|| replicated_asset_handle::<T>(world, T::TYPE, raw).map(|handle| handle.id()))?;
    world.resource::<Assets<T>>().get(id)
}

fn slice_buffer(buffer: &N2Buffer, offset: u64, length: u64) -> Option<Bytes> {
    let start = usize::try_from(offset).ok()?;
    let end = usize::try_from(offset.checked_add(length)?).ok()?;
    let bytes = buffer.bytes();
    (end <= bytes.len()).then(|| bytes.slice(start..end))
}

fn input(world: &World, entity: Entity, canvas: &N2Canvas) -> Option<CanvasInput> {
    let core = world.resource::<CoreAssets>();
    let svg = match &canvas.0 {
        wire::CanvasComponent::Inline(svg) => world
            .get::<CanvasPanel>(entity)
            .map(|panel| &panel.input.svg)
            .filter(|bytes| bytes.as_ref() == svg.0.as_slice())
            .cloned()
            .unwrap_or_else(|| Bytes::copy_from_slice(&svg.0)),
        wire::CanvasComponent::Asset(asset) => {
            let view = lookup(world, &core.svgs, asset.id.id)?.0.view;
            if view.length > MAX_SVG_BYTES {
                return None;
            }
            let buffer = lookup(world, &core.buffers, view.asset_id.id.id)?;
            slice_buffer(buffer, view.offset, view.length)?
        }
    };
    let images = world
        .get::<N2CanvasImageBindings>(entity)
        .into_iter()
        .flat_map(|bindings| &bindings.0.0)
        .filter_map(|binding| {
            let name = std::str::from_utf8(&binding.name.0).ok()?;
            let image = lookup(world, &core.images, binding.image.id.id)?;
            // A locally deleted buffer may still have a strong handle in the image asset.
            let handle = &image.view.buffer;
            if core.buffers.id_for(handle).is_none()
                && replicated_asset_id(world, BUFFER_ASSET_TYPE, handle).is_none()
            {
                return None;
            }
            let buffer = world.resource::<Assets<N2Buffer>>().get(handle)?;
            let bytes = slice_buffer(buffer, image.view.offset, image.view.length)?;
            Some((name.to_owned(), bytes))
        })
        .collect();
    Some(CanvasInput { svg, images })
}

fn has_canvas_ancestor(world: &World, entity: Entity) -> bool {
    any_ancestor(world, entity, |ancestor| {
        world.get::<N2Canvas>(ancestor).is_some()
    })
}

fn any_ancestor(world: &World, entity: Entity, mut predicate: impl FnMut(Entity) -> bool) -> bool {
    let mut current = entity;
    for _ in 0..world.entities().len() {
        let Some(parent) = world.get::<ChildOf>(current) else {
            return false;
        };
        current = parent.parent();
        if predicate(current) {
            return true;
        }
    }
    true
}

fn panel_transform(size: Vec2, world_scale: f32) -> Transform {
    let size = size * world_scale;
    Transform::from_translation((size * 0.5).extend(0.0)).with_scale(size.extend(1.0))
}

fn update_panels(world: &mut World, mut quad: Local<Option<Handle<Mesh>>>) {
    let entities: Vec<_> = world
        .query_filtered::<Entity, Or<(With<N2Canvas>, With<CanvasPanel>)>>()
        .iter(world)
        .collect();
    for entity in entities {
        let desired = world
            .get::<N2Canvas>(entity)
            .zip(world.get::<N2CanvasWorldPlacement>(entity))
            .filter(|(_, placement)| {
                placement.validate().is_ok() && !has_canvas_ancestor(world, entity)
            })
            .and_then(|(canvas, placement)| {
                Some((
                    input(world, entity, canvas)?,
                    placement.0.world_units_per_canvas_unit,
                ))
            });

        if let Some((input, scale)) = &desired
            && let Some(previous) = world.get::<CanvasPanel>(entity)
            && previous.input == *input
        {
            if let Some((visual, size)) = previous.visual {
                if let Some(mut transform) = world.get_mut::<Transform>(visual) {
                    transform.set_if_neq(panel_transform(size, *scale));
                    continue;
                }
            } else {
                continue;
            }
        }

        if let Some(previous) = world.entity_mut(entity).take::<CanvasPanel>()
            && let Some((visual, _)) = previous.visual
        {
            world.despawn(visual);
        }

        let Some((input, scale)) = desired else {
            continue;
        };
        let visual = rasterize(&input).map(|(image, size)| {
            let texture = world.resource_mut::<Assets<Image>>().add(image);
            let mesh = quad.get_or_insert_with(|| {
                world
                    .resource_mut::<Assets<Mesh>>()
                    .add(Rectangle::new(1.0, 1.0))
            });
            let material = world
                .resource_mut::<Assets<StandardMaterial>>()
                .add(StandardMaterial {
                    unlit: true,
                    base_color_texture: Some(texture),
                    alpha_mode: AlphaMode::Blend,
                    ..default()
                });
            // Identity transform and inherited visibility are sufficient when these are absent on the wire.
            let mut root = world.entity_mut(entity);
            root.entry::<Transform>().or_default();
            root.entry::<Visibility>().or_default();
            let visual = world
                .spawn((
                    CanvasPanelVisual,
                    NoN2Publish,
                    ChildOf(entity),
                    Mesh3d(mesh.clone()),
                    MeshMaterial3d(material),
                    panel_transform(size, scale),
                ))
                .id();
            (visual, size)
        });
        world
            .entity_mut(entity)
            .insert(CanvasPanel { input, visual });
    }
}

fn bound_image(bytes: &Bytes) -> Option<usvg::ImageKind> {
    let format = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        image::ImageFormat::Png
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        image::ImageFormat::Jpeg
    } else {
        return None;
    };
    let (w, h) = image::ImageReader::with_format(Cursor::new(bytes), format)
        .into_dimensions()
        .ok()?;
    if u64::from(w) * u64::from(h) > MAX_BOUND_IMAGE_PIXELS {
        return None;
    }
    let data = std::sync::Arc::new(bytes.to_vec());
    match format {
        image::ImageFormat::Png => Some(usvg::ImageKind::PNG(data)),
        image::ImageFormat::Jpeg => Some(usvg::ImageKind::JPEG(data)),
        _ => None,
    }
}

fn rasterize(input: &CanvasInput) -> Option<(Image, Vec2)> {
    let source = std::str::from_utf8(&input.svg).ok()?;
    let doc = roxmltree::Document::parse(source).ok()?;
    let root = doc.root_element();
    if !root.has_tag_name(("http://www.w3.org/2000/svg", "svg")) {
        return None;
    }
    let view_box: svgtypes::ViewBox = root.attribute("viewBox")?.parse().ok()?;
    let size = Vec2::new(view_box.w as f32, view_box.h as f32);
    if !size.is_finite()
        || size.min_element() <= 0.0
        || !view_box.x.is_finite()
        || !view_box.y.is_finite()
    {
        return None;
    }

    let pixels = (size / size.max_element() * MAX_RASTER_SIDE)
        .round()
        .max(Vec2::ONE);
    // Override author-specified CSS pixel dimensions with the logical viewBox dimensions.
    let mut source = source.to_owned();
    let mut viewport_attrs: Vec<_> = root
        .attributes()
        .filter(|attr| {
            attr.namespace().is_none()
                && matches!(attr.name(), "width" | "height" | "preserveAspectRatio")
        })
        .map(|attr| attr.range())
        .collect();
    viewport_attrs.sort_unstable_by_key(|range| std::cmp::Reverse(range.start));
    for range in viewport_attrs {
        source.replace_range(range, "");
    }
    let start = root.range().start + 1;
    let after_name =
        source[start..].find(|c: char| c.is_ascii_whitespace() || c == '/' || c == '>')? + start;
    source.insert_str(
        after_name,
        &format!(
            " width=\"{}\" height=\"{}\" preserveAspectRatio=\"none\"",
            pixels.x, pixels.y,
        ),
    );

    let images: std::collections::HashMap<_, _> = input
        .images
        .iter()
        .filter_map(|(name, data)| Some((name.as_str(), bound_image(data)?)))
        .collect();
    // Only admitted NOODLES2 bindings are resolved. Disable usvg's default file and data URL resolvers.
    let options = usvg::Options {
        image_href_resolver: usvg::ImageHrefResolver {
            resolve_data: Box::new(|_, _, _| None),
            resolve_string: Box::new(|href, _| {
                images.get(href.strip_prefix("noodles-image:")?).cloned()
            }),
        },
        ..default()
    };
    let tree = usvg::Tree::from_str(&source, &options).ok()?;
    let mut pixmap = tiny_skia::Pixmap::new(pixels.x as u32, pixels.y as u32)?;
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(
            pixels.x / tree.size().width(),
            pixels.y / tree.size().height(),
        ),
        &mut pixmap.as_mut(),
    );
    // tiny-skia returns premultiplied sRGB. Bevy linearizes the texture before blending.
    let data = pixmap
        .pixels()
        .iter()
        .flat_map(|pixel| {
            let rgba = pixel.demultiply();
            [rgba.red(), rgba.green(), rgba.blue(), rgba.alpha()]
        })
        .collect();
    let mut image = Image::new(
        Extent3d {
            width: pixmap.width(),
            height: pixmap.height(),
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        data,
        TextureFormat::Rgba8UnormSrgb,
        RenderAssetUsages::RENDER_WORLD,
    );
    image.sampler = ImageSampler::linear();
    Some((image, size))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{N2Plugin, peer::N2SessionRole};

    #[test]
    fn svg_raster_uses_viewbox_and_only_draws_named_images() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="40" viewBox="-10 5 20 10">
            <rect x="-10" y="5" width="20" height="10" fill="#334455"/>
            <image x="-10" y="5" width="10" height="10" href="noodles-image:badge"/>
            <image x="0" y="5" width="10" height="10" href="noodles-image:unbound"/>
        </svg>"##;
        let mut png = Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(1, 1, image::Rgba([210, 90, 30, 255]))
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let (image, size) = rasterize(&CanvasInput {
            svg: Bytes::from_static(svg),
            images: vec![("badge".into(), png.into_inner().into())],
        })
        .unwrap();
        assert_eq!(size, Vec2::new(20.0, 10.0));
        assert_eq!((image.width(), image.height()), (2048, 1024));
        let data = image.data.as_ref().unwrap();
        let at = |x: usize| {
            let offset = (512 * 2048 + x) * 4;
            &data[offset..offset + 4]
        };
        assert_eq!(at(512), [210, 90, 30, 255]);
        assert_eq!(at(1536), [0x33, 0x44, 0x55, 255]);
    }

    #[test]
    fn world_panel_reuses_texture_on_placement_changes_and_drops_it_on_invalid_source() {
        let mut app = App::new();
        app.insert_resource(N2SessionRole::Bookkeeper).add_plugins((
            MinimalPlugins,
            AssetPlugin::default(),
            N2Plugin,
        ));
        install_renderer(&mut app);
        let canvas = app
            .world_mut()
            .spawn((
                N2Canvas::inline(
                    br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="10 10 40 20"/>"#
                        .as_slice(),
                ),
                N2CanvasWorldPlacement::new(0.25),
            ))
            .id();
        app.update();
        let (visual, _) = app
            .world()
            .get::<CanvasPanel>(canvas)
            .unwrap()
            .visual
            .unwrap();
        let local = app.world().get::<Transform>(visual).unwrap();
        assert_eq!(local.translation, Vec3::new(5.0, 2.5, 0.0));
        assert_eq!(local.scale, Vec3::new(10.0, 5.0, 1.0));
        assert!(app.world().get::<NoN2Publish>(visual).is_some());

        app.world_mut()
            .entity_mut(canvas)
            .insert(N2CanvasWorldPlacement::new(0.5));
        app.update();
        assert_eq!(
            app.world()
                .get::<CanvasPanel>(canvas)
                .unwrap()
                .visual
                .unwrap()
                .0,
            visual
        );
        assert_eq!(
            app.world().get::<Transform>(visual).unwrap().scale,
            Vec3::new(20.0, 10.0, 1.0)
        );

        app.world_mut()
            .entity_mut(canvas)
            .insert(N2Canvas::inline(b"<svg/>".as_slice()));
        app.update();
        assert!(
            app.world()
                .get::<CanvasPanel>(canvas)
                .unwrap()
                .visual
                .is_none()
        );
        assert!(app.world().get_entity(visual).is_err());
    }
}
