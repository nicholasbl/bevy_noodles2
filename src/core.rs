//! Required NOODLES2 Core extension types.
//!
//! These are protocol-level assets, not Bevy renderer assets. Conversion from
//! `bevy::render::mesh::Mesh`, `bevy::image::Image`, materials, and animation
//! clips can be layered on later without changing their wire identities.

use std::{
    collections::hash_map::DefaultHasher,
    hash::{Hash, Hasher},
    io::Cursor,
};

use bevy::{
    asset::{
        Asset, AssetApp, AssetEvent, AssetId, Assets, Handle, RenderAssetUsages, UntypedHandle,
    },
    ecs::{
        bail,
        change_detection::DetectChangesMut,
        error::{ContextExt, Result},
        message::MessageReader,
        query::With,
        schedule::IntoScheduleConfigs,
        system::SystemParam,
    },
    math::{Quat, Vec3 as BevyVec3},
    mesh::{Indices, Mesh, Mesh3d, VertexAttributeValues},
    platform::collections::{HashMap, HashSet},
    prelude::{
        App, ChildOf, Component, Entity, Name, Plugin, Query, Res, ResMut, Resource, Transform,
        Visibility, World,
    },
    reflect::TypePath,
    render::render_resource::PrimitiveTopology,
};
use bytes::Bytes;

use crate::{
    asset::{AssetTable, AssetTypeKey, N2Asset, N2AssetId},
    component::{
        ComponentTypeKey, N2Component, N2ComponentAppExt, N2ComponentProjection, N2Sync, N2SyncSet,
        NoN2Publish,
    },
    entity::N2Entities,
    extension::N2ExtensionRegistry,
    generated::{self, AssetID, EXTENSION_CORE, JawRead, JawWrite},
    oob::{OOBAssetResource, OOBPayload},
    peer::{
        IncomingAssetDecodeContext, IncomingDecodeContext, IncomingMirrorContext, N2IncomingAppExt,
        N2IncomingAsset, N2IncomingAssetAppExt, N2IncomingComponent, UpstreamEncodeContext,
    },
};

// Re-export the generated value/layout types used by the public asset structs.
// The generated ID-bearing containers are intentionally not used here: typed
// Bevy handles represent those dependencies until wire encoding time.
pub use crate::generated::{
    AnimInterpolation, AnimationValueType, ComponentAnimTarget, EnvironmentFlags, ImageFlags,
    JointAttribute, MaybePBRMaterialExtended, MaybePBRMaterialExtendedFeatures, MorphTargetList,
    NormalAttribute, PBRMaterialBase, PBRMaterialBaseFeatures, PositionAttribute, TangentAttribute,
    UVAttribute, UncompressedFlags, UncompressedIndex, UnitQuaternion, Vec3, WeightAttribute,
};

pub const BUFFER_ASSET_TYPE: AssetTypeKey = AssetTypeKey::new(EXTENSION_CORE, 0);
pub const ENVIRONMENT_ASSET_TYPE: AssetTypeKey = AssetTypeKey::new(EXTENSION_CORE, 1);
pub const IMAGE_ASSET_TYPE: AssetTypeKey = AssetTypeKey::new(EXTENSION_CORE, 2);
pub const MESH_ASSET_TYPE: AssetTypeKey = AssetTypeKey::new(EXTENSION_CORE, 3);
pub const PBR_MATERIAL_ASSET_TYPE: AssetTypeKey = AssetTypeKey::new(EXTENSION_CORE, 4);
pub const ANIMATION_ASSET_TYPE: AssetTypeKey = AssetTypeKey::new(EXTENSION_CORE, 5);
pub const ANIM_SAMPLER_ASSET_TYPE: AssetTypeKey = AssetTypeKey::new(EXTENSION_CORE, 6);
pub const PBR_MATERIAL_FEATURE_SET_ASSET_TYPE: AssetTypeKey = AssetTypeKey::new(EXTENSION_CORE, 7);

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum BufferDownloadHint {
    #[default]
    Immediate,
    Defer,
}

/// The expected use of a buffer. This affects only the automatic delivery
/// choice; it is not serialized by the protocol.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum BufferClass {
    Geometry,
    Image,
    Audio,
    Animation,
    #[default]
    Generic,
}

/// Overrides the server's size heuristic for a particular buffer revision.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum BufferDelivery {
    #[default]
    Auto,
    Inline,
    OutOfBand,
}

/// Inline size limits used by [`BufferDelivery::Auto`]. Content larger than
/// the applicable limit is placed out of band when OOB channels are enabled.
#[derive(Resource, Clone, Debug)]
pub struct BufferDeliverySettings {
    pub geometry_inline_max: usize,
    pub image_inline_max: usize,
    pub audio_inline_max: usize,
    pub animation_inline_max: usize,
    pub generic_inline_max: usize,
}

impl Default for BufferDeliverySettings {
    fn default() -> Self {
        Self {
            geometry_inline_max: 256 * 1024,
            image_inline_max: 32 * 1024,
            audio_inline_max: 32 * 1024,
            animation_inline_max: 128 * 1024,
            generic_inline_max: 64 * 1024,
        }
    }
}

impl BufferDeliverySettings {
    pub fn inline_limit(&self, class: BufferClass) -> usize {
        match class {
            BufferClass::Geometry => self.geometry_inline_max,
            BufferClass::Image => self.image_inline_max,
            BufferClass::Audio => self.audio_inline_max,
            BufferClass::Animation => self.animation_inline_max,
            BufferClass::Generic => self.generic_inline_max,
        }
    }

    pub fn should_use_oob(&self, class: BufferClass, byte_len: usize) -> bool {
        byte_len > self.inline_limit(class)
    }
}

#[derive(Clone)]
enum PreparedBufferSource {
    Inline,
    OutOfBand {
        content: generated::OOBContent,
        /// Retains the payload for exactly as long as this buffer revision.
        _payload: Handle<OOBPayload>,
    },
}

/// Raw immutable buffer content. Delivery is prepared when the revision is
/// published so snapshots and broadcasts always describe the same source.
#[derive(Asset, TypePath, Clone)]
pub struct N2Buffer {
    bytes: Bytes,
    download_hint: BufferDownloadHint,
    class: BufferClass,
    delivery: BufferDelivery,
    prepared_source: Option<PreparedBufferSource>,
}

impl N2Buffer {
    pub fn new(bytes: impl Into<Bytes>, class: BufferClass) -> Self {
        Self {
            bytes: bytes.into(),
            download_hint: BufferDownloadHint::Immediate,
            class,
            delivery: BufferDelivery::Auto,
            prepared_source: None,
        }
    }

    pub fn with_download_hint(mut self, hint: BufferDownloadHint) -> Self {
        self.download_hint = hint;
        self
    }

    pub fn with_delivery(mut self, delivery: BufferDelivery) -> Self {
        self.delivery = delivery;
        self
    }

    pub fn bytes(&self) -> &Bytes {
        &self.bytes
    }

    pub fn download_hint(&self) -> BufferDownloadHint {
        self.download_hint
    }

    pub fn class(&self) -> BufferClass {
        self.class
    }

    pub fn delivery(&self) -> BufferDelivery {
        self.delivery
    }

    pub(crate) fn encode_wire(&self, output: &mut Vec<u8>) -> Result<()> {
        let flags = generated::BufferAssetFlagsUnpack {
            hint: match self.download_hint {
                BufferDownloadHint::Immediate => generated::BufferDownloadHint::IMMEDIATE,
                BufferDownloadHint::Defer => generated::BufferDownloadHint::DEFER,
            },
        }
        .into();

        match self
            .prepared_source
            .as_ref()
            .context("encoding an unprepared N2 buffer")?
        {
            PreparedBufferSource::Inline => {
                let content = generated::InlineContentView(self.bytes.as_ref());
                generated::BufferAssetView {
                    flags,
                    source: generated::BufferSourceView::Inline(&content),
                }
                .jaw_write(output)?;
            }
            PreparedBufferSource::OutOfBand { content, .. } => {
                generated::BufferAssetView {
                    flags,
                    source: generated::BufferSourceView::OOB(&generated::OOBContentView {
                        byte_size: content.byte_size,
                        sha256: generated::SHA256DigestView(&content.sha256.0),
                    }),
                }
                .jaw_write(output)?;
            }
        }
        Ok(())
    }
}

impl N2Asset for N2Buffer {
    const TYPE: AssetTypeKey = BUFFER_ASSET_TYPE;

    fn encode(&self, _world: &World, output: &mut Vec<u8>) -> Result<()> {
        self.encode_wire(output)
    }
}

/// A strong dependency on a byte range in a Core buffer.
#[derive(Clone)]
pub struct BufferSlice {
    pub buffer: Handle<N2Buffer>,
    pub offset: u64,
    pub length: u64,
}

impl BufferSlice {
    pub(crate) fn to_wire(&self, world: &World) -> Result<generated::BufferView> {
        let id = world
            .resource::<CoreAssets>()
            .buffers
            .id_for(&self.buffer)
            .context("encoding a view of an unpublished N2 buffer")?;
        Ok(generated::BufferView {
            offset: self.offset,
            length: self.length,
            asset_id: generated::BufferAssetID {
                id: AssetID { id: id.raw() },
            },
        })
    }
}

#[derive(Asset, TypePath)]
pub struct N2Image {
    pub view: BufferSlice,
    pub flags: ImageFlags,
}

impl N2Asset for N2Image {
    const TYPE: AssetTypeKey = IMAGE_ASSET_TYPE;

    fn encode(&self, world: &World, output: &mut Vec<u8>) -> Result<()> {
        generated::ImageAsset {
            view: self.view.to_wire(world)?,
            flags: self.flags,
        }
        .jaw_write(output)?;
        Ok(())
    }
}

#[derive(Asset, TypePath)]
pub struct N2Environment {
    pub flags: EnvironmentFlags,
    pub images: Vec<Handle<N2Image>>,
    pub env_map_index: u8,
    pub sky_map_index: u8,
}

impl N2Asset for N2Environment {
    const TYPE: AssetTypeKey = ENVIRONMENT_ASSET_TYPE;

    fn encode(&self, world: &World, output: &mut Vec<u8>) -> Result<()> {
        let core = world.resource::<CoreAssets>();
        self.flags.jaw_write(output)?;
        u8::try_from(self.images.len())
            .context("encoding the environment image table length")?
            .jaw_write(output)?;
        for handle in &self.images {
            let id = core
                .images
                .id_for(handle)
                .context("encoding an unpublished N2 environment image")?;
            generated::ImageAssetID {
                id: AssetID { id: id.raw() },
            }
            .jaw_write(output)?;
        }
        self.env_map_index.jaw_write(output)?;
        self.sky_map_index.jaw_write(output)?;
        Ok(())
    }
}

