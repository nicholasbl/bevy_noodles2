use bevy::{
    ecs::{error::Result, system::RunSystemOnce},
    prelude::*,
};
use bevy_noodles2::{
    core::{BufferSlice, ComponentAnimationChannel},
    generated as wire,
    prelude::*,
};

use super::interaction_demo::{DemoStatus, is_client, is_host};

pub const DURATION: f64 = 2.0;

pub fn install(app: &mut App) {
    app.add_systems(Update, start_clip.run_if(is_host))
        .add_systems(Update, show_playback.run_if(is_client));
}

fn show_playback(animators: Query<(), With<N2Animator>>, mut status: ResMut<DemoStatus>) {
    let text = if animators.is_empty() {
        "Waiting for the host's clip"
    } else {
        "Playing the host's clip at the current session phase"
    };
    if status.0 != text {
        status.0 = text.into();
    }
}

fn start_clip(world: &mut World, mut started: Local<bool>) -> Result<()> {
    if *started {
        return Ok(());
    }
    let Some(seconds) = world.resource::<N2SessionClock>().seconds() else {
        return Ok(());
    };
    let sphere = world
        .query::<(Entity, &Name)>()
        .iter(world)
        .find_map(|(entity, name)| (name.as_str() == "Red sphere").then_some(entity));
    let Some((entity, id)) = sphere.and_then(|entity| {
        world
            .resource::<N2Entities>()
            .get_live(entity)
            .map(|id| (entity, id))
    }) else {
        return Ok(());
    };

    let buffer = world
        .run_system_once::<_, Result<N2AssetId<N2Buffer>>, _>(|mut publisher: N2BufferPublisher| {
            // Three f32 key times, followed by three Float3 positions.
            let floats: [f32; 12] = [0.0, 1.0, 2.0, 1.0, 0.0, 0.0, 1.0, 1.25, 0.0, 1.0, 0.0, 0.0];
            let bytes: Vec<_> = floats.into_iter().flat_map(f32::to_le_bytes).collect();
            publisher.provision(N2Buffer::new(bytes, BufferClass::Animation))
        })
        .expect("animation buffer publisher is available")?;
    let animation = world.resource_scope(|world, mut core: Mut<CoreAssets>| -> Result<_> {
        let buffer = core
            .buffers
            .resolve(&mut world.resource_mut::<Assets<N2Buffer>>(), buffer)
            .expect("new animation buffer");
        let mut samplers = world.resource_mut::<Assets<N2AnimSampler>>();
        let sampler = core.anim_samplers.provision(
            &mut samplers,
            N2AnimSampler {
                input: BufferSlice {
                    buffer: buffer.clone(),
                    offset: 0,
                    length: 12,
                },
                output: BufferSlice {
                    buffer,
                    offset: 12,
                    length: 36,
                },
                interpolation: wire::AnimInterpolation::Linear,
                value_type: wire::AnimationValueType::Float3,
                keyframe_count: 3,
            },
        )?;
        let sampler = core
            .anim_samplers
            .resolve(&mut samplers, sampler)
            .expect("new animation sampler");
        let mut clips = world.resource_mut::<Assets<N2Animation>>();
        let clip = core.animations.provision(
            &mut clips,
            N2Animation {
                samplers: vec![sampler],
                component_channels: vec![ComponentAnimationChannel {
                    sampler: 0,
                    target: wire::ComponentAnimTarget {
                        entity: wire::EntityID { id: id.to_bits() },
                        component_id: wire::ComponentTypeID {
                            extension: wire::ExtensionID {
                                id: wire::EXTENSION_CORE,
                            },
                            identifier: wire::CORE_COMP_TRANSFORM,
                        },
                        member_index: 0,
                        sub_index: 0,
                    },
                }],
                asset_channels: Vec::new(),
                duration_seconds: DURATION,
            },
        )?;
        Ok(core
            .animations
            .resolve(&mut clips, clip)
            .expect("new animation clip"))
    })?;
    world
        .entity_mut(entity)
        .insert(N2Animator(vec![N2AnimLayer {
            animation,
            start_time: seconds,
            clip_time_offset: 0.0,
            speed: 1.0,
            weight: 1.0,
            loop_mode: wire::AnimLoopMode::Loop,
            is_additive: false,
        }]));
    world.resource_mut::<DemoStatus>().0 = "The red sphere is playing a replicated clip".into();
    *started = true;
    Ok(())
}
