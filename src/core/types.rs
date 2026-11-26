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
    pub(crate) fn from_wire(
        view: generated::BufferView,
        context: &IncomingAssetDecodeContext<'_>,
    ) -> Result<Self> {
        Ok(Self {
            buffer: context
                .handle(BUFFER_ASSET_TYPE, view.asset_id.id.id)
                .context("asset references an unavailable buffer")?,
            offset: view.offset,
            length: view.length,
        })
    }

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

#[derive(Asset, TypePath, Clone)]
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

#[derive(Asset, TypePath, Clone)]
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

#[derive(Asset, TypePath, Clone)]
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

#[derive(Asset, TypePath, Clone)]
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

#[derive(Clone)]
pub struct ComponentAnimationChannel {
    pub sampler: u16,
    pub target: ComponentAnimTarget,
}

/// The dynamic handle retains the target strongly. `asset_type` tells the
/// eventual encoder which typed table performs the reverse ID lookup.
#[derive(Clone)]
pub struct AssetAnimationTarget {
    pub asset_type: AssetTypeKey,
    pub handle: UntypedHandle,
    pub member_index: u16,
    pub sub_index: u16,
}

#[derive(Clone)]
pub struct AssetAnimationChannel {
    pub sampler: u16,
    pub target: AssetAnimationTarget,
}

#[derive(Asset, TypePath, Clone)]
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