#[derive(Asset, TypePath, Clone)]
pub struct N2Mesh {
    pub view: BufferSlice,
    pub vertex_count: u32,
    pub flags: UncompressedFlags,
    pub bb_min: Vec3,
    pub bb_max: Vec3,
    pub position: PositionAttribute,
    pub index: UncompressedIndex,
    pub normal: NormalAttribute,
    pub tangent: TangentAttribute,
    pub uv_0: UVAttribute,
    pub uv_1: UVAttribute,
    pub joint_0: JointAttribute,
    pub joint_1: JointAttribute,
    pub weight_0: WeightAttribute,
    pub weight_1: WeightAttribute,
    pub morph_targets: MorphTargetList,
}

impl N2Asset for N2Mesh {
    const TYPE: AssetTypeKey = MESH_ASSET_TYPE;

    fn encode(&self, world: &World, output: &mut Vec<u8>) -> Result<()> {
        generated::MeshAsset {
            view: self.view.to_wire(world)?,
            vertex_count: self.vertex_count,
            flags: self.flags,
            bb_min: self.bb_min,
            bb_max: self.bb_max,
            position: self.position,
            index: self.index,
            normal: self.normal,
            tangent: self.tangent,
            uv_0: self.uv_0,
            uv_1: self.uv_1,
            joint_0: self.joint_0,
            joint_1: self.joint_1,
            weight_0: self.weight_0,
            weight_1: self.weight_1,
            morph_targets: self.morph_targets.clone(),
        }
        .jaw_write(output)?;
        Ok(())
    }
}

#[derive(Asset, TypePath)]
pub struct N2PbrMaterialFeatureSet {
    pub base: PBRMaterialBaseFeatures,
    pub extension: MaybePBRMaterialExtendedFeatures,
}

impl N2Asset for N2PbrMaterialFeatureSet {
    const TYPE: AssetTypeKey = PBR_MATERIAL_FEATURE_SET_ASSET_TYPE;

    fn encode(&self, _world: &World, output: &mut Vec<u8>) -> Result<()> {
        generated::PBRMaterialFeatureSetAsset {
            base: self.base.clone(),
            extension: self.extension.clone(),
        }
        .jaw_write(output)?;
        Ok(())
    }
}

#[derive(Asset, TypePath)]
pub struct N2PbrMaterial {
    pub feature_set: Handle<N2PbrMaterialFeatureSet>,
    pub base: PBRMaterialBase,
    pub extension: MaybePBRMaterialExtended,
    pub images: Vec<Handle<N2Image>>,
}

impl N2Asset for N2PbrMaterial {
    const TYPE: AssetTypeKey = PBR_MATERIAL_ASSET_TYPE;

    fn encode(&self, world: &World, output: &mut Vec<u8>) -> Result<()> {
        let core = world.resource::<CoreAssets>();
        let feature_set = core
            .pbr_material_feature_sets
            .id_for(&self.feature_set)
            .context("encoding an unpublished N2 material feature set")?;
        generated::PBRMaterialFeatureSetAssetID {
            id: AssetID {
                id: feature_set.raw(),
            },
        }
        .jaw_write(output)?;
        self.base.jaw_write(output)?;
        self.extension.jaw_write(output)?;
        u8::try_from(self.images.len())
            .context("encoding the material image table length")?
            .jaw_write(output)?;
        for handle in &self.images {
            let id = core
                .images
                .id_for(handle)
                .context("encoding an unpublished N2 material image")?;
            generated::ImageAssetID {
                id: AssetID { id: id.raw() },
            }
            .jaw_write(output)?;
        }
        Ok(())
    }
}

#[derive(Asset, TypePath)]
pub struct N2AnimSampler {
    pub input: BufferSlice,
    pub output: BufferSlice,
    pub interpolation: AnimInterpolation,
    pub value_type: AnimationValueType,
    pub keyframe_count: u32,
}

impl N2Asset for N2AnimSampler {
    const TYPE: AssetTypeKey = ANIM_SAMPLER_ASSET_TYPE;

    fn encode(&self, world: &World, output: &mut Vec<u8>) -> Result<()> {
        generated::AnimSamplerAsset {
            input: self.input.to_wire(world)?,
            output: self.output.to_wire(world)?,
            interpolation: self.interpolation,
            value_type: self.value_type,
            keyframe_count: self.keyframe_count,
        }
        .jaw_write(output)?;
        Ok(())
    }
}

pub struct ComponentAnimationChannel {
    pub sampler: u16,
    pub target: ComponentAnimTarget,
}

/// The dynamic handle retains the target strongly. `asset_type` tells the
/// eventual encoder which typed table performs the reverse ID lookup.
pub struct AssetAnimationTarget {
    pub asset_type: AssetTypeKey,
    pub handle: UntypedHandle,
    pub member_index: u16,
    pub sub_index: u16,
}

pub struct AssetAnimationChannel {
    pub sampler: u16,
    pub target: AssetAnimationTarget,
}

#[derive(Asset, TypePath)]
pub struct N2Animation {
    pub samplers: Vec<Handle<N2AnimSampler>>,
    pub component_channels: Vec<ComponentAnimationChannel>,
    pub asset_channels: Vec<AssetAnimationChannel>,
    pub duration_seconds: f64,
}

impl N2Asset for N2Animation {
    const TYPE: AssetTypeKey = ANIMATION_ASSET_TYPE;

    fn encode(&self, world: &World, output: &mut Vec<u8>) -> Result<()> {
        let core = world.resource::<CoreAssets>();
        u16::try_from(self.samplers.len())
            .context("encoding the animation sampler table length")?
            .jaw_write(output)?;
        for handle in &self.samplers {
            let id = core
                .anim_samplers
                .id_for(handle)
                .context("encoding an unpublished N2 animation sampler")?;
            generated::AnimSamplerAssetID {
                id: AssetID { id: id.raw() },
            }
            .jaw_write(output)?;
        }

        u16::try_from(self.component_channels.len())
            .context("encoding the component animation channel count")?
            .jaw_write(output)?;
        for channel in &self.component_channels {
            generated::ComponentAnimChannel {
                sampler: channel.sampler,
                target: channel.target,
            }
            .jaw_write(output)?;
        }

        u16::try_from(self.asset_channels.len())
            .context("encoding the asset animation channel count")?
            .jaw_write(output)?;
        for channel in &self.asset_channels {
            generated::AssetAnimChannel {
                sampler: channel.sampler,
                target: generated::AssetAnimTarget {
                    asset: resolve_animation_target(world, &channel.target)?,
                    member_index: channel.target.member_index,
                    sub_index: channel.target.sub_index,
                },
            }
            .jaw_write(output)?;
        }
        self.duration_seconds.jaw_write(output)?;
        Ok(())
    }
}

fn resolve_animation_target(
    world: &World,
    target: &AssetAnimationTarget,
) -> Result<generated::AnAsset> {
    macro_rules! resolve {
        ($asset:ty, $table:expr) => {{
            let Ok(handle) = target.handle.clone().try_typed::<$asset>() else {
                bail!("animation target asset type does not match its handle");
            };
            $table
                .id_for(&handle)
                .context("encoding an unpublished N2 animation target")?
                .to_wire()
        }};
    }

    let core = world.resource::<CoreAssets>();
    Ok(match target.asset_type {
        BUFFER_ASSET_TYPE => resolve!(N2Buffer, core.buffers),
        ENVIRONMENT_ASSET_TYPE => resolve!(N2Environment, core.environments),
        IMAGE_ASSET_TYPE => resolve!(N2Image, core.images),
        MESH_ASSET_TYPE => resolve!(N2Mesh, core.meshes),
        PBR_MATERIAL_ASSET_TYPE => resolve!(N2PbrMaterial, core.pbr_materials),
        ANIMATION_ASSET_TYPE => resolve!(N2Animation, core.animations),
        ANIM_SAMPLER_ASSET_TYPE => resolve!(N2AnimSampler, core.anim_samplers),
        PBR_MATERIAL_FEATURE_SET_ASSET_TYPE => {
            resolve!(N2PbrMaterialFeatureSet, core.pbr_material_feature_sets)
        }
        crate::audio::AUDIO_ASSET_TYPE => {
            let audio = world.resource::<crate::audio::AudioAssets>();
            resolve!(crate::audio::N2Audio, audio.audio)
        }
        _ => bail!("animation target uses an unregistered N2 asset type"),
    })
}

/// UTF-8 display name (`Core` component 15).
#[derive(Component, Clone, Debug, Default, Eq, PartialEq)]
pub struct N2Name(pub String);

impl N2Component for N2Name {
    const TYPE: ComponentTypeKey = ComponentTypeKey::new(EXTENSION_CORE, 15);

    fn encode(&self, _world: &World, output: &mut Vec<u8>) -> Result<()> {
        generated::NameComponentView(self.0.as_bytes()).jaw_write(output)?;
        Ok(())
    }
}

/// Best-effort Bookkeeper session clock (`Core` component 25).
#[derive(Component, Clone, Copy, Debug, Default, PartialEq)]
pub struct N2SessionTime(pub f64);

impl N2Component for N2SessionTime {
    const TYPE: ComponentTypeKey = ComponentTypeKey::new(EXTENSION_CORE, 25);

    fn encode(&self, _world: &World, output: &mut Vec<u8>) -> Result<()> {
        generated::SessionTimeComponent {
            session_time: self.0,
        }
        .jaw_write(output)?;
        Ok(())
    }
}

/// Immutable target of a proposer-owned intent entity (`Core` component 49).
///
/// Change the target by deleting the proposal entity and creating another.
/// Higher-level proposal builders may be added later; these components keep
/// the protocol representation usable with ordinary Bevy ECS APIs today.
#[derive(Component, Clone, Copy, Debug, Eq, PartialEq)]
pub struct N2ProposalTarget(pub Entity);

impl N2Component for N2ProposalTarget {
    const TYPE: ComponentTypeKey = ComponentTypeKey::new(EXTENSION_CORE, 49);

    fn encode(&self, world: &World, output: &mut Vec<u8>) -> Result<()> {
        let target = world
            .resource::<N2Entities>()
            .get(self.0)
            .context("encoding a proposal whose target is unpublished")?;
        generated::ProposalTargetComponent {
            target: target.to_wire(),
        }
        .jaw_write(output)?;
        Ok(())
    }
}

