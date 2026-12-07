//! Replicated world-space text and its local Bevy rendering.
use std::io::Cursor;

use bevy::{
    asset::RenderAssetUsages,
    camera::visibility::VisibilitySystems,
    color::ColorToPacked,
    ecs::{bail, error::Result, system::SystemParam},
    image::ImageSampler,
    prelude::*,
    render::render_resource::{Extent3d, TextureDimension, TextureFormat},
    text::{
        ComputedTextBlock, FontAtlasSet, FontCx, FontHinting, FontSize, LayoutCx, LetterSpacing,
        LineHeight, PositionedGlyph, RemSize, ScaleCx, TextBounds, TextElement, TextError,
        TextLayoutInfo, TextPipeline,
    },
    transform::TransformSystems,
};

use crate::{
    component::{ComponentTypeKey, N2Component, N2ComponentAppExt, NoN2Publish},
    generated::{self, BillboardModeValue, EXTENSION_CORE, JawRead, JawWrite},
    peer::{
        IncomingDecodeContext, IncomingMirrorContext, N2IncomingAppExt, N2IncomingComponent,
        UpstreamEncodeContext,
    },
};

/// UTF-8 lettering in the entity's local XY plane, with the first baseline at the origin.
#[derive(Component, Clone, Debug, PartialEq)]
#[require(Transform, Visibility)]
pub struct N2Text {
    pub text: String,
    /// Finite, positive nominal em size in local scene units.
    pub height: f32,
    pub color: Color,
}

impl N2Text {
    pub fn new(text: impl Into<String>, height: f32, color: Color) -> Self {
        Self {
            text: text.into(),
            height,
            color,
        }
    }

    fn validate_height(height: f32) -> Result<()> {
        if !height.is_finite() || height <= 0.0 {
            bail!("world-space text height must be finite and positive");
        }
        Ok(())
    }

    fn write(&self, output: &mut Vec<u8>) -> Result<()> {
        Self::validate_height(self.height)?;
        let [r, g, b, a] = self.color.to_srgba().to_u8_array();
        generated::TextComponentView {
            color: generated::SRGBA8 { r, g, b, a },
            height: self.height,
            text: generated::TextComponentContentView(self.text.as_bytes()),
        }
        .jaw_write(output)?;
        Ok(())
    }
}

impl N2Component for N2Text {
    const TYPE: ComponentTypeKey = ComponentTypeKey::new(EXTENSION_CORE, 19);

    fn encode(&self, _world: &World, output: &mut Vec<u8>) -> Result<()> {
        self.write(output)
    }
}

struct IncomingText;

impl N2IncomingComponent for IncomingText {
    type Component = N2Text;
    const TYPE: ComponentTypeKey = N2Text::TYPE;

    fn decode(reader: &mut Cursor<&[u8]>, _context: &IncomingDecodeContext<'_>) -> Result<N2Text> {
        let wire = generated::TextComponent::jaw_read(reader)?;
        N2Text::validate_height(wire.height)?;
        let generated::SRGBA8 { r, g, b, a } = wire.color;
        Ok(N2Text::new(
            String::from_utf8(wire.text.0)?,
            wire.height,
            Color::srgba_u8(r, g, b, a),
        ))
    }

    fn mirror(source: &N2Text, _context: &IncomingMirrorContext<'_>) -> Result<N2Text> {
        Ok(source.clone())
    }

    fn encode_upstream(
        source: &N2Text,
        _context: &UpstreamEncodeContext<'_>,
        output: &mut Vec<u8>,
    ) -> Result<()> {
        source.write(output)
    }
}

/// Rendering orientation for world-space lettering.
#[derive(Component, Clone, Copy, Debug, Eq, PartialEq)]
pub enum N2Billboard {
    FaceCamera,
    YAxisOnly,
}

impl N2Billboard {
    fn write(self, output: &mut Vec<u8>) -> Result<()> {
        let mode = match self {
            Self::FaceCamera => BillboardModeValue::FaceCamera,
            Self::YAxisOnly => BillboardModeValue::YAxisOnly,
        };
        generated::BillboardComponent { mode: mode.into() }.jaw_write(output)?;
        Ok(())
    }
}

