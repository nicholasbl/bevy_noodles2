struct BevyMeshProjection;

impl N2ComponentProjection for BevyMeshProjection {
    type Source = Mesh3d;
    const TYPE: ComponentTypeKey = N2MeshComponent::TYPE;
    const ANCHOR: bool = true;

    fn is_available(source: &Mesh3d, world: &World) -> bool {
        if replicated_asset_id(world, MESH_ASSET_TYPE, &source.0).is_some() {
            return true;
        }
        world
            .resource::<BevyMeshPublicationCache>()
            .entries
            .get(&source.0.id())
            .is_some_and(|entry| entry.active && entry.mesh_handle.is_some())
    }

    fn encode(source: &Mesh3d, world: &World, output: &mut Vec<u8>) -> Result<()> {
        if let Some(id) = replicated_asset_id(world, MESH_ASSET_TYPE, &source.0) {
            return Ok(generated::MeshComponent {
                asset: generated::MeshAssetID { id: AssetID { id } },
            }
            .jaw_write(output)?);
        }
        let cache = world.resource::<BevyMeshPublicationCache>();
        let handle = cache
            .entries
            .get(&source.0.id())
            .and_then(|entry| entry.mesh_handle.as_ref())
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

struct IncomingBufferCodec;

impl N2IncomingAsset for IncomingBufferCodec {
    type Asset = N2Buffer;
    const TYPE: AssetTypeKey = BUFFER_ASSET_TYPE;
    const MIRROR_TO_MAIN: bool = false;

    fn decode(
        reader: &mut Cursor<&[u8]>,
        context: &mut IncomingAssetDecodeContext<'_>,
    ) -> Result<Self::Asset> {
        let buffer = generated::BufferAsset::jaw_read(reader)?;
        let mut value = match buffer.source {
            generated::BufferSource::Inline(content) => {
                let mut value = N2Buffer::new(content.0, BufferClass::Generic);
                value.prepared_source = Some(PreparedBufferSource::Inline);
                value
            }
            generated::BufferSource::URL(_) => {
                bail!("upstream URL buffers are not supported yet")
            }
            generated::BufferSource::OOB(content) => {
                let (handle, bytes) = context
                    .oob(&content)
                    .context("OOB buffer payload has not been fetched yet")?;
                let mut value = N2Buffer::new(bytes, BufferClass::Generic);
                value.prepared_source = Some(PreparedBufferSource::OutOfBand {
                    content,
                    _payload: handle,
                });
                value
            }
        };
        if buffer.flags.hint() == generated::BufferDownloadHint::DEFER {
            value.download_hint = BufferDownloadHint::Defer;
        }
        Ok(value)
    }
}

struct IncomingMeshCodec;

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
            .asset::<N2Buffer>(BUFFER_ASSET_TYPE, buffer_id)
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

        let positions = read_float_attribute::<3>(bytes, wire.position.common, wire.vertex_count)?;

        let mut mesh = Mesh::new(
            PrimitiveTopology::TriangleList,
            RenderAssetUsages::default(),
        );
        mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, positions);
        if wire.flags.has_normal() != 0 {
            let normal = wire.normal;
            if normal.format != generated::NormalFormat::float3 {
                bail!("unsupported upstream normal format");
            }
            mesh.insert_attribute(
                Mesh::ATTRIBUTE_NORMAL,
                read_float_attribute::<3>(bytes, normal.common, wire.vertex_count)?,
            );
        }
        if wire.flags.has_tangent() != 0 {
            let tangent = wire.tangent;
            if tangent.format != generated::TangentFormat::float4 {
                bail!("unsupported upstream tangent format");
            }
            mesh.insert_attribute(
                Mesh::ATTRIBUTE_TANGENT,
                read_float_attribute::<4>(bytes, tangent.common, wire.vertex_count)?,
            );
        }
        for (present, attribute, channel) in [
            (wire.flags.has_uv_0(), Mesh::ATTRIBUTE_UV_0, wire.uv_0),
            (wire.flags.has_uv_1(), Mesh::ATTRIBUTE_UV_1, wire.uv_1),
        ] {
            if present == 0 {
                continue;
            }
            let uv = match channel.format.value()? {
                generated::UVFormatValue::float2 => {
                    read_float_attribute::<2>(bytes, channel.common, wire.vertex_count)?
                }
                generated::UVFormatValue::normalized_ushort2 => {
                    attribute_values(bytes, channel.common, wire.vertex_count, 4)?
                        .map(|value| {
                            let [u, v] = std::array::from_fn(|axis| {
                                let offset = axis * 2;
                                u16::from_le_bytes(value[offset..offset + 2].try_into().unwrap())
                            });
                            [f32::from(u) / 65535.0, f32::from(v) / 65535.0]
                        })
                        .collect()
                }
            };
            mesh.insert_attribute(attribute, uv);
        }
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

fn read_float_attribute<const N: usize>(
    bytes: &[u8],
    attribute: generated::UncompressedAttribCommon,
    count: u32,
) -> Result<Vec<[f32; N]>> {
    Ok(attribute_values(bytes, attribute, count, N * 4)?
        .map(|value| {
            std::array::from_fn(|axis| {
                let offset = axis * 4;
                f32::from_le_bytes(value[offset..offset + 4].try_into().unwrap())
            })
        })
        .collect())
}

fn attribute_values(
    bytes: &[u8],
    attribute: generated::UncompressedAttribCommon,
    count: u32,
    width: usize,
) -> Result<impl Iterator<Item = &[u8]>> {
    let start = usize::try_from(attribute.view_byte_offset)?;
    let stride = usize::try_from(attribute.vertex_stride)?;
    let count = usize::try_from(count)?;
    if stride < width {
        bail!("upstream attribute stride is too small");
    }
    if count == 0 {
        return Ok(bytes[..0].chunks(stride));
    }
    let end = (count - 1)
        .checked_mul(stride)
        .and_then(|length| start.checked_add(length))
        .and_then(|offset| offset.checked_add(width))
        .context("computing vertex attribute extent")?;
    let values = bytes
        .get(start..end)
        .context("upstream vertex attribute is outside its mesh view")?;
    Ok(values.chunks(stride))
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