#[derive(Component, Clone, Copy, Debug, PartialEq)]
pub struct N2TransformProposal(pub N2Transform);

impl N2Component for N2TransformProposal {
    const TYPE: ComponentTypeKey = ComponentTypeKey::new(EXTENSION_CORE, 50);

    fn encode(&self, _world: &World, output: &mut Vec<u8>) -> Result<()> {
        generated::TransformProposalComponent {
            value: generated::TransformComponent {
                position: self.0.position,
                rotation: self.0.rotation,
                scale: self.0.scale,
            },
        }
        .jaw_write(output)?;
        Ok(())
    }
}

#[derive(Component, Clone, Debug, PartialEq)]
pub struct N2ParameterValueProposal(pub generated::ParamStateComponent);

impl N2Component for N2ParameterValueProposal {
    const TYPE: ComponentTypeKey = ComponentTypeKey::new(EXTENSION_CORE, 51);

    fn encode(&self, _world: &World, output: &mut Vec<u8>) -> Result<()> {
        generated::ParameterValueProposalComponent {
            value: self.0.clone(),
        }
        .jaw_write(output)?;
        Ok(())
    }
}

#[derive(Component, Clone, Debug, PartialEq)]
pub struct N2SelectionProposal(pub generated::SelectionProposalValue);

impl N2Component for N2SelectionProposal {
    const TYPE: ComponentTypeKey = ComponentTypeKey::new(EXTENSION_CORE, 52);

    fn encode(&self, _world: &World, output: &mut Vec<u8>) -> Result<()> {
        generated::SelectionProposalComponent {
            value: self.0.clone(),
        }
        .jaw_write(output)?;
        Ok(())
    }
}

/// Local transform (`Core` component 20).
#[derive(Component, Clone, Copy, Debug, PartialEq)]
pub struct N2Transform {
    pub position: Vec3,
    pub rotation: UnitQuaternion,
    pub scale: Vec3,
}

impl N2Component for N2Transform {
    const TYPE: ComponentTypeKey = ComponentTypeKey::new(EXTENSION_CORE, 20);

    fn encode(&self, _world: &World, output: &mut Vec<u8>) -> Result<()> {
        generated::TransformComponent {
            position: self.position,
            rotation: self.rotation,
            scale: self.scale,
        }
        .jaw_write(output)?;
        Ok(())
    }
}

/// Protocol hierarchy relationship (`Core` component 16).
#[derive(Component, Clone, Copy, Debug, Eq, PartialEq)]
pub struct N2ChildOf {
    pub parent: Entity,
}

impl N2Component for N2ChildOf {
    const TYPE: ComponentTypeKey = ComponentTypeKey::new(EXTENSION_CORE, 16);

    fn visit_required_entities(&self, visitor: &mut dyn FnMut(Entity)) {
        visitor(self.parent);
    }

    fn encode(&self, world: &World, output: &mut Vec<u8>) -> Result<()> {
        let parent = world
            .resource::<N2Entities>()
            .get(self.parent)
            .context("encoding an unpublished N2 parent")?;
        generated::ChildOfComponent {
            parent: parent.to_wire(),
        }
        .jaw_write(output)?;
        Ok(())
    }
}

/// Mesh binding (`Core` component 14).
#[derive(Component, Clone, Debug)]
pub struct N2MeshComponent {
    pub asset: Handle<N2Mesh>,
}

impl N2Component for N2MeshComponent {
    const TYPE: ComponentTypeKey = ComponentTypeKey::new(EXTENSION_CORE, 14);

    fn encode(&self, world: &World, output: &mut Vec<u8>) -> Result<()> {
        let asset = world
            .resource::<CoreAssets>()
            .meshes
            .id_for(&self.asset)
            .context("encoding an unpublished N2 mesh")?;
        generated::MeshComponent {
            asset: generated::MeshAssetID {
                id: AssetID { id: asset.raw() },
            },
        }
        .jaw_write(output)?;
        Ok(())
    }
}

struct BevyMeshProjection;

impl N2ComponentProjection for BevyMeshProjection {
    type Source = Mesh3d;
    const TYPE: ComponentTypeKey = N2MeshComponent::TYPE;
    const ANCHOR: bool = true;

    fn is_available(source: &Mesh3d, world: &World) -> bool {
        if world
            .resource::<AuthorityNativeMeshBindings>()
            .0
            .contains_key(&source.0.id())
        {
            return true;
        }
        world
            .resource::<BevyMeshPublicationCache>()
            .entries
            .get(&source.0.id())
            .is_some_and(|entry| entry.active && entry.mesh_handle.is_some())
    }

    fn encode(source: &Mesh3d, world: &World, output: &mut Vec<u8>) -> Result<()> {
        let authority = world.resource::<AuthorityNativeMeshBindings>();
        let cache = world.resource::<BevyMeshPublicationCache>();
        let handle = authority
            .0
            .get(&source.0.id())
            .or_else(|| {
                cache
                    .entries
                    .get(&source.0.id())
                    .and_then(|entry| entry.mesh_handle.as_ref())
            })
            .context("encoding an unprepared Bevy mesh")?;
        N2MeshComponent {
            asset: handle.clone(),
        }
        .encode(world, output)
    }
}

struct BevyMeshPublication {
    buffer_id: N2AssetId<N2Buffer>,
    mesh_id: N2AssetId<N2Mesh>,
    mesh_handle: Option<Handle<N2Mesh>>,
    seen_epoch: u64,
    active: bool,
}

#[derive(Resource, Default)]
struct BevyMeshPublicationCache {
    epoch: u64,
    entries: HashMap<AssetId<Mesh>, BevyMeshPublication>,
    dirty: HashSet<AssetId<Mesh>>,
}

#[derive(Resource, Default)]
struct AuthorityNativeMeshBindings(HashMap<AssetId<Mesh>, Handle<N2Mesh>>);

struct BevyNameProjection;

impl N2ComponentProjection for BevyNameProjection {
    type Source = Name;
    const TYPE: ComponentTypeKey = N2Name::TYPE;

    fn encode(source: &Name, _world: &World, output: &mut Vec<u8>) -> Result<()> {
        generated::NameComponentView(source.as_str().as_bytes()).jaw_write(output)?;
        Ok(())
    }
}

struct BevyTransformProjection;

impl N2ComponentProjection for BevyTransformProjection {
    type Source = Transform;
    const TYPE: ComponentTypeKey = N2Transform::TYPE;

    fn encode(source: &Transform, _world: &World, output: &mut Vec<u8>) -> Result<()> {
        generated::TransformComponent {
            position: Vec3 {
                x: source.translation.x,
                y: source.translation.y,
                z: source.translation.z,
            },
            rotation: UnitQuaternion {
                x: source.rotation.x,
                y: source.rotation.y,
                z: source.rotation.z,
                w: source.rotation.w,
            },
            scale: Vec3 {
                x: source.scale.x,
                y: source.scale.y,
                z: source.scale.z,
            },
        }
        .jaw_write(output)?;
        Ok(())
    }
}

struct BevyChildOfProjection;

impl N2ComponentProjection for BevyChildOfProjection {
    type Source = ChildOf;
    const TYPE: ComponentTypeKey = N2ChildOf::TYPE;

    fn visit_required_entities(source: &ChildOf, visitor: &mut dyn FnMut(Entity)) {
        visitor(source.parent());
    }

    fn encode(source: &ChildOf, world: &World, output: &mut Vec<u8>) -> Result<()> {
        let parent = world
            .resource::<N2Entities>()
            .get(source.parent())
            .context("encoding an unpublished Bevy parent")?;
        generated::ChildOfComponent {
            parent: parent.to_wire(),
        }
        .jaw_write(output)?;
        Ok(())
    }
}

struct BevyVisibilityProjection;

impl N2ComponentProjection for BevyVisibilityProjection {
    type Source = Visibility;
    const TYPE: ComponentTypeKey = ComponentTypeKey::new(EXTENSION_CORE, 21);

    fn encode(source: &Visibility, _world: &World, output: &mut Vec<u8>) -> Result<()> {
        let value = match source {
            Visibility::Inherited => generated::VisibilityComponent::Inherited,
            Visibility::Visible => generated::VisibilityComponent::Visible,
            Visibility::Hidden => generated::VisibilityComponent::Invisible,
        };
        value.jaw_write(output)?;
        Ok(())
    }
}

struct IncomingBevyName;

struct IncomingSessionTime;

impl N2IncomingComponent for IncomingSessionTime {
    type Component = N2SessionTime;
    const TYPE: ComponentTypeKey = N2SessionTime::TYPE;

    fn decode(
        reader: &mut Cursor<&[u8]>,
        _context: &IncomingDecodeContext<'_>,
    ) -> Result<Self::Component> {
        Ok(N2SessionTime(
            generated::SessionTimeComponent::jaw_read(reader)?.session_time,
        ))
    }

    fn mirror(
        source: &Self::Component,
        _context: &IncomingMirrorContext<'_>,
    ) -> Result<Self::Component> {
        Ok(*source)
    }

    fn encode_upstream(
        source: &Self::Component,
        _context: &UpstreamEncodeContext<'_>,
        output: &mut Vec<u8>,
    ) -> Result<()> {
        generated::SessionTimeComponent {
            session_time: source.0,
        }
        .jaw_write(output)?;
        Ok(())
    }
}

struct IncomingProposalTarget;

impl N2IncomingComponent for IncomingProposalTarget {
    type Component = N2ProposalTarget;
    const TYPE: ComponentTypeKey = N2ProposalTarget::TYPE;

    fn decode(
        reader: &mut Cursor<&[u8]>,
        context: &IncomingDecodeContext<'_>,
    ) -> Result<Self::Component> {
        let raw = generated::ProposalTargetComponent::jaw_read(reader)?
            .target
            .id;
        Ok(N2ProposalTarget(
            context.entity(raw).context("proposal target is not live")?,
        ))
    }

    fn mirror(
        source: &Self::Component,
        context: &IncomingMirrorContext<'_>,
    ) -> Result<Self::Component> {
        Ok(N2ProposalTarget(
            context
                .entity(source.0)
                .context("proposal target cannot be mirrored")?,
        ))
    }

    fn encode_upstream(
        source: &Self::Component,
        context: &UpstreamEncodeContext<'_>,
        output: &mut Vec<u8>,
    ) -> Result<()> {
        generated::ProposalTargetComponent {
            target: generated::EntityID {
                id: context
                    .entity(source.0)
                    .context("proposal target is not mapped")?,
            },
        }
        .jaw_write(output)?;
        Ok(())
    }
}