impl N2Component for N2Billboard {
    const TYPE: ComponentTypeKey = ComponentTypeKey::new(EXTENSION_CORE, 2);

    fn encode(&self, _world: &World, output: &mut Vec<u8>) -> Result<()> {
        self.write(output)
    }
}

struct IncomingBillboard;

impl N2IncomingComponent for IncomingBillboard {
    type Component = N2Billboard;
    const TYPE: ComponentTypeKey = ComponentTypeKey::new(EXTENSION_CORE, 2);

    fn decode(
        reader: &mut Cursor<&[u8]>,
        _context: &IncomingDecodeContext<'_>,
    ) -> Result<N2Billboard> {
        let wire = generated::BillboardComponent::jaw_read(reader)?;
        Ok(match wire.mode.value()? {
            BillboardModeValue::FaceCamera => N2Billboard::FaceCamera,
            BillboardModeValue::YAxisOnly => N2Billboard::YAxisOnly,
        })
    }

    fn mirror(source: &N2Billboard, _context: &IncomingMirrorContext<'_>) -> Result<N2Billboard> {
        Ok(*source)
    }

    fn encode_upstream(
        source: &N2Billboard,
        _context: &UpstreamEncodeContext<'_>,
        output: &mut Vec<u8>,
    ) -> Result<()> {
        source.write(output)
    }
}

pub(super) fn install(app: &mut App) {
    app.register_n2_component::<N2Text>()
        .register_n2_component::<N2Billboard>()
        .register_n2_incoming_component::<IncomingText>()
        .register_n2_incoming_component::<IncomingBillboard>()
        .add_systems(
            PreUpdate,
            update_labels.run_if(resource_exists::<TextPipeline>),
        )
        .add_systems(
            PostUpdate,
            orient_labels
                .after(TransformSystems::Propagate)
                .before(VisibilitySystems::CheckVisibility),
        );
}

const PIXELS_PER_EM: f32 = 64.0;
const MAX_TEXTURE_SIDE: Vec2 = Vec2::splat(4096.0);

#[derive(Component)]
struct LabelPresentation {
    source: String,
    visual: Option<LabelPresentationMesh>,
}

struct LabelPresentationMesh {
    entity: Entity,
    material: Handle<StandardMaterial>,
    center: Vec2,
    size: Vec2,
}

impl LabelPresentationMesh {
    fn transform(&self, height: f32) -> Transform {
        Transform::from_translation((self.center * height).extend(0.0))
            .with_scale((self.size * height).extend(1.0))
    }
}

#[derive(Component)]
struct LabelVisual;

#[derive(SystemParam)]
struct TextRasterizer<'w> {
    fonts: Res<'w, Assets<Font>>,
    images: ResMut<'w, Assets<Image>>,
    pipeline: ResMut<'w, TextPipeline>,
    atlas: ResMut<'w, FontAtlasSet>,
    font_cx: ResMut<'w, FontCx>,
    layout_cx: ResMut<'w, LayoutCx>,
    scale_cx: ResMut<'w, ScaleCx>,
    rem: Res<'w, RemSize>,
}

struct BakedLabel {
    image: Image,
    center: Vec2,
    size: Vec2,
}

impl TextRasterizer<'_> {
    fn bake(
        &mut self,
        entity: Entity,
        text: &str,
        computed: &mut ComputedTextBlock,
        layout: &mut TextLayoutInfo,
    ) -> std::result::Result<Option<BakedLabel>, TextError> {
        if text.is_empty() {
            return Ok(None);
        }

        let font = TextFont {
            font_size: FontSize::Px(PIXELS_PER_EM),
            ..default()
        };
        let span = TextElement::Text {
            text,
            font: &font,
            color: Color::WHITE,
            line_height: LineHeight::default(),
            letter_spacing: LetterSpacing::default(),
        };
        self.pipeline.update_buffer(
            &self.fonts,
            std::iter::once((entity, 0, span)),
            LineBreak::NoWrap,
            Justify::Left,
            TextBounds::UNBOUNDED,
            1.0,
            computed,
            &mut self.font_cx,
            &mut self.layout_cx,
            Vec2::ZERO,
            *self.rem,
        )?;
        self.pipeline.update_text_layout_info(
            layout,
            &mut self.atlas,
            &mut self.images,
            computed,
            &mut self.scale_cx,
            TextBounds::UNBOUNDED,
            Justify::Left,
            FontHinting::default(),
        )?;

        let Some(first_line) = computed.buffer().lines().next() else {
            return Ok(None);
        };
        let metrics = first_line.metrics();
        let origin = Vec2::new(metrics.inline_min_coord, metrics.baseline);
        Ok(composite_glyphs(&layout.glyphs, origin, &self.images))
    }
}

