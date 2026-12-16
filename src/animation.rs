//! Core clip playback. The native evaluator supports Float3 translation tracks
//! with step or linear interpolation. Other channels remain in replicated assets.

use std::io::Cursor;

use bevy::{
    ecs::{
        change_detection::Tick,
        error::{ContextExt, Result},
    },
    platform::collections::{HashMap, HashSet},
    prelude::*,
    transform::TransformSystems,
};

use crate::{
    asset::AssetTypeKey,
    component::{ComponentTypeKey, N2Component, N2ComponentAppExt},
    core::{
        ANIM_SAMPLER_ASSET_TYPE, ANIMATION_ASSET_TYPE, AssetAnimationChannel, AssetAnimationTarget,
        BufferSlice, ComponentAnimationChannel, CoreAssets, N2AnimSampler, N2Animation, N2Buffer,
    },
    entity::N2Entities,
    generated::{self as wire, JawRead, JawWrite},
    peer::{
        IncomingAssetDecodeContext, IncomingDecodeContext, IncomingMirrorContext, N2IncomingAppExt,
        N2IncomingAsset, N2IncomingAssetAppExt, N2IncomingComponent, N2SessionClock,
        N2SessionPhase, N2SessionStatus, UpstreamEncodeContext, replicated_asset_id,
    },
};

#[derive(Clone, Debug)]
pub struct N2AnimLayer {
    pub animation: Handle<N2Animation>,
    pub start_time: f64,
    pub clip_time_offset: f64,
    pub speed: f32,
    pub weight: f32,
    pub loop_mode: wire::AnimLoopMode,
    pub is_additive: bool,
}

/// Session-timed layers applied as local presentation. The authored
/// `Transform` stays separate from the sampled `GlobalTransform`.
#[derive(Component, Clone, Debug, Default)]
pub struct N2Animator(pub Vec<N2AnimLayer>);