struct IncomingParameterValueProposal;
impl N2IncomingComponent for IncomingParameterValueProposal {
    type Component = N2ParameterValueProposal;
    const TYPE: ComponentTypeKey = N2ParameterValueProposal::TYPE;
    fn decode(
        reader: &mut Cursor<&[u8]>,
        _context: &IncomingDecodeContext<'_>,
    ) -> Result<Self::Component> {
        Ok(N2ParameterValueProposal(
            generated::ParameterValueProposalComponent::jaw_read(reader)?.value,
        ))
    }
    fn mirror(
        source: &Self::Component,
        _context: &IncomingMirrorContext<'_>,
    ) -> Result<Self::Component> {
        Ok(source.clone())
    }
    fn encode_upstream(
        source: &Self::Component,
        _context: &UpstreamEncodeContext<'_>,
        output: &mut Vec<u8>,
    ) -> Result<()> {
        generated::ParameterValueProposalComponent {
            value: source.0.clone(),
        }
        .jaw_write(output)?;
        Ok(())
    }
}

struct IncomingSelectionProposal;
impl N2IncomingComponent for IncomingSelectionProposal {
    type Component = N2SelectionProposal;
    const TYPE: ComponentTypeKey = N2SelectionProposal::TYPE;
    fn decode(
        reader: &mut Cursor<&[u8]>,
        _context: &IncomingDecodeContext<'_>,
    ) -> Result<Self::Component> {
        Ok(N2SelectionProposal(
            generated::SelectionProposalComponent::jaw_read(reader)?.value,
        ))
    }
    fn mirror(
        source: &Self::Component,
        _context: &IncomingMirrorContext<'_>,
    ) -> Result<Self::Component> {
        Ok(source.clone())
    }
    fn encode_upstream(
        source: &Self::Component,
        _context: &UpstreamEncodeContext<'_>,
        output: &mut Vec<u8>,
    ) -> Result<()> {
        generated::SelectionProposalComponent {
            value: source.0.clone(),
        }
        .jaw_write(output)?;
        Ok(())
    }
}

struct IncomingTransformProposal;
impl N2IncomingComponent for IncomingTransformProposal {
    type Component = N2TransformProposal;
    const TYPE: ComponentTypeKey = N2TransformProposal::TYPE;
    fn decode(
        reader: &mut Cursor<&[u8]>,
        _context: &IncomingDecodeContext<'_>,
    ) -> Result<Self::Component> {
        let value = generated::TransformProposalComponent::jaw_read(reader)?.value;
        Ok(N2TransformProposal(N2Transform {
            position: value.position,
            rotation: value.rotation,
            scale: value.scale,
        }))
    }
    fn mirror(
        source: &Self::Component,
        _context: &IncomingMirrorContext<'_>,
    ) -> Result<Self::Component> {
        Ok(*source)
    }
    fn encode_upstream(
        source: &Self::Component,
        _context: &UpstreamEncodeContext<'_>,
        output: &mut Vec<u8>,
    ) -> Result<()> {
        generated::TransformProposalComponent {
            value: generated::TransformComponent {
                position: source.0.position,
                rotation: source.0.rotation,
                scale: source.0.scale,
            },
        }
        .jaw_write(output)?;
        Ok(())
    }
}

#[derive(Asset, TypePath, Clone)]
struct IncomingBufferAsset {
    bytes: Bytes,
    _oob: Option<Handle<OOBPayload>>,
}

struct IncomingBufferCodec;

#[cfg(any())]
struct AuthorityBufferCodec;

#[cfg(any())]
impl N2AuthorityAssetCodec for AuthorityBufferCodec {
    const TYPE: AssetTypeKey = BUFFER_ASSET_TYPE;

    fn stage(
        world: &mut World,
        raw: u64,
        content: &[u8],
        _available: &HashMap<(AssetTypeKey, u64), crate::upstream::MirroredAsset>,
    ) -> Result<StagedAuthorityAsset> {
        let mut reader = Cursor::new(content);
        let wire = generated::BufferAsset::jaw_read(&mut reader)?;
        if reader.position() != content.len() as u64 {
            bail!("trailing bytes in proposed buffer asset");
        }
        let generated::BufferSource::Inline(bytes) = wire.source else {
            bail!("proposed buffers must use inline content");
        };
        let hint = match wire.flags.hint() {
            generated::BufferDownloadHint::IMMEDIATE => BufferDownloadHint::Immediate,
            generated::BufferDownloadHint::DEFER => BufferDownloadHint::Defer,
            _ => bail!("unknown proposed buffer download hint"),
        };
        let mut value = N2Buffer::new(Bytes::from(bytes.0), BufferClass::Generic)
            .with_download_hint(hint)
            .with_delivery(BufferDelivery::Inline);
        value.prepared_source = Some(PreparedBufferSource::Inline);
        let existing = world.resource_scope(|world, core: Mut<CoreAssets>| {
            let mut assets = world.resource_mut::<Assets<N2Buffer>>();
            core.buffers.resolve(&mut assets, N2AssetId::from_raw(raw))
        });
        if let Some(handle) = existing {
            let old = world
                .resource::<Assets<N2Buffer>>()
                .get(&handle)
                .context("replacing an unavailable canonical buffer")?
                .clone();
            world
                .resource_mut::<Assets<N2Buffer>>()
                .insert(handle.id(), value)
                .context("staging canonical buffer replacement")?;
            let restore_id = handle.id();
            return Ok(StagedAuthorityAsset {
                key: Self::TYPE,
                raw,
                mirror: crate::upstream::MirroredAsset {
                    shadow: handle.untyped(),
                    main: None,
                },
                commit: Box::new(move |world| {
                    world
                        .resource_mut::<CoreAssets>()
                        .buffers
                        .mark_modified(raw)
                }),
                cleanup: Box::new(move |world| {
                    world
                        .resource_mut::<Assets<N2Buffer>>()
                        .insert(restore_id, old)
                        .context("rolling back staged buffer replacement")?;
                    Ok(())
                }),
                replacing: true,
            });
        }
        let handle = world.resource_mut::<Assets<N2Buffer>>().add(value);
        let cleanup_id = handle.id();
        let commit_handle = handle.clone();
        Ok(StagedAuthorityAsset {
            key: Self::TYPE,
            raw,
            mirror: crate::upstream::MirroredAsset {
                shadow: handle.untyped(),
                main: None,
            },
            commit: Box::new(move |world| {
                world.resource_scope(|_world, mut core: Mut<CoreAssets>| {
                    core.buffers.adopt_handle(raw, commit_handle)?;
                    Ok(())
                })
            }),
            cleanup: Box::new(move |world| {
                world.resource_mut::<Assets<N2Buffer>>().remove(cleanup_id);
                Ok(())
            }),
            replacing: false,
        })
    }
}

impl N2IncomingAsset for IncomingBufferCodec {
    type Asset = IncomingBufferAsset;
    const TYPE: AssetTypeKey = BUFFER_ASSET_TYPE;
    const MIRROR_TO_MAIN: bool = false;

    fn decode(
        reader: &mut Cursor<&[u8]>,
        context: &mut IncomingAssetDecodeContext<'_>,
    ) -> Result<Self::Asset> {
        let buffer = generated::BufferAsset::jaw_read(reader)?;
        match buffer.source {
            generated::BufferSource::Inline(content) => Ok(IncomingBufferAsset {
                bytes: Bytes::from(content.0),
                _oob: None,
            }),
            generated::BufferSource::URL(_) => {
                bail!("upstream URL buffers are not supported yet")
            }
            generated::BufferSource::OOB(content) => {
                let (handle, bytes) = context
                    .oob(&content)
                    .context("OOB buffer payload has not been fetched yet")?;
                Ok(IncomingBufferAsset {
                    bytes,
                    _oob: Some(handle),
                })
            }
        }
    }
}

struct IncomingMeshCodec;

#[cfg(any())]
struct AuthorityMeshCodec;

#[cfg(any())]
impl N2AuthorityAssetCodec for AuthorityMeshCodec {
    const TYPE: AssetTypeKey = MESH_ASSET_TYPE;