fn glyph_bounds(glyph: &PositionedGlyph) -> (Vec2, Vec2) {
    let size = glyph.atlas_info.rect.size();
    let min = (glyph.position - size * 0.5).round();
    (min, min + size)
}

fn composite_glyphs(
    glyphs: &[PositionedGlyph],
    origin: Vec2,
    images: &Assets<Image>,
) -> Option<BakedLabel> {
    if glyphs.is_empty() {
        return None;
    }
    let (mut min, mut max) = (Vec2::splat(f32::INFINITY), Vec2::splat(f32::NEG_INFINITY));
    for glyph in glyphs {
        let (glyph_min, glyph_max) = glyph_bounds(glyph);
        min = min.min(glyph_min);
        max = max.max(glyph_max);
    }
    // Leave a transparent border for the texture's linear filtering.
    min -= Vec2::ONE;
    max += Vec2::ONE;
    let size = max - min;
    let dimensions = size.min(MAX_TEXTURE_SIDE).as_uvec2();
    let scale = dimensions.as_vec2() / size;
    let mut pixels = vec![255; dimensions.x as usize * dimensions.y as usize * 4];
    for alpha in pixels.iter_mut().skip(3).step_by(4) {
        *alpha = 0;
    }

    for glyph in glyphs {
        let Some(atlas) = images.get(glyph.atlas_info.texture) else {
            continue;
        };
        let Some(source) = atlas.data.as_deref() else {
            continue;
        };
        let rect = glyph.atlas_info.rect;
        let (glyph_min, glyph_max) = glyph_bounds(glyph);
        let start = ((glyph_min - min) * scale).floor().as_uvec2();
        let end = ((glyph_max - min) * scale)
            .ceil()
            .as_uvec2()
            .min(dimensions);
        let source_origin = rect.min.as_uvec2();
        let source_size = rect.size().as_uvec2();
        for y in start.y..end.y {
            for x in start.x..end.x {
                let sample =
                    (Vec2::new(x as f32 + 0.5, y as f32 + 0.5) / scale + min - glyph_min).floor();
                if sample.cmplt(Vec2::ZERO).any() || sample.cmpge(source_size.as_vec2()).any() {
                    continue;
                }
                let sample = source_origin + sample.as_uvec2();
                let src = (sample.y * atlas.width() + sample.x) as usize * 4 + 3;
                let dst = (y * dimensions.x + x) as usize * 4 + 3;
                let alpha = u16::from(source[src]);
                pixels[dst] = (alpha + u16::from(pixels[dst]) * (255 - alpha) / 255) as u8;
            }
        }
    }

    let mut image = Image::new(
        Extent3d {
            width: dimensions.x,
            height: dimensions.y,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        pixels,
        TextureFormat::Rgba8UnormSrgb,
        RenderAssetUsages::default(),
    );
    image.sampler = ImageSampler::linear();
    let center = (min + max) * 0.5 - origin;
    Some(BakedLabel {
        image,
        center: Vec2::new(center.x, -center.y) / PIXELS_PER_EM,
        size: size / PIXELS_PER_EM,
    })
}

fn update_labels(
    mut commands: Commands,
    labels: Query<
        (Entity, Option<Ref<N2Text>>, Option<&LabelPresentation>),
        Or<(With<N2Text>, With<LabelPresentation>)>,
    >,
    visuals: Query<(), With<LabelVisual>>,
    mut rasterizer: TextRasterizer,
    mut scratch: Local<(ComputedTextBlock, TextLayoutInfo)>,
    mut quad: Local<Option<Handle<Mesh>>>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
) {
    let (computed, layout) = &mut *scratch;
    for (entity, text, presentation) in &labels {
        let text = text.filter(|text| {
            text.height.is_finite() && text.height > 0.0 && text.text.len() <= u16::MAX as usize
        });
        if let (Some(text), Some(presentation)) = (&text, presentation)
            && (!text.is_changed() || text.text == presentation.source)
        {
            match &presentation.visual {
                None => continue,
                Some(visual) if visuals.contains(visual.entity) => {
                    if text.is_changed() {
                        commands
                            .entity(visual.entity)
                            .insert(visual.transform(text.height));
                        if let Some(mut material) = materials.get_mut(&visual.material) {
                            material.base_color = text.color;
                        }
                    }
                    continue;
                }
                Some(_) => {}
            }
        }

        if let Some(presentation) = presentation {
            if let Some(visual) = &presentation.visual {
                commands.entity(visual.entity).try_despawn();
            }
            commands.entity(entity).remove::<LabelPresentation>();
        }
        let Some(text) = text else {
            continue;
        };
        let baked = match rasterizer.bake(entity, &text.text, computed, layout) {
            Ok(baked) => baked,
            Err(TextError::NoSuchFont | TextError::NoSuchFontFamily(_)) => continue,
            Err(error) => {
                warn!("Could not rasterize world-space text on {entity}: {error}");
                None
            }
        };

        let visual = baked.map(|baked| {
            let mesh = quad.get_or_insert_with(|| meshes.add(Rectangle::new(1.0, 1.0)));
            let material = materials.add(StandardMaterial {
                base_color: text.color,
                base_color_texture: Some(rasterizer.images.add(baked.image)),
                unlit: true,
                alpha_mode: AlphaMode::Blend,
                ..default()
            });
            let visual_entity = commands
                .spawn((
                    LabelVisual,
                    NoN2Publish,
                    ChildOf(entity),
                    Mesh3d(mesh.clone()),
                    MeshMaterial3d(material.clone()),
                ))
                .id();
            let visual = LabelPresentationMesh {
                entity: visual_entity,
                material,
                center: baked.center,
                size: baked.size,
            };
            commands
                .entity(visual_entity)
                .insert(visual.transform(text.height));
            visual
        });
        commands.entity(entity).insert(LabelPresentation {
            source: text.text.clone(),
            visual,
        });
    }
}

fn orient_labels(
    roots: Query<
        (
            &Transform,
            &GlobalTransform,
            Option<&ChildOf>,
            Option<&N2Billboard>,
        ),
        Without<LabelVisual>,
    >,
    parents: Query<&GlobalTransform, Without<LabelVisual>>,
    cameras: Query<(Entity, &Camera, &GlobalTransform), (With<Camera3d>, Without<LabelVisual>)>,
    mut visuals: Query<(&ChildOf, &Transform, &mut GlobalTransform), With<LabelVisual>>,
) {
    let camera = cameras
        .iter()
        .filter(|(_, camera, _)| camera.is_active)
        .max_by_key(|(entity, camera, _)| (camera.order, entity.to_bits()))
        .map(|(_, _, transform)| transform);
    for (child_of, local, mut visual) in &mut visuals {
        let Ok((root, global, parent, billboard)) = roots.get(child_of.parent()) else {
            continue;
        };
        let frame = match (camera, billboard) {
            (Some(camera), Some(mode)) => {
                let parent = parent
                    .and_then(|parent| parents.get(parent.parent()).ok())
                    .copied()
                    .unwrap_or(GlobalTransform::IDENTITY);
                let rotation = match mode {
                    N2Billboard::FaceCamera => parent.rotation().inverse() * camera.rotation(),
                    N2Billboard::YAxisOnly => {
                        let direction = parent
                            .affine()
                            .inverse()
                            .transform_point3(camera.translation())
                            - root.translation;
                        Quat::from_rotation_y(direction.x.atan2(direction.z))
                    }
                };
                parent.mul_transform(Transform { rotation, ..*root })
            }
            _ => *global,
        };
        visual.set_if_neq(frame.mul_transform(*local));
    }
}
