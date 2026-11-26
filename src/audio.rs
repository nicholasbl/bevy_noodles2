//! Optional NOODLES2 Audio extension types.

use bevy::{
    asset::{Asset, AssetApp, Handle},
    ecs::error::{ContextExt, Result},
    prelude::{App, Component, Plugin, Resource, World},
    reflect::TypePath,
};

use crate::{
    asset::{AssetTable, AssetTypeKey, N2Asset},
    component::{ComponentTypeKey, N2Component, N2ComponentAppExt},
    core::BufferSlice,
    extension::N2ExtensionRegistry,
    generated::{self, AssetID, EXTENSION_AUDIO, JawRead, JawWrite},
    peer::{
        IncomingAssetDecodeContext, IncomingDecodeContext, IncomingMirrorContext, N2IncomingAppExt,
        N2IncomingAsset, N2IncomingAssetAppExt, N2IncomingComponent, UpstreamEncodeContext,
        replicated_asset_id,
    },
};
use std::io::Cursor;

pub const AUDIO_ASSET_TYPE: AssetTypeKey = AssetTypeKey::new(EXTENSION_AUDIO, 0);

#[derive(Asset, TypePath, Clone)]
pub struct N2Audio {
    pub view: BufferSlice,
}

impl N2Asset for N2Audio {
    const TYPE: AssetTypeKey = AUDIO_ASSET_TYPE;

    fn encode(&self, world: &World, output: &mut Vec<u8>) -> Result<()> {
        generated::AudioAsset {
            view: self.view.to_wire(world)?,
        }
        .jaw_write(output)?;
        Ok(())
    }
}

#[derive(Component, Clone, Debug)]
pub struct N2AudioSource {
    pub audio: Handle<N2Audio>,
    pub start_time: f64,
    pub audio_time_offset: f64,
    pub gain: f32,
    pub playback_rate: f32,
    pub min_distance: f32,
    pub max_distance: f32,
    pub playing: bool,
    pub looping: bool,
}

impl N2Component for N2AudioSource {
    const TYPE: ComponentTypeKey = ComponentTypeKey::new(EXTENSION_AUDIO, 0);

    fn encode(&self, world: &World, output: &mut Vec<u8>) -> Result<()> {
        let id = world
            .resource::<AudioAssets>()
            .audio
            .id_for(&self.audio)
            .map(|id| id.raw())
            .or_else(|| replicated_asset_id(world, AUDIO_ASSET_TYPE, &self.audio))
            .context("encoding an unpublished N2 audio asset")?;
        self.encode_with_id(id, output)
    }
}

impl N2AudioSource {
    fn encode_with_id(&self, id: u64, output: &mut Vec<u8>) -> Result<()> {
        generated::AudioSourceComponent {
            audio: generated::AudioAssetID { id: AssetID { id } },
            start_time: self.start_time,
            audio_time_offset: self.audio_time_offset,
            gain: self.gain,
            playback_rate: self.playback_rate,
            min_distance: self.min_distance,
            max_distance: self.max_distance,
            playing: self.playing.into(),
            looping: self.looping.into(),
        }
        .jaw_write(output)?;
        Ok(())
    }
}

impl N2IncomingAsset for N2Audio {
    type Asset = Self;
    const TYPE: AssetTypeKey = AUDIO_ASSET_TYPE;

    fn decode(
        reader: &mut Cursor<&[u8]>,
        context: &mut IncomingAssetDecodeContext<'_>,
    ) -> Result<Self> {
        let value = generated::AudioAsset::jaw_read(reader)?;
        Ok(Self {
            view: BufferSlice::from_wire(value.view, context)?,
        })
    }
}

impl N2IncomingComponent for N2AudioSource {
    type Component = Self;
    const TYPE: ComponentTypeKey = <Self as N2Component>::TYPE;

    fn decode(reader: &mut Cursor<&[u8]>, context: &IncomingDecodeContext<'_>) -> Result<Self> {
        let value = generated::AudioSourceComponent::jaw_read(reader)?;
        Ok(Self {
            audio: context
                .asset(AUDIO_ASSET_TYPE, value.audio.id.id)
                .context("audio source has no audio asset")?,
            start_time: value.start_time,
            audio_time_offset: value.audio_time_offset,
            gain: value.gain,
            playback_rate: value.playback_rate,
            min_distance: value.min_distance,
            max_distance: value.max_distance,
            playing: value.playing.try_get()?,
            looping: value.looping.try_get()?,
        })
    }

    fn mirror(source: &Self, context: &IncomingMirrorContext<'_>) -> Result<Self> {
        let mut value = source.clone();
        value.audio = context
            .asset(&source.audio)
            .context("mirroring audio asset")?;
        Ok(value)
    }

    fn encode_upstream(
        source: &Self,
        context: &UpstreamEncodeContext<'_>,
        output: &mut Vec<u8>,
    ) -> Result<()> {
        let (_, id) = context
            .asset(&source.audio)
            .filter(|(kind, _)| *kind == AUDIO_ASSET_TYPE)
            .context("encoding an unmapped audio asset")?;
        source.encode_with_id(id, output)
    }
}

#[derive(Resource, Default)]
pub struct AudioAssets {
    pub audio: AssetTable<N2Audio>,
}

impl AudioAssets {
    pub(crate) fn set_allocator(&mut self, allocator: u32) -> Result<()> {
        self.audio.set_allocator(allocator)
    }

    pub(crate) fn pending_operation_count(&self) -> usize {
        self.audio.pending_operation_count()
    }

    pub(crate) fn commit_pending(&mut self) {
        self.audio.commit_pending();
    }
}

/// Installs the Audio extension's asset types.
pub struct AudioPlugin;

impl Plugin for AudioPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<N2ExtensionRegistry>();
        {
            let mut extensions = app.world_mut().resource_mut::<N2ExtensionRegistry>();
            assert!(
                extensions.contains(generated::EXTENSION_CORE),
                "AudioPlugin requires CorePlugin to be installed first"
            );
            extensions.register(EXTENSION_AUDIO);
        }

        app.init_asset::<N2Audio>()
            .init_resource::<AudioAssets>()
            .register_n2_component::<N2AudioSource>()
            .register_n2_incoming_asset::<N2Audio>()
            .register_n2_incoming_component::<N2AudioSource>();
    }
}