    fn stage(
        world: &mut World,
        raw: u64,
        content: &[u8],
        available: &HashMap<(AssetTypeKey, u64), crate::upstream::MirroredAsset>,
    ) -> Result<StagedAuthorityAsset> {
        let mut reader = Cursor::new(content);
        let wire = generated::MeshAsset::jaw_read(&mut reader)?;
        if reader.position() != content.len() as u64 {
            bail!("trailing bytes in proposed mesh asset");
        }
        let buffer_id = wire.view.asset_id.id.id;
        let buffer_handle = available
            .get(&(BUFFER_ASSET_TYPE, buffer_id))
            .context("proposed mesh references an unavailable buffer")?
            .shadow
            .clone()
            .typed::<N2Buffer>();
        let buffer = world
            .resource::<Assets<N2Buffer>>()
            .get(&buffer_handle)
            .context("proposed mesh buffer content is unavailable")?;
        let native = native_mesh_from_wire(&wire, buffer.bytes())?;
        let canonical = N2Mesh {
            view: BufferSlice {
                buffer: buffer_handle,
                offset: wire.view.offset,
                length: wire.view.length,
            },
            vertex_count: wire.vertex_count,
            flags: wire.flags,
            bb_min: wire.bb_min,
            bb_max: wire.bb_max,
            position: wire.position,
            index: wire.index,
            normal: wire.normal,
            tangent: wire.tangent,
            uv_0: wire.uv_0,
            uv_1: wire.uv_1,
            joint_0: wire.joint_0,
            joint_1: wire.joint_1,
            weight_0: wire.weight_0,
            weight_1: wire.weight_1,
            morph_targets: wire.morph_targets,
        };
        let existing_canonical = world.resource_scope(|world, core: Mut<CoreAssets>| {
            let mut meshes = world.resource_mut::<Assets<N2Mesh>>();
            core.meshes.resolve(&mut meshes, N2AssetId::from_raw(raw))
        });
        if let Some(canonical_handle) = existing_canonical {
            let native_id = available
                .get(&(MESH_ASSET_TYPE, raw))
                .map(|asset| asset.shadow.clone().typed::<Mesh>().id())
                .or_else(|| {
                    world
                        .resource::<AuthorityNativeMeshBindings>()
                        .0
                        .iter()
                        .find_map(|(native, canonical)| {
                            (canonical.id() == canonical_handle.id()).then_some(*native)
                        })
                })
                .or_else(|| {
                    world
                        .resource::<BevyMeshPublicationCache>()
                        .entries
                        .iter()
                        .find_map(|(native, publication)| {
                            publication
                                .mesh_handle
                                .as_ref()
                                .is_some_and(|handle| handle.id() == canonical_handle.id())
                                .then_some(*native)
                        })
                })
                .context("replacing a canonical mesh without a native projection")?;
            let native_handle = world
                .resource_mut::<Assets<Mesh>>()
                .get_strong_handle(native_id)
                .context("obtaining the native mesh's strong handle")?;
            let old_canonical = world
                .resource::<Assets<N2Mesh>>()
                .get(&canonical_handle)
                .context("replacing an unavailable canonical mesh")?
                .clone();
            let old_native = world
                .resource::<Assets<Mesh>>()
                .get(&native_handle)
                .context("replacing an unavailable native mesh")?
                .clone();
            world
                .resource_mut::<Assets<N2Mesh>>()
                .insert(canonical_handle.id(), canonical)
                .context("staging canonical mesh replacement")?;
            world
                .resource_mut::<Assets<Mesh>>()
                .insert(native_handle.id(), native)
                .context("staging native mesh replacement")?;
            let canonical_id = canonical_handle.id();
            let native_id = native_handle.id();
            return Ok(StagedAuthorityAsset {
                key: Self::TYPE,
                raw,
                mirror: crate::upstream::MirroredAsset {
                    shadow: native_handle.untyped(),
                    main: None,
                },
                commit: Box::new(move |world| {
                    world.resource_mut::<CoreAssets>().meshes.mark_modified(raw)
                }),
                cleanup: Box::new(move |world| {
                    world
                        .resource_mut::<Assets<N2Mesh>>()
                        .insert(canonical_id, old_canonical)
                        .context("rolling back staged canonical mesh replacement")?;
                    world
                        .resource_mut::<Assets<Mesh>>()
                        .insert(native_id, old_native)
                        .context("rolling back staged native mesh replacement")?;
                    Ok(())
                }),
                replacing: true,
            });
        }
        let canonical_handle = world.resource_mut::<Assets<N2Mesh>>().add(canonical);
        let native_handle = world.resource_mut::<Assets<Mesh>>().add(native);
        let canonical_cleanup = canonical_handle.id();
        let native_cleanup = native_handle.id();
        let native_id = native_handle.id();
        let commit_handle = canonical_handle.clone();
        let binding_handle = canonical_handle.clone();
        Ok(StagedAuthorityAsset {
            key: Self::TYPE,
            raw,
            mirror: crate::upstream::MirroredAsset {
                shadow: native_handle.untyped(),
                main: None,
            },
            commit: Box::new(move |world| {
                world.resource_scope(|world, mut core: Mut<CoreAssets>| {
                    core.meshes.adopt_handle(raw, commit_handle)?;
                    world
                        .resource_mut::<AuthorityNativeMeshBindings>()
                        .0
                        .insert(native_id, binding_handle);
                    Ok(())
                })
            }),
            cleanup: Box::new(move |world| {
                world
                    .resource_mut::<Assets<N2Mesh>>()
                    .remove(canonical_cleanup);
                world.resource_mut::<Assets<Mesh>>().remove(native_cleanup);
                Ok(())
            }),
            replacing: false,
        })
    }
}

fn native_mesh_from_wire(wire: &generated::MeshAsset, buffer: &[u8]) -> Result<Mesh> {
    if wire.flags.primitive_type() != generated::PrimitiveType::Triangles {
        bail!("only triangle meshes are supported");
    }
    if wire.position.format != generated::PositionFormat::float3 {
        bail!("unsupported position format");
    }
    let start = usize::try_from(wire.view.offset).context("converting mesh view offset")?;
    let length = usize::try_from(wire.view.length).context("converting mesh view length")?;
    let bytes = buffer
        .get(
            start
                ..start
                    .checked_add(length)
                    .context("computing mesh view extent")?,
        )
        .context("mesh view is outside its buffer")?;
    let position_offset = wire.position.common.view_byte_offset as usize;
    let stride = wire.position.common.vertex_stride as usize;
    if stride < 12 {
        bail!("mesh position stride is too small");
    }
    let mut positions = Vec::with_capacity(wire.vertex_count as usize);
    for vertex in 0..wire.vertex_count as usize {
        let start = position_offset + vertex * stride;
        let value = bytes
            .get(start..start + 12)
            .context("mesh position is outside its view")?;
        positions.push([
            f32::from_le_bytes(value[0..4].try_into().unwrap()),
            f32::from_le_bytes(value[4..8].try_into().unwrap()),
            f32::from_le_bytes(value[8..12].try_into().unwrap()),
        ]);
    }
    let mut mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::default(),
    );
    mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, positions);
    let index_start = wire.index.view_byte_offset as usize;
    let count = wire.index.index_count as usize;
    match wire.flags.format() {
        generated::IndexFormat::None => {}
        generated::IndexFormat::U16 => {
            let values = bytes
                .get(index_start..index_start + count * 2)
                .context("u16 indices are outside the mesh view")?;
            mesh.insert_indices(Indices::U16(
                values
                    .chunks_exact(2)
                    .map(|value| u16::from_le_bytes(value.try_into().unwrap()))
                    .collect(),
            ));
        }
        generated::IndexFormat::U32 => {
            let values = bytes
                .get(index_start..index_start + count * 4)
                .context("u32 indices are outside the mesh view")?;
            mesh.insert_indices(Indices::U32(
                values
                    .chunks_exact(4)
                    .map(|value| u32::from_le_bytes(value.try_into().unwrap()))
                    .collect(),
            ));
        }
        generated::IndexFormat::U8 => bail!("u8 mesh indices are not supported by Bevy"),
        _ => bail!("unknown mesh index format"),
    }
    Ok(mesh)
}

impl N2IncomingAsset for IncomingMeshCodec {
    type Asset = Mesh;
    const TYPE: AssetTypeKey = MESH_ASSET_TYPE;

    fn decode(
        reader: &mut Cursor<&[u8]>,
        context: &mut IncomingAssetDecodeContext<'_>,
    ) -> Result<Mesh> {
        let wire = generated::MeshAsset::jaw_read(reader)?;
        if wire.flags.primitive_type() != generated::PrimitiveType::Triangles {
            bail!("only upstream triangle meshes are supported");
        }
        if wire.position.format != generated::PositionFormat::float3 {
            bail!("unsupported upstream position format");
        }
        let view = wire.view;
        let buffer_id = view.asset_id.id.id;
        let buffer = context
            .asset::<IncomingBufferAsset>(BUFFER_ASSET_TYPE, buffer_id)
            .context("upstream mesh references an unavailable buffer")?;
        let view_start = usize::try_from(view.offset).context("converting mesh view offset")?;
        let view_len = usize::try_from(view.length).context("converting mesh view length")?;
        let view_end = view_start
            .checked_add(view_len)
            .context("computing mesh view extent")?;
        let bytes = buffer
            .bytes
            .get(view_start..view_end)
            .context("upstream mesh view is outside its buffer")?;

        let position = wire.position;
        let position_offset = position.common.view_byte_offset as usize;
        let stride = position.common.vertex_stride as usize;
        if stride < 12 {
            bail!("upstream position stride is too small");
        }
        let mut positions = Vec::with_capacity(wire.vertex_count as usize);
        for vertex in 0..wire.vertex_count as usize {
            let start = position_offset
                .checked_add(
                    vertex
                        .checked_mul(stride)
                        .context("computing vertex offset")?,
                )
                .context("computing vertex position")?;
            let value = bytes
                .get(start..start + 12)
                .context("upstream position is outside its mesh view")?;
            positions.push([
                f32::from_le_bytes(value[0..4].try_into().unwrap()),
                f32::from_le_bytes(value[4..8].try_into().unwrap()),
                f32::from_le_bytes(value[8..12].try_into().unwrap()),
            ]);
        }

        let mut mesh = Mesh::new(
            PrimitiveTopology::TriangleList,
            RenderAssetUsages::default(),
        );
        mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, positions);
        let index = wire.index;
        let index_start = index.view_byte_offset as usize;
        let index_count = index.index_count as usize;
        match wire.flags.format() {
            generated::IndexFormat::None => {}
            generated::IndexFormat::U16 => {
                let end = index_start
                    .checked_add(index_count * 2)
                    .context("computing u16 index extent")?;
                let values = bytes
                    .get(index_start..end)
                    .context("upstream indices are outside their mesh view")?;
                mesh.insert_indices(Indices::U16(
                    values
                        .chunks_exact(2)
                        .map(|value| u16::from_le_bytes(value.try_into().unwrap()))
                        .collect(),
                ));
            }
            generated::IndexFormat::U32 => {
                let end = index_start
                    .checked_add(index_count * 4)
                    .context("computing u32 index extent")?;
                let values = bytes
                    .get(index_start..end)
                    .context("upstream indices are outside their mesh view")?;
                mesh.insert_indices(Indices::U32(
                    values
                        .chunks_exact(4)
                        .map(|value| u32::from_le_bytes(value.try_into().unwrap()))
                        .collect(),
                ));
            }
            generated::IndexFormat::U8 => bail!("u8 mesh indices are not supported by Bevy"),
            _ => bail!("unknown upstream index format"),
        }
        Ok(mesh)
    }
}

struct IncomingBevyMesh;

impl N2IncomingComponent for IncomingBevyMesh {
    type Component = Mesh3d;
    const TYPE: ComponentTypeKey = N2MeshComponent::TYPE;

    fn decode(reader: &mut Cursor<&[u8]>, context: &IncomingDecodeContext<'_>) -> Result<Mesh3d> {
        let wire = generated::MeshComponent::jaw_read(reader)?;
        let handle = context
            .asset::<Mesh>(MESH_ASSET_TYPE, wire.asset.id.id)
            .context("mesh component references an unavailable upstream mesh")?;
        Ok(Mesh3d(handle))
    }

    fn mirror(source: &Mesh3d, context: &IncomingMirrorContext<'_>) -> Result<Mesh3d> {
        Ok(Mesh3d(context.asset(&source.0).context(
            "mirroring an upstream mesh without a main-world asset",
        )?))
    }

