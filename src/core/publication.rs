/// Core's protocol identity tables. Each table has an independent numeric ID
/// space, matching the `(AssetTypeID, AssetID)` addressing rule.
#[derive(Resource, Default)]
pub struct CoreAssets {
    pub buffers: AssetTable<N2Buffer>,
    pub code: AssetTable<crate::code::N2CodeAsset>,
    pub svgs: AssetTable<N2Svg>,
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
        self.code.set_allocator(allocator)?;
        self.svgs.set_allocator(allocator)?;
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
            + self.code.pending_operation_count()
            + self.svgs.pending_operation_count()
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
        self.code.commit_pending();
        self.svgs.commit_pending();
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
    normal: NormalAttribute,
    tangent: TangentAttribute,
    uv_0: UVAttribute,
    uv_1: UVAttribute,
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

    let normals = match mesh.attribute(Mesh::ATTRIBUTE_NORMAL) {
        Some(VertexAttributeValues::Float32x3(normals)) if normals.len() == positions.len() => {
            Some(normals)
        }
        _ => None,
    };
    let mut content = Vec::with_capacity(positions.len() * if normals.is_some() { 24 } else { 12 });
    let mut bb_min = [f32::INFINITY; 3];
    let mut bb_max = [f32::NEG_INFINITY; 3];
    for position in positions {
        for axis in 0..3 {
            content.extend_from_slice(&position[axis].to_le_bytes());
            bb_min[axis] = bb_min[axis].min(position[axis]);
            bb_max[axis] = bb_max[axis].max(position[axis]);
        }
    }

    let normal = if let Some(normals) = normals {
        let offset = u32::try_from(content.len()).ok()?;
        for normal in normals {
            for coordinate in normal {
                content.extend_from_slice(&coordinate.to_le_bytes());
            }
        }
        NormalAttribute {
            common: generated::UncompressedAttribCommon {
                view_byte_offset: offset,
                vertex_stride: 12,
            },
            format: generated::NormalFormat::float3,
        }
    } else {
        NormalAttribute::default()
    };

    let tangent = match mesh.attribute(Mesh::ATTRIBUTE_TANGENT) {
        Some(VertexAttributeValues::Float32x4(tangents)) if tangents.len() == positions.len() => {
            let offset = u32::try_from(content.len()).ok()?;
            for tangent in tangents {
                for coordinate in tangent {
                    content.extend_from_slice(&coordinate.to_le_bytes());
                }
            }
            Some(TangentAttribute {
                common: generated::UncompressedAttribCommon {
                    view_byte_offset: offset,
                    vertex_stride: 16,
                },
                format: generated::TangentFormat::float4,
            })
        }
        _ => None,
    };

    let mut append_uv = |attribute| -> Option<UVAttribute> {
        let Some(VertexAttributeValues::Float32x2(values)) = mesh.attribute(attribute) else {
            return None;
        };
        if values.len() != positions.len() {
            return None;
        }
        let offset = u32::try_from(content.len()).ok()?;
        for uv in values {
            for coordinate in uv {
                content.extend_from_slice(&coordinate.to_le_bytes());
            }
        }
        Some(UVAttribute {
            common: generated::UncompressedAttribCommon {
                view_byte_offset: offset,
                vertex_stride: 8,
            },
            format: generated::UVFormat::float2,
        })
    };
    let uv_0 = append_uv(Mesh::ATTRIBUTE_UV_0);
    let uv_1 = append_uv(Mesh::ATTRIBUTE_UV_1);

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
        has_normal: u8::from(normals.is_some()),
        has_tangent: u8::from(tangent.is_some()),
        has_uv_0: u8::from(uv_0.is_some()),
        has_uv_1: u8::from(uv_1.is_some()),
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
        normal,
        tangent: tangent.unwrap_or_default(),
        uv_0: uv_0.unwrap_or_default(),
        uv_1: uv_1.unwrap_or_default(),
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
    replicated: Res<N2ReplicatedAssets>,
    session: Res<N2SessionStatus>,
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
    if session.phase != N2SessionPhase::Live {
        return Ok(());
    }
    cache.epoch = cache.epoch.wrapping_add(1);
    let epoch = cache.epoch;

    for (entity, mut mesh3d) in &mut users {
        if bevy_entity_is_excluded(entity, &excluded, &parents) {
            continue;
        }
        let source_id = mesh3d.0.id();
        if replicated
            .id_for_handle(MESH_ASSET_TYPE, source_id.untyped())
            .is_some()
        {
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
            normal: geometry.normal,
            tangent: geometry.tangent,
            uv_0: geometry.uv_0,
            uv_1: geometry.uv_1,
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