impl N2Animator {
    fn encode_layers(
        &self,
        mut id_for: impl FnMut(&Handle<N2Animation>) -> Option<u64>,
        output: &mut Vec<u8>,
    ) -> Result<()> {
        let layers = self
            .0
            .iter()
            .map(|layer| {
                let id =
                    id_for(&layer.animation).context("animator references an unpublished clip")?;
                Ok(wire::AnimLayer {
                    animation: wire::AnimationAssetID {
                        id: wire::AssetID { id },
                    },
                    start_time: layer.start_time,
                    clip_time_offset: layer.clip_time_offset,
                    speed: layer.speed,
                    weight: layer.weight,
                    loop_mode: layer.loop_mode,
                    is_additive: layer.is_additive.into(),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        wire::AnimatorComponent {
            layers: wire::AnimLayerList(layers),
        }
        .jaw_write(output)?;
        Ok(())
    }
}

impl N2Component for N2Animator {
    const TYPE: ComponentTypeKey =
        ComponentTypeKey::new(wire::EXTENSION_CORE, wire::CORE_COMP_ANIMATOR);

    fn encode(&self, world: &World, output: &mut Vec<u8>) -> Result<()> {
        let core = world.resource::<CoreAssets>();
        self.encode_layers(
            |handle| {
                core.animations
                    .id_for(handle)
                    .map(|id| id.raw())
                    .or_else(|| replicated_asset_id(world, ANIMATION_ASSET_TYPE, handle))
            },
            output,
        )
    }
}

impl N2IncomingComponent for N2Animator {
    type Component = Self;
    const TYPE: ComponentTypeKey = <Self as N2Component>::TYPE;

    fn decode(reader: &mut Cursor<&[u8]>, context: &IncomingDecodeContext<'_>) -> Result<Self> {
        let value = wire::AnimatorComponent::jaw_read(reader)?;
        let layers = value
            .layers
            .0
            .into_iter()
            .map(|layer| {
                Ok(N2AnimLayer {
                    animation: context
                        .asset(ANIMATION_ASSET_TYPE, layer.animation.id.id)
                        .context("animator references an unavailable clip")?,
                    start_time: layer.start_time,
                    clip_time_offset: layer.clip_time_offset,
                    speed: layer.speed,
                    weight: layer.weight,
                    loop_mode: layer.loop_mode,
                    is_additive: layer.is_additive.try_get()?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Self(layers))
    }

    fn mirror(source: &Self, context: &IncomingMirrorContext<'_>) -> Result<Self> {
        let mut value = source.clone();
        for layer in &mut value.0 {
            layer.animation = context
                .asset(&layer.animation)
                .context("mirroring an unavailable clip")?;
        }
        Ok(value)
    }

    fn encode_upstream(
        source: &Self,
        context: &UpstreamEncodeContext<'_>,
        output: &mut Vec<u8>,
    ) -> Result<()> {
        source.encode_layers(
            |handle| {
                context
                    .asset(handle)
                    .filter(|(kind, _)| *kind == ANIMATION_ASSET_TYPE)
                    .map(|(_, id)| id)
            },
            output,
        )
    }
}

struct IncomingSampler;

impl N2IncomingAsset for IncomingSampler {
    type Asset = N2AnimSampler;
    const TYPE: AssetTypeKey = ANIM_SAMPLER_ASSET_TYPE;

    fn decode(
        reader: &mut Cursor<&[u8]>,
        context: &mut IncomingAssetDecodeContext<'_>,
    ) -> Result<Self::Asset> {
        let value = wire::AnimSamplerAsset::jaw_read(reader)?;
        Ok(N2AnimSampler {
            input: BufferSlice::from_wire(value.input, context)?,
            output: BufferSlice::from_wire(value.output, context)?,
            interpolation: value.interpolation,
            value_type: value.value_type,
            keyframe_count: value.keyframe_count,
        })
    }
}

struct IncomingClip;

impl N2IncomingAsset for IncomingClip {
    type Asset = N2Animation;
    const TYPE: AssetTypeKey = ANIMATION_ASSET_TYPE;

    fn decode(
        reader: &mut Cursor<&[u8]>,
        context: &mut IncomingAssetDecodeContext<'_>,
    ) -> Result<Self::Asset> {
        let value = wire::AnimationAsset::jaw_read(reader)?;
        let samplers = value
            .samplers
            .0
            .iter()
            .map(|sampler| {
                context
                    .handle(ANIM_SAMPLER_ASSET_TYPE, sampler.id.id)
                    .context("clip references an unavailable sampler")
            })
            .collect::<Result<Vec<_>>>()?;
        let component_channels = value
            .component_channels
            .0
            .into_iter()
            .map(|channel| {
                if !context.contains_entity(channel.target.entity.id) {
                    return Err("clip references an unavailable entity".into());
                }
                Ok(ComponentAnimationChannel {
                    sampler: channel.sampler,
                    target: channel.target,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let asset_channels = value
            .asset_channels
            .0
            .into_iter()
            .map(|channel| {
                let target = channel.target;
                let asset = target.asset;
                let asset_type =
                    AssetTypeKey::new(asset.asset_type.extension.id, asset.asset_type.identifier);
                let handle = context
                    .untyped_handle(asset_type, asset.asset_id.id)
                    .context("clip references an unavailable asset")?;
                Ok(AssetAnimationChannel {
                    sampler: channel.sampler,
                    target: AssetAnimationTarget {
                        asset_type,
                        handle,
                        member_index: target.member_index,
                        sub_index: target.sub_index,
                    },
                })
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(N2Animation {
            samplers,
            component_channels,
            asset_channels,
            duration_seconds: value.duration_seconds,
        })
    }
}

#[derive(SystemSet, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum AnimationPresentation {
    Apply,
    Restore,
}

pub(crate) fn install(app: &mut App) {
    app.register_n2_incoming_asset::<IncomingSampler>()
        .register_n2_incoming_asset::<IncomingClip>()
        .register_n2_component::<N2Animator>()
        .register_n2_incoming_component::<N2Animator>()
        .init_resource::<Presentation>()
        .add_systems(
            PostUpdate,
            apply_translation
                .in_set(AnimationPresentation::Apply)
                .before(TransformSystems::Propagate),
        )
        .add_systems(
            PostUpdate,
            restore_authored_translation
                .in_set(AnimationPresentation::Restore)
                .after(TransformSystems::Propagate),
        );
}

#[derive(Resource, Default)]
struct Presentation {
    animated: HashSet<Entity>,
    previous: HashSet<Entity>,
    restore: Vec<(Entity, Vec3, Tick)>,
}

#[derive(Default)]
struct Translation {
    sum: Vec3,
    weight: f32,
    additive: Vec3,
}

fn apply_translation(
    session: Res<N2SessionStatus>,
    clock: Res<N2SessionClock>,
    entities: Res<N2Entities>,
    animators: Query<&N2Animator>,
    clips: Res<Assets<N2Animation>>,
    samplers: Res<Assets<N2AnimSampler>>,
    buffers: Res<Assets<N2Buffer>>,
    mut transforms: Query<&mut Transform>,
    mut presentation: ResMut<Presentation>,
    mut samples: Local<HashMap<Entity, Translation>>,
) {
    let presentation = &mut *presentation;
    std::mem::swap(&mut presentation.animated, &mut presentation.previous);
    presentation.animated.clear();
    if let Some(seconds) = clock
        .seconds()
        .filter(|_| session.phase == N2SessionPhase::Live)
    {
        for animator in &animators {
            samples.clear();
            for layer in &animator.0 {
                if !layer.weight.is_finite() || layer.weight <= 0.0 {
                    continue;
                }
                let Some(clip) = clips.get(&layer.animation) else {
                    continue;
                };
                let Some(time) = clip_time(layer, seconds, clip.duration_seconds) else {
                    continue;
                };
                for channel in &clip.component_channels {
                    let path = channel.target;
                    if path.component_id.extension.id != wire::EXTENSION_CORE
                        || path.component_id.identifier != wire::CORE_COMP_TRANSFORM
                        || path.member_index != 0
                        || path.sub_index != 0
                    {
                        continue;
                    }
                    let Some(entity) = entities.resolve(path.entity.id) else {
                        continue;
                    };
                    let Some(sampler) = clip
                        .samplers
                        .get(usize::from(channel.sampler))
                        .and_then(|id| samplers.get(id))
                    else {
                        continue;
                    };
                    let Some(value) = sample_translation(sampler, &buffers, time) else {
                        continue;
                    };
                    let result = samples.entry(entity).or_default();
                    if layer.is_additive {
                        result.additive += value * layer.weight;
                    } else {
                        result.sum += value * layer.weight;
                        result.weight += layer.weight;
                    }
                }
            }
            for (&entity, sample) in samples.iter() {
                if presentation.animated.contains(&entity) {
                    continue;
                }
                let Ok(mut transform) = transforms.get_mut(entity) else {
                    continue;
                };
                let base = transform.translation;
                let value = if sample.weight > 0.0 {
                    sample.sum / sample.weight
                } else {
                    base
                };
                let value = value + sample.additive;
                if !value.is_finite() {
                    continue;
                }
                presentation.animated.insert(entity);
                presentation
                    .restore
                    .push((entity, base, transform.last_changed()));
                transform.translation = value;
            }
        }
    }
    // If an animator disappears, propagate the authored transform once more.
    for entity in presentation.previous.difference(&presentation.animated) {
        if let Ok(mut transform) = transforms.get_mut(*entity) {
            presentation
                .restore
                .push((*entity, transform.translation, transform.last_changed()));
            transform.set_changed();
        }
    }
}

fn restore_authored_translation(
    mut transforms: Query<&mut Transform>,
    mut presentation: ResMut<Presentation>,
) {
    for (entity, base, tick) in presentation.restore.drain(..) {
        if let Ok(mut transform) = transforms.get_mut(entity) {
            transform.bypass_change_detection().translation = base;
            transform.set_last_changed(tick);
        }
    }
}

fn clip_time(layer: &N2AnimLayer, seconds: f64, duration: f64) -> Option<f32> {
    let time = (seconds - layer.start_time) * f64::from(layer.speed) + layer.clip_time_offset;
    if !time.is_finite() || !duration.is_finite() || duration <= 0.0 {
        return None;
    }
    let time = match layer.loop_mode.value().ok()? {
        wire::AnimLoopModeValue::Loop => time.rem_euclid(duration),
        wire::AnimLoopModeValue::Clamp => time.clamp(0.0, duration),
        wire::AnimLoopModeValue::PingPong => {
            let cycle = time.rem_euclid(2.0 * duration);
            cycle.min(2.0 * duration - cycle)
        }
    };
    Some(time as f32)
}

fn view<'a>(slice: &BufferSlice, buffers: &'a Assets<N2Buffer>) -> Option<&'a [u8]> {
    let start = usize::try_from(slice.offset).ok()?;
    let end = start.checked_add(usize::try_from(slice.length).ok()?)?;
    buffers.get(&slice.buffer)?.bytes().get(start..end)
}

fn sample_translation(
    sampler: &N2AnimSampler,
    buffers: &Assets<N2Buffer>,
    time: f32,
) -> Option<Vec3> {
    if sampler.value_type != wire::AnimationValueType::Float3
        || !matches!(
            sampler.interpolation,
            wire::AnimInterpolation::Step | wire::AnimInterpolation::Linear
        )
    {
        return None;
    }
    let times = view(&sampler.input, buffers)?.as_chunks::<4>();
    let values = view(&sampler.output, buffers)?.as_chunks::<12>();
    let count = usize::try_from(sampler.keyframe_count).ok()?;
    if count == 0
        || times.0.len() != count
        || values.0.len() != count
        || !times.1.is_empty()
        || !values.1.is_empty()
    {
        return None;
    }
    let times = times.0;
    let values = values.0;
    let sample = |index: usize| {
        let parts = values[index].as_chunks::<4>().0;
        Vec3::new(
            f32::from_le_bytes(parts[0]),
            f32::from_le_bytes(parts[1]),
            f32::from_le_bytes(parts[2]),
        )
    };
    let upper = times.partition_point(|bytes| f32::from_le_bytes(*bytes) <= time);
    if upper == 0 {
        return Some(sample(0));
    }
    let lower = upper - 1;
    if upper == count || sampler.interpolation == wire::AnimInterpolation::Step {
        return Some(sample(lower));
    }
    let before = f32::from_le_bytes(times[lower]);
    let after = f32::from_le_bytes(times[upper]);
    (after > before).then(|| sample(lower).lerp(sample(upper), (time - before) / (after - before)))
}