    fn encode_upstream(
        source: &Mesh3d,
        context: &UpstreamEncodeContext<'_>,
        output: &mut Vec<u8>,
    ) -> Result<()> {
        let (key, id) = context
            .asset(&source.0)
            .context("proposing a mesh outside the upstream mirror")?;
        if key != MESH_ASSET_TYPE {
            bail!("upstream mesh handle resolved to the wrong asset type");
        }
        generated::MeshComponent {
            asset: generated::MeshAssetID { id: AssetID { id } },
        }
        .jaw_write(output)?;
        Ok(())
    }
}

impl N2IncomingComponent for IncomingBevyName {
    type Component = Name;
    const TYPE: ComponentTypeKey = N2Name::TYPE;

    fn decode(reader: &mut Cursor<&[u8]>, _context: &IncomingDecodeContext<'_>) -> Result<Name> {
        let wire = generated::NameComponent::jaw_read(reader)?;
        let name = String::from_utf8(wire.0).context("decoding an upstream UTF-8 name")?;
        Ok(Name::new(name))
    }

    fn mirror(source: &Name, _context: &IncomingMirrorContext<'_>) -> Result<Name> {
        Ok(source.clone())
    }

    fn encode_upstream(
        source: &Name,
        _context: &UpstreamEncodeContext<'_>,
        output: &mut Vec<u8>,
    ) -> Result<()> {
        generated::NameComponentView(source.as_str().as_bytes()).jaw_write(output)?;
        Ok(())
    }
}

struct IncomingBevyTransform;

impl N2IncomingComponent for IncomingBevyTransform {
    type Component = Transform;
    const TYPE: ComponentTypeKey = N2Transform::TYPE;

    fn decode(
        reader: &mut Cursor<&[u8]>,
        _context: &IncomingDecodeContext<'_>,
    ) -> Result<Transform> {
        let wire = generated::TransformComponent::jaw_read(reader)?;
        let position = wire.position;
        let rotation = wire.rotation;
        let scale = wire.scale;
        Ok(Transform {
            translation: BevyVec3::new(position.x, position.y, position.z),
            rotation: Quat::from_xyzw(rotation.x, rotation.y, rotation.z, rotation.w),
            scale: BevyVec3::new(scale.x, scale.y, scale.z),
        })
    }

    fn mirror(source: &Transform, _context: &IncomingMirrorContext<'_>) -> Result<Transform> {
        Ok(*source)
    }

    fn encode_upstream(
        source: &Transform,
        _context: &UpstreamEncodeContext<'_>,
        output: &mut Vec<u8>,
    ) -> Result<()> {
        generated::TransformComponent {
            position: Vec3 {
                x: source.translation.x,
                y: source.translation.y,
                z: source.translation.z,
            },
            rotation: UnitQuaternion {
                x: source.rotation.x,
                y: source.rotation.y,
                z: source.rotation.z,
                w: source.rotation.w,
            },
            scale: Vec3 {
                x: source.scale.x,
                y: source.scale.y,
                z: source.scale.z,
            },
        }
        .jaw_write(output)?;
        Ok(())
    }
}

struct IncomingBevyChildOf;

impl N2IncomingComponent for IncomingBevyChildOf {
    type Component = ChildOf;
    const TYPE: ComponentTypeKey = N2ChildOf::TYPE;

    fn decode(reader: &mut Cursor<&[u8]>, context: &IncomingDecodeContext<'_>) -> Result<ChildOf> {
        let wire = generated::ChildOfComponent::jaw_read(reader)?;
        let parent = context
            .entity(wire.parent.id)
            .context("decoding an unknown upstream parent")?;
        Ok(ChildOf(parent))
    }

    fn mirror(source: &ChildOf, context: &IncomingMirrorContext<'_>) -> Result<ChildOf> {
        let parent = context
            .entity(source.parent())
            .context("mirroring an upstream parent without a main-world entity")?;
        Ok(ChildOf(parent))
    }

    fn encode_upstream(
        source: &ChildOf,
        context: &UpstreamEncodeContext<'_>,
        output: &mut Vec<u8>,
    ) -> Result<()> {
        let parent = context
            .entity(source.parent())
            .context("proposing a parent outside the upstream mirror")?;
        generated::ChildOfComponent {
            parent: generated::EntityID { id: parent },
        }
        .jaw_write(output)?;
        Ok(())
    }
}

struct IncomingBevyVisibility;

impl N2IncomingComponent for IncomingBevyVisibility {
    type Component = Visibility;
    const TYPE: ComponentTypeKey = ComponentTypeKey::new(EXTENSION_CORE, 21);

    fn decode(
        reader: &mut Cursor<&[u8]>,
        _context: &IncomingDecodeContext<'_>,
    ) -> Result<Visibility> {
        Ok(
            match generated::VisibilityComponent::jaw_read(reader)?.value()? {
                generated::VisibilityComponentValue::Inherited => Visibility::Inherited,
                generated::VisibilityComponentValue::Visible => Visibility::Visible,
                generated::VisibilityComponentValue::Invisible => Visibility::Hidden,
            },
        )
    }

    fn mirror(source: &Visibility, _context: &IncomingMirrorContext<'_>) -> Result<Visibility> {
        Ok(*source)
    }

    fn encode_upstream(
        source: &Visibility,
        _context: &UpstreamEncodeContext<'_>,
        output: &mut Vec<u8>,
    ) -> Result<()> {
        let value = match source {
            Visibility::Inherited => generated::VisibilityComponent::Inherited,
            Visibility::Visible => generated::VisibilityComponent::Visible,
            Visibility::Hidden => generated::VisibilityComponent::Invisible,
        };
        value.jaw_write(output)?;
        Ok(())
    }
}

/// Core's protocol identity tables. Each table has an independent numeric ID
/// space, matching the `(AssetTypeID, AssetID)` addressing rule.
#[derive(Resource, Default)]
pub struct CoreAssets {
    pub buffers: AssetTable<N2Buffer>,
    pub environments: AssetTable<N2Environment>,
    pub images: AssetTable<N2Image>,
    pub meshes: AssetTable<N2Mesh>,
    pub pbr_materials: AssetTable<N2PbrMaterial>,
    pub animations: AssetTable<N2Animation>,
    pub anim_samplers: AssetTable<N2AnimSampler>,
    pub pbr_material_feature_sets: AssetTable<N2PbrMaterialFeatureSet>,
}

impl CoreAssets {
    pub(crate) fn set_allocator(&mut self, allocator: u32) -> Result<()> {
        self.buffers.set_allocator(allocator)?;
        self.environments.set_allocator(allocator)?;
        self.images.set_allocator(allocator)?;
        self.meshes.set_allocator(allocator)?;
        self.pbr_materials.set_allocator(allocator)?;
        self.animations.set_allocator(allocator)?;
        self.anim_samplers.set_allocator(allocator)?;
        self.pbr_material_feature_sets.set_allocator(allocator)?;
        Ok(())
    }

    pub(crate) fn pending_operation_count(&self) -> usize {
        self.buffers.pending_operation_count()
            + self.environments.pending_operation_count()
            + self.images.pending_operation_count()
            + self.meshes.pending_operation_count()
            + self.pbr_materials.pending_operation_count()
            + self.animations.pending_operation_count()
            + self.anim_samplers.pending_operation_count()
            + self.pbr_material_feature_sets.pending_operation_count()
    }

    pub(crate) fn commit_pending(&mut self) {
        self.buffers.commit_pending();
        self.environments.commit_pending();
        self.images.commit_pending();
        self.meshes.commit_pending();
        self.pbr_materials.commit_pending();
        self.animations.commit_pending();
        self.anim_samplers.commit_pending();
        self.pbr_material_feature_sets.commit_pending();
    }
}

/// The supported publication path for Core buffers. It prepares the wire
/// source and couples any OOB payload lifetime to the Bevy buffer asset.
#[derive(SystemParam)]
pub struct N2BufferPublisher<'w> {
    core: ResMut<'w, CoreAssets>,
    buffers: ResMut<'w, Assets<N2Buffer>>,
    settings: Res<'w, BufferDeliverySettings>,
    oob: ResMut<'w, OOBAssetResource>,
    oob_payloads: ResMut<'w, Assets<OOBPayload>>,
}

impl N2BufferPublisher<'_> {
    pub fn provision(&mut self, mut buffer: N2Buffer) -> Result<N2AssetId<N2Buffer>> {
        self.prepare(&mut buffer)?;
        self.core.buffers.provision(&mut self.buffers, buffer)
    }

    pub fn replace(&mut self, id: N2AssetId<N2Buffer>, mut buffer: N2Buffer) -> Result<()> {
        self.core
            .buffers
            .state(id)
            .context("replacing an unknown or deleted buffer")?;
        self.prepare(&mut buffer)?;
        self.core.buffers.replace(&mut self.buffers, id, buffer)
    }

    pub fn delete(&mut self, id: N2AssetId<N2Buffer>) -> Result<()> {
        self.core.buffers.delete(id)
    }

    fn prepare(&mut self, buffer: &mut N2Buffer) -> Result<()> {
        prepare_buffer(
            buffer,
            &self.settings,
            Some((&mut self.oob, &mut self.oob_payloads)),
        )
    }
}

fn prepare_buffer(
    buffer: &mut N2Buffer,
    settings: &BufferDeliverySettings,
    mut oob: Option<(&mut OOBAssetResource, &mut Assets<OOBPayload>)>,
) -> Result<()> {
    let has_oob = oob
        .as_ref()
        .is_some_and(|(resource, _)| resource.is_enabled());
    let use_oob = match buffer.delivery {
        BufferDelivery::Inline => false,
        BufferDelivery::OutOfBand => {
            if !has_oob {
                bail!("OOB delivery was requested, but no OOB channels are configured");
            }
            true
        }
        BufferDelivery::Auto => {
            has_oob && settings.should_use_oob(buffer.class, buffer.bytes.len())
        }
    };

    buffer.prepared_source = Some(if use_oob {
        let (resource, payloads) = oob
            .as_mut()
            .context("preparing an OOB buffer without OOB resources")?;
        let (content, payload) = resource.publish(payloads, buffer.bytes.clone())?;
        PreparedBufferSource::OutOfBand {
            content,
            _payload: payload,
        }
    } else {
        PreparedBufferSource::Inline
    });
    Ok(())
}

struct PreparedMeshGeometry {
    bytes: Bytes,
    vertex_count: u32,
    flags: UncompressedFlags,
    bb_min: Vec3,
    bb_max: Vec3,
    position: PositionAttribute,
    index: UncompressedIndex,
}

#[cfg(any())]
struct UpstreamBevyMeshSource;

#[cfg(any())]
impl N2UpstreamAssetSource for UpstreamBevyMeshSource {
    fn collect(world: &World, context: &mut UpstreamAssetProposalContext<'_>) -> Result<()> {
        let meshes = world.resource::<Assets<Mesh>>();
        let entities: Vec<Entity> = context.relevant_entities().collect();
        for entity in entities {
            let Some(mesh3d) = world.get::<Mesh3d>(entity) else {
                continue;
            };
            let source_id: UntypedAssetId = mesh3d.0.id().untyped();
            let source = meshes
                .get(&mesh3d.0)
                .context("proposing an unavailable Bevy mesh")?;
            let geometry = prepare_mesh_geometry(source)
                .context("Bevy mesh cannot be represented by the current Core mesh codec")?;
            let fingerprint = mesh_geometry_fingerprint(&geometry);
            let existing = context.asset_id(source_id);
            if let Some((key, remote)) = existing {
                if key != MESH_ASSET_TYPE {
                    bail!("Bevy mesh is bound to a non-mesh upstream asset type");
                }
                let canonical = context
                    .canonical_asset::<Mesh>(MESH_ASSET_TYPE, remote)
                    .context("upstream mesh binding has no canonical shadow asset")?;
                let canonical_geometry = prepare_mesh_geometry(canonical)
                    .context("canonical upstream mesh is no longer representable")?;
                if mesh_geometry_fingerprint(&canonical_geometry) == fingerprint {
                    continue;
                }
            }

            let buffer_id = context.allocate(BUFFER_ASSET_TYPE)?;
            let mut buffer_content = Vec::new();
            generated::BufferAssetView {
                flags: generated::BufferAssetFlagsUnpack {
                    hint: generated::BufferDownloadHint::IMMEDIATE,
                }
                .into(),
                source: generated::BufferSourceView::Inline(&generated::InlineContentView(
                    geometry.bytes.as_ref(),
                )),
            }
            .jaw_write(&mut buffer_content)?;
            context.modify_asset(BUFFER_ASSET_TYPE, buffer_id, buffer_content);

            let mesh_id = existing
                .map(|(_, remote)| remote)
                .map(Ok)
                .unwrap_or_else(|| context.allocate(MESH_ASSET_TYPE))?;
            let mut mesh_content = Vec::new();
            generated::MeshAsset {
                view: generated::BufferView {
                    offset: 0,
                    length: u64::try_from(geometry.bytes.len())
                        .context("encoding proposed mesh buffer length")?,
                    asset_id: generated::BufferAssetID {
                        id: AssetID { id: buffer_id },
                    },
                },
                vertex_count: geometry.vertex_count,
                flags: geometry.flags,
                bb_min: geometry.bb_min,
                bb_max: geometry.bb_max,
                position: geometry.position,
                index: geometry.index,
                normal: Default::default(),
                tangent: Default::default(),
                uv_0: Default::default(),
                uv_1: Default::default(),
                joint_0: Default::default(),
                joint_1: Default::default(),
                weight_0: Default::default(),
                weight_1: Default::default(),
                morph_targets: MorphTargetList(Vec::new()),
            }
            .jaw_write(&mut mesh_content)?;
            context.modify_asset(MESH_ASSET_TYPE, mesh_id, mesh_content);
            context.bind_main_asset_revision(
                source_id,
                MESH_ASSET_TYPE,
                mesh_id,
                Some(fingerprint),
            );
        }
        Ok(())
    }

    fn fingerprint(world: &World, main: UntypedAssetId, key: AssetTypeKey) -> Result<Option<u64>> {
        if key != MESH_ASSET_TYPE {
            return Ok(None);
        }
        let id = main
            .try_typed::<Mesh>()
            .map_err(|_| "pending mesh has the wrong Bevy asset type")?;
        let Some(mesh) = world.resource::<Assets<Mesh>>().get(id) else {
            return Ok(None);
        };
        Ok(prepare_mesh_geometry(mesh).map(|geometry| mesh_geometry_fingerprint(&geometry)))
    }
}

fn mesh_geometry_fingerprint(geometry: &PreparedMeshGeometry) -> u64 {
    let mut hasher = DefaultHasher::new();
    geometry.bytes.hash(&mut hasher);
    geometry.vertex_count.hash(&mut hasher);
    geometry.flags.format().raw().hash(&mut hasher);
    geometry.flags.primitive_type().raw().hash(&mut hasher);
    let position_offset = geometry.position.common.view_byte_offset;
    let position_stride = geometry.position.common.vertex_stride;
    position_offset.hash(&mut hasher);
    position_stride.hash(&mut hasher);
    geometry.position.format.raw().hash(&mut hasher);
    let index_offset = geometry.index.view_byte_offset;
    let index_count = geometry.index.index_count;
    index_offset.hash(&mut hasher);
    index_count.hash(&mut hasher);
    hasher.finish()
}

fn prepare_mesh_geometry(mesh: &Mesh) -> Option<PreparedMeshGeometry> {
    if mesh.primitive_topology() != PrimitiveTopology::TriangleList {
        return None;
    }
    let VertexAttributeValues::Float32x3(positions) = mesh.attribute(Mesh::ATTRIBUTE_POSITION)?
    else {
        return None;
    };
    if positions.is_empty() {
        return None;
    }

    let mut content = Vec::with_capacity(positions.len() * 12);
    let mut bb_min = [f32::INFINITY; 3];
    let mut bb_max = [f32::NEG_INFINITY; 3];
    for position in positions {
        for axis in 0..3 {
            content.extend_from_slice(&position[axis].to_le_bytes());
            bb_min[axis] = bb_min[axis].min(position[axis]);
            bb_max[axis] = bb_max[axis].max(position[axis]);
        }
    }

    let index_offset = u32::try_from(content.len()).ok()?;
    let (index_format, index_count) = match mesh.indices() {
        None => (generated::IndexFormat::None, 0),
        Some(Indices::U16(indices)) => {
            for index in indices {
                content.extend_from_slice(&index.to_le_bytes());
            }
            (
                generated::IndexFormat::U16,
                u32::try_from(indices.len()).ok()?,
            )
        }
        Some(Indices::U32(indices)) => {
            for index in indices {
                content.extend_from_slice(&index.to_le_bytes());
            }
            (
                generated::IndexFormat::U32,
                u32::try_from(indices.len()).ok()?,
            )
        }
    };

    let flags = generated::UncompressedFlagsUnpack {
        format: index_format,
        has_normal: 0,
        has_tangent: 0,
        has_uv_0: 0,
        has_uv_1: 0,
        has_joint_0: 0,
        has_joint_1: 0,
        has_weight_0: 0,
        has_weight_1: 0,
        has_morph_targets: 0,
        primitive_type: generated::PrimitiveType::Triangles,
    }
    .into();

    Some(PreparedMeshGeometry {
        bytes: Bytes::from(content),
        vertex_count: u32::try_from(positions.len()).ok()?,
        flags,
        bb_min: Vec3 {
            x: bb_min[0],
            y: bb_min[1],
            z: bb_min[2],
        },
        bb_max: Vec3 {
            x: bb_max[0],
            y: bb_max[1],
            z: bb_max[2],
        },
        position: PositionAttribute {
            common: generated::UncompressedAttribCommon {
                view_byte_offset: 0,
                vertex_stride: 12,
            },
            format: generated::PositionFormat::float3,
        },
        index: UncompressedIndex {
            view_byte_offset: index_offset,
            index_count,
        },
    })
}

fn bevy_entity_is_excluded(
    mut entity: Entity,
    excluded: &Query<(), With<NoN2Publish>>,
    parents: &Query<&ChildOf>,
) -> bool {
    loop {
        if excluded.contains(entity) {
            return true;
        }
        let Ok(parent) = parents.get(entity) else {
            return false;
        };
        entity = parent.parent();
    }
}

#[allow(clippy::too_many_arguments)]
fn prepare_bevy_meshes(
    mut source_events: MessageReader<AssetEvent<Mesh>>,
    source_meshes: Res<Assets<Mesh>>,
    mut users: Query<(Entity, &mut Mesh3d)>,
    excluded: Query<(), With<NoN2Publish>>,
    parents: Query<&ChildOf>,
    authority_bindings: Res<AuthorityNativeMeshBindings>,
    mut cache: ResMut<BevyMeshPublicationCache>,
    mut core: ResMut<CoreAssets>,
    mut buffers: ResMut<Assets<N2Buffer>>,
    mut meshes: ResMut<Assets<N2Mesh>>,
    settings: Res<BufferDeliverySettings>,
    mut oob: Option<ResMut<OOBAssetResource>>,
    mut oob_payloads: Option<ResMut<Assets<OOBPayload>>>,
) -> Result<()> {
    for event in source_events.read() {
        let id = match event {
            AssetEvent::Added { id }
            | AssetEvent::Modified { id }
            | AssetEvent::Removed { id }
            | AssetEvent::Unused { id }
            | AssetEvent::LoadedWithDependencies { id } => *id,
        };
        cache.dirty.insert(id);
    }
    cache.epoch = cache.epoch.wrapping_add(1);
    let epoch = cache.epoch;

    for (entity, mut mesh3d) in &mut users {
        if bevy_entity_is_excluded(entity, &excluded, &parents) {
            continue;
        }
        let source_id = mesh3d.0.id();
        if authority_bindings.0.contains_key(&source_id) {
            continue;
        }
        let needs_conversion = cache.dirty.contains(&source_id)
            || cache
                .entries
                .get(&source_id)
                .is_none_or(|entry| !entry.active);

        if !needs_conversion {
            cache.entries.get_mut(&source_id).unwrap().seen_epoch = epoch;
            continue;
        }
        let Some(source) = source_meshes.get(source_id) else {
            if cache
                .entries
                .get(&source_id)
                .is_some_and(|entry| entry.active)
            {
                mesh3d.set_changed();
            }
            continue;
        };
        let Some(geometry) = prepare_mesh_geometry(source) else {
            if cache
                .entries
                .get(&source_id)
                .is_some_and(|entry| entry.active)
            {
                mesh3d.set_changed();
            }
            continue;
        };

        let mut buffer = N2Buffer::new(geometry.bytes.clone(), BufferClass::Geometry);
        let oob_pair = match (&mut oob, &mut oob_payloads) {
            (Some(resource), Some(payloads)) => Some((&mut **resource, &mut **payloads)),
            _ => None,
        };
        prepare_buffer(&mut buffer, &settings, oob_pair)?;

        let existing = cache
            .entries
            .get(&source_id)
            .map(|entry| (entry.buffer_id, entry.mesh_id, entry.active));
        let buffer_id = if let Some((buffer_id, _, _)) = existing {
            core.buffers.replace(&mut buffers, buffer_id, buffer)?;
            buffer_id
        } else {
            core.buffers.provision(&mut buffers, buffer)?
        };
        let buffer_handle = core
            .buffers
            .resolve(&mut buffers, buffer_id)
            .context("resolving the derived N2 mesh buffer")?;
        let mesh = N2Mesh {
            view: BufferSlice {
                buffer: buffer_handle,
                offset: 0,
                length: u64::try_from(geometry.bytes.len())
                    .context("encoding the derived mesh buffer length")?,
            },
            vertex_count: geometry.vertex_count,
            flags: geometry.flags,
            bb_min: geometry.bb_min,
            bb_max: geometry.bb_max,
            position: geometry.position,
            index: geometry.index,
            normal: Default::default(),
            tangent: Default::default(),
            uv_0: Default::default(),
            uv_1: Default::default(),
            joint_0: Default::default(),
            joint_1: Default::default(),
            weight_0: Default::default(),
            weight_1: Default::default(),
            morph_targets: MorphTargetList(Vec::new()),
        };
        let mesh_id = if let Some((_, mesh_id, _)) = existing {
            core.meshes.replace(&mut meshes, mesh_id, mesh)?;
            mesh_id
        } else {
            core.meshes.provision(&mut meshes, mesh)?
        };
        let mesh_handle = core
            .meshes
            .resolve(&mut meshes, mesh_id)
            .context("resolving the derived N2 mesh")?;

        cache.entries.insert(
            source_id,
            BevyMeshPublication {
                buffer_id,
                mesh_id,
                mesh_handle: Some(mesh_handle),
                seen_epoch: epoch,
                active: true,
            },
        );
        cache.dirty.remove(&source_id);
        if existing.is_none_or(|(_, _, was_active)| !was_active) {
            mesh3d.set_changed();
        }
    }

    let mut remove = Vec::new();
    for (source_id, entry) in &mut cache.entries {
        if entry.active && entry.seen_epoch != epoch {
            entry.mesh_handle = None;
            core.meshes.delete(entry.mesh_id)?;
            core.buffers.delete(entry.buffer_id)?;
            entry.active = false;
            remove.push(*source_id);
        }
    }
    for source_id in remove {
        cache.entries.remove(&source_id);
    }
    Ok(())
}

/// Installs the required Core extension asset types.
pub struct CorePlugin;

impl Plugin for CorePlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<N2ExtensionRegistry>();
        app.world_mut()
            .resource_mut::<N2ExtensionRegistry>()
            .register(EXTENSION_CORE);

        // `MeshPlugin` normally owns this initialization. Minimal/headless
        // apps may omit it, while initializing twice would replace Bevy's
        // existing asset storage and duplicate its maintenance systems.
        if !app.world().contains_resource::<Assets<Mesh>>() {
            app.init_asset::<Mesh>();
        }

        app.init_asset::<N2Buffer>()
            .init_asset::<N2Environment>()
            .init_asset::<N2Image>()
            .init_asset::<N2Mesh>()
            .init_asset::<N2PbrMaterial>()
            .init_asset::<N2Animation>()
            .init_asset::<N2AnimSampler>()
            .init_asset::<N2PbrMaterialFeatureSet>()
            .init_resource::<CoreAssets>()
            .init_resource::<BufferDeliverySettings>()
            .init_resource::<BevyMeshPublicationCache>()
            .init_resource::<AuthorityNativeMeshBindings>()
            .register_n2_component::<N2Name>()
            .register_n2_component::<N2SessionTime>()
            .register_n2_component::<N2ProposalTarget>()
            .register_n2_component::<N2TransformProposal>()
            .register_n2_component::<N2ParameterValueProposal>()
            .register_n2_component::<N2SelectionProposal>()
            .register_n2_component::<N2Transform>()
            .register_n2_component::<N2ChildOf>()
            .register_n2_component::<N2MeshComponent>()
            .register_n2_projection::<BevyMeshProjection>()
            .register_n2_projection::<BevyNameProjection>()
            .register_n2_projection::<BevyTransformProjection>()
            .register_n2_projection::<BevyChildOfProjection>()
            .register_n2_projection::<BevyVisibilityProjection>()
            .register_n2_incoming_asset::<IncomingBufferCodec>()
            .register_n2_incoming_asset::<IncomingMeshCodec>()
            .register_n2_incoming_component::<IncomingBevyMesh>()
            .register_n2_incoming_component::<IncomingSessionTime>()
            .register_n2_incoming_component::<IncomingProposalTarget>()
            .register_n2_incoming_component::<IncomingTransformProposal>()
            .register_n2_incoming_component::<IncomingParameterValueProposal>()
            .register_n2_incoming_component::<IncomingSelectionProposal>()
            .register_n2_incoming_component::<IncomingBevyName>()
            .register_n2_incoming_component::<IncomingBevyTransform>()
            .register_n2_incoming_component::<IncomingBevyChildOf>()
            .register_n2_incoming_component::<IncomingBevyVisibility>()
            .add_systems(N2Sync, prepare_bevy_meshes.in_set(N2SyncSet::PrepareAssets));
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use bevy::{
        asset::AssetPlugin,
        prelude::{App, MinimalPlugins},
        shape::Cuboid,
    };

    use super::*;
    use crate::{
        component::{N2BatchStats, N2ComponentPlugin, NoN2Publish},
        generated::JawRead,
        transaction::N2TransactionPlugin,
    };

    #[test]
    fn automatic_delivery_uses_content_specific_limits() {
        let settings = BufferDeliverySettings::default();

        assert!(!settings.should_use_oob(BufferClass::Geometry, 256 * 1024));
        assert!(settings.should_use_oob(BufferClass::Geometry, 256 * 1024 + 1));
        assert!(!settings.should_use_oob(BufferClass::Image, 32 * 1024));
        assert!(settings.should_use_oob(BufferClass::Image, 32 * 1024 + 1));
    }

    #[test]
    fn prepared_inline_buffer_encodes_inline_source() {
        let mut buffer = N2Buffer::new(Bytes::from_static(b"noodles"), BufferClass::Generic)
            .with_download_hint(BufferDownloadHint::Defer);
        buffer.prepared_source = Some(PreparedBufferSource::Inline);

        let mut encoded = Vec::new();
        buffer.encode_wire(&mut encoded).unwrap();
        let decoded = generated::BufferAsset::jaw_read(&mut Cursor::new(encoded)).unwrap();

        assert_eq!(decoded.flags.hint(), generated::BufferDownloadHint::DEFER);
        assert!(matches!(
            decoded.source,
            generated::BufferSource::Inline(generated::InlineContent(bytes))
                if bytes == b"noodles"
        ));
    }

    #[test]
    fn prepared_oob_buffer_encodes_its_content_address() {
        let mut buffer = N2Buffer::new(Bytes::from_static(b"large payload"), BufferClass::Image);
        buffer.prepared_source = Some(PreparedBufferSource::OutOfBand {
            content: generated::OOBContent {
                byte_size: 42,
                sha256: generated::SHA256Digest([7; 32]),
            },
            _payload: Handle::default(),
        });

        let mut encoded = Vec::new();
        buffer.encode_wire(&mut encoded).unwrap();
        let decoded = generated::BufferAsset::jaw_read(&mut Cursor::new(encoded)).unwrap();

        assert!(matches!(
            decoded.source,
            generated::BufferSource::OOB(content)
                if content.byte_size == 42 && content.sha256.0 == [7; 32]
        ));
    }

    fn mesh_test_app() -> App {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default()))
            .add_plugins((
                N2ComponentPlugin,
                crate::peer::N2PeerPlugin,
                N2TransactionPlugin,
                CorePlugin,
            ));
        app
    }

    #[test]
    fn bevy_mesh3d_is_implicitly_published_and_follows_exclusion() {
        let mut app = mesh_test_app();
        let source = app
            .world_mut()
            .resource_mut::<Assets<Mesh>>()
            .add(Mesh::from(Cuboid::default()));
        let entity = app.world_mut().spawn(Mesh3d(source)).id();

        app.update();
        assert_eq!(
            *app.world().resource::<N2BatchStats>(),
            N2BatchStats {
                emitted: true,
                asset_operations: 2,
                created_entities: 1,
                modified_components: 3,
                removed_components: 0,
                deleted_entities: 0,
            }
        );

        app.update();
        assert_eq!(
            *app.world().resource::<N2BatchStats>(),
            N2BatchStats::default()
        );

        app.world_mut().entity_mut(entity).insert(NoN2Publish);
        app.update();
        assert_eq!(
            *app.world().resource::<N2BatchStats>(),
            N2BatchStats {
                emitted: true,
                asset_operations: 2,
                created_entities: 0,
                modified_components: 0,
                removed_components: 0,
                deleted_entities: 1,
            }
        );

        app.world_mut().entity_mut(entity).remove::<NoN2Publish>();
        app.update();
        assert_eq!(
            *app.world().resource::<N2BatchStats>(),
            N2BatchStats {
                emitted: true,
                asset_operations: 2,
                created_entities: 1,
                modified_components: 2,
                removed_components: 0,
                deleted_entities: 0,
            }
        );
    }

    #[test]
    fn shared_bevy_mesh_is_published_once_and_replaced_in_place() {
        let mut app = mesh_test_app();
        let source = app
            .world_mut()
            .resource_mut::<Assets<Mesh>>()
            .add(Mesh::from(Cuboid::default()));
        app.world_mut().spawn(Mesh3d(source.clone()));
        app.world_mut().spawn(Mesh3d(source.clone()));

        app.update();
        let stats = *app.world().resource::<N2BatchStats>();
        assert_eq!(stats.asset_operations, 2);
        assert_eq!(stats.created_entities, 2);
        assert_eq!(stats.modified_components, 5);

        app.world_mut()
            .resource_mut::<Assets<Mesh>>()
            .get_mut(source.id())
            .unwrap()
            .insert_attribute(Mesh::ATTRIBUTE_POSITION, vec![[0.0, 0.0, 0.0]; 24]);
        app.update();

        let stats = *app.world().resource::<N2BatchStats>();
        assert_eq!(stats.asset_operations, 2);
        assert_eq!(stats.created_entities, 0);
        assert_eq!(stats.modified_components, 0);
        let cache = app.world().resource::<BevyMeshPublicationCache>();
        assert_eq!(cache.entries.len(), 1);
        assert!(cache.entries[&source.id()].active);
    }
}
