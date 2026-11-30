use bevy::{
    math::{Mat4, Vec2 as BevyVec2, Vec4 as BevyVec4},
    prelude::{Commands, Local, Or, PreUpdate, Ref, Without},
};
use generated::{FullFloatInstance, InstanceComponent, InstanceTypeValue, ReducedInstance};

pub use bevy_explicit_instances::{
    ExplicitInstancesPlugin, InstanceBounds, InstanceList, InstanceMaterial3d, pack_instance,
};

const INSTANCE_COMPONENT: ComponentTypeKey =
    ComponentTypeKey::new(EXTENSION_CORE, generated::CORE_COMP_INSTANCE);

#[derive(Clone, Copy, Component)]
struct ReplicatedInstances(InstanceComponent);

impl N2Component for ReplicatedInstances {
    const TYPE: ComponentTypeKey = INSTANCE_COMPONENT;

    fn encode(&self, _world: &World, output: &mut Vec<u8>) -> Result<()> {
        Ok(self.0.jaw_write(output)?)
    }
}

struct IncomingInstances;

impl N2IncomingComponent for IncomingInstances {
    type Component = ReplicatedInstances;
    const TYPE: ComponentTypeKey = INSTANCE_COMPONENT;

    fn decode(
        reader: &mut Cursor<&[u8]>,
        _context: &IncomingDecodeContext<'_>,
    ) -> Result<Self::Component> {
        let wire = InstanceComponent::jaw_read(reader)?;
        instance_view_range(wire)?;
        Ok(ReplicatedInstances(wire))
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
        Ok(source.0.jaw_write(output)?)
    }
}

#[derive(Component)]
struct PublishedInstances(InstanceComponent);

struct PublishedInstancesProjection;

impl N2ComponentProjection for PublishedInstancesProjection {
    type Source = PublishedInstances;
    const TYPE: ComponentTypeKey = INSTANCE_COMPONENT;
    const ANCHOR: bool = true;

    fn encode(source: &Self::Source, _world: &World, output: &mut Vec<u8>) -> Result<()> {
        Ok(source.0.jaw_write(output)?)
    }
}

#[allow(clippy::too_many_arguments)]
fn prepare_instances(
    session: Res<N2SessionStatus>,
    lists: Query<
        (Entity, Ref<InstanceList>, Option<&PublishedInstances>),
        Without<ReplicatedInstances>,
    >,
    excluded: Query<(), With<NoN2Publish>>,
    parents: Query<&ChildOf>,
    mut published: Local<HashMap<Entity, N2AssetId<N2Buffer>>>,
    mut core: ResMut<CoreAssets>,
    mut buffers: ResMut<Assets<N2Buffer>>,
    settings: Res<BufferDeliverySettings>,
    mut oob: Option<ResMut<OOBAssetResource>>,
    mut oob_payloads: Option<ResMut<Assets<OOBPayload>>>,
    mut commands: Commands,
) -> Result<()> {
    if session.phase != N2SessionPhase::Live {
        return Ok(());
    }

    let stale: Vec<_> = published
        .keys()
        .copied()
        .filter(|&entity| {
            !lists.contains(entity) || bevy_entity_is_excluded(entity, &excluded, &parents)
        })
        .collect();
    for entity in stale {
        core.buffers.delete(published[&entity])?;
        published.remove(&entity);
        if let Ok(mut entity) = commands.get_entity(entity) {
            entity.remove::<PublishedInstances>();
        }
    }

    for (entity, list, binding) in &lists {
        let previous = published.get(&entity).copied();
        if (!list.is_changed() && previous.is_some())
            || bevy_entity_is_excluded(entity, &excluded, &parents)
        {
            continue;
        }

        let count = u32::try_from(list.len()).context("encoding the instance count")?;
        let bytes = encode_full_float_instances(&list)?;
        let length = u64::try_from(bytes.len()).context("encoding the instance buffer length")?;
        let mut buffer = N2Buffer::new(bytes, BufferClass::Geometry);
        prepare_buffer(
            &mut buffer,
            &settings,
            oob.as_deref_mut().zip(oob_payloads.as_deref_mut()),
        )?;

        let id = if let Some(id) = previous {
            core.buffers.replace(&mut buffers, id, buffer)?;
            id
        } else {
            let id = core.buffers.provision(&mut buffers, buffer)?;
            published.insert(entity, id);
            id
        };
        let wire = InstanceComponent {
            view: generated::BufferView {
                offset: 0,
                length,
                asset_id: generated::BufferAssetID {
                    id: AssetID { id: id.raw() },
                },
            },
            instance_count: count,
            instance_type: InstanceTypeValue::FullFloat.into(),
            ..Default::default()
        };
        if !binding.is_some_and(|binding| binding.0 == wire) {
            commands.entity(entity).insert(PublishedInstances(wire));
        }
    }
    Ok(())
}

fn encode_full_float_instances(list: &[Mat4]) -> Result<Vec<u8>> {
    let length = list
        .len()
        .checked_mul(size_of::<FullFloatInstance>())
        .context("instance buffer size overflow")?;
    let mut bytes = Vec::with_capacity(length);
    for matrix in list {
        let position = matrix.x_axis;
        let rotation = matrix.y_axis;
        let scale = matrix.z_axis;
        let texture = matrix.w_axis;
        let vec4 = |value: BevyVec4| generated::Vec4 {
            x: value.x,
            y: value.y,
            z: value.z,
            w: value.w,
        };
        FullFloatInstance {
            position: vec4(position.truncate().extend(0.0)),
            rotation: UnitQuaternion {
                x: rotation.x,
                y: rotation.y,
                z: rotation.z,
                w: rotation.w,
            },
            scale: vec4(scale.truncate().extend(0.0)),
            texture: vec4(texture),
        }
        .jaw_write(&mut bytes)?;
    }
    Ok(bytes)
}

fn instance_view_range(wire: InstanceComponent) -> Result<std::ops::Range<usize>> {
    let stride = match wire.instance_type.value()? {
        InstanceTypeValue::FullFloat => size_of::<FullFloatInstance>(),
        InstanceTypeValue::Reduced => size_of::<ReducedInstance>(),
    };
    let size = usize::try_from(wire.instance_count)?
        .checked_mul(stride)
        .context("instance buffer size overflow")?;
    let start = usize::try_from(wire.view.offset)?;
    let length = usize::try_from(wire.view.length)?;
    if length < size {
        bail!("instance buffer view is smaller than the declared instance array");
    }
    let end = start
        .checked_add(length)
        .context("instance buffer view overflow")?;
    Ok(start..end)
}

fn decode_instances(wire: InstanceComponent, buffer: &[u8]) -> Result<InstanceList> {
    let view = buffer
        .get(instance_view_range(wire)?)
        .context("instance buffer view exceeds its buffer")?;
    let count = usize::try_from(wire.instance_count)?;
    let instances: Vec<Mat4> = match wire.instance_type.value()? {
        InstanceTypeValue::FullFloat => view
            .chunks_exact(size_of::<FullFloatInstance>())
            .take(count)
            .map(|bytes| decode_full_float(bytemuck::pod_read_unaligned(bytes)))
            .collect::<Result<_>>()?,
        InstanceTypeValue::Reduced => {
            let min = BevyVec3::new(
                wire.quant_bb_min.x,
                wire.quant_bb_min.y,
                wire.quant_bb_min.z,
            );
            let max = BevyVec3::new(
                wire.quant_bb_max.x,
                wire.quant_bb_max.y,
                wire.quant_bb_max.z,
            );
            let scales = BevyVec2::new(wire.quant_scale.x, wire.quant_scale.y);
            if !min.is_finite()
                || !max.is_finite()
                || !min.cmple(max).all()
                || !scales.is_finite()
                || scales.x > scales.y
            {
                bail!("invalid instance quantization ranges");
            }
            view.chunks_exact(size_of::<ReducedInstance>())
                .take(count)
                .map(|bytes| decode_reduced(bytemuck::pod_read_unaligned(bytes), min, max, scales))
                .collect::<Result<_>>()?
        }
    };
    Ok(InstanceList::new(instances))
}

fn decode_full_float(instance: FullFloatInstance) -> Result<Mat4> {
    let FullFloatInstance {
        position,
        rotation,
        scale,
        texture,
    } = instance;
    pack_wire_instance(
        BevyVec3::new(position.x, position.y, position.z),
        Quat::from_xyzw(rotation.x, rotation.y, rotation.z, rotation.w),
        BevyVec3::new(scale.x, scale.y, scale.z),
        BevyVec2::new(texture.x, texture.y),
        BevyVec2::new(texture.z, texture.w),
    )
}

fn decode_reduced(
    instance: ReducedInstance,
    min: BevyVec3,
    max: BevyVec3,
    scales: BevyVec2,
) -> Result<Mat4> {
    let dequantize = |code: u16, min: f32, max: f32| {
        let fraction = f64::from(code) / f64::from(u16::MAX);
        // Use f64 so wide intervals stay finite and equal endpoints stay exact.
        (f64::from(min) * (1.0 - fraction) + f64::from(max) * fraction) as f32
    };
    let snorm = |code: i16| (f32::from(code) / f32::from(i16::MAX)).max(-1.0);
    let position = BevyVec3::new(
        dequantize(instance.px, min.x, max.x),
        dequantize(instance.py, min.y, max.y),
        dequantize(instance.pz, min.z, max.z),
    );
    let scale = dequantize(instance.s, scales.x, scales.y);
    pack_wire_instance(
        position,
        Quat::from_xyzw(
            snorm(instance.rx),
            snorm(instance.ry),
            snorm(instance.rz),
            snorm(instance.rw),
        ),
        BevyVec3::splat(scale),
        BevyVec2::new(snorm(instance.ttu), snorm(instance.ttv)),
        BevyVec2::new(snorm(instance.tsu), snorm(instance.tsv)),
    )
}

fn pack_wire_instance(
    position: BevyVec3,
    rotation: Quat,
    scale: BevyVec3,
    uv_offset: BevyVec2,
    uv_scale: BevyVec2,
) -> Result<Mat4> {
    let rotation_length = rotation.length_squared();
    if !position.is_finite()
        || !rotation_length.is_finite()
        || rotation_length == 0.0
        || !scale.is_finite()
        || !uv_offset.is_finite()
        || !uv_scale.is_finite()
    {
        bail!("invalid instance transform or UV transform");
    }
    Ok(pack_instance(
        position,
        rotation.normalize(),
        scale,
        uv_offset,
        uv_scale,
    ))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MaterialBindingKind {
    Ordinary,
    Instanced,
}

#[derive(Component)]
struct ReplicatedRenderState {
    /// Keeps the previous allocation alive for a constant-time revision check.
    instance_bytes: Option<Bytes>,
    material_kind: Option<MaterialBindingKind>,
}

type ReplicatedRenderInputs<'a> = (
    Entity,
    Option<Ref<'a, ReplicatedInstances>>,
    Option<Ref<'a, ReplicatedMaterial>>,
    Option<&'a ReplicatedRenderState>,
);

#[allow(clippy::type_complexity)]
fn project_replicated_render_components(
    entities: Query<
        ReplicatedRenderInputs,
        Or<(
            With<ReplicatedInstances>,
            With<ReplicatedMaterial>,
            With<ReplicatedRenderState>,
        )>,
    >,
    core: Res<CoreAssets>,
    replicated: Res<N2ReplicatedAssets>,
    buffers: Res<Assets<N2Buffer>>,
    mut commands: Commands,
) {
    for (entity, instances, material, previous) in &entities {
        let mut entity = commands.entity(entity);
        let bytes = instances.as_ref().and_then(|instances| {
            // The wire reference survives when the buffer is missing or deleted.
            let raw = instances.0.view.asset_id.id.id;
            let id = core
                .buffers
                .storage_id(raw)
                .or_else(|| replicated.storage_id(BUFFER_ASSET_TYPE, raw))?;
            buffers.get(id).map(N2Buffer::bytes)
        });
        let previous_bytes = previous.and_then(|state| state.instance_bytes.as_ref());
        let same_bytes = match (previous_bytes, bytes) {
            (Some(old), Some(new)) => old.as_ptr() == new.as_ptr() && old.len() == new.len(),
            (None, None) => true,
            _ => false,
        };
        if let Some(instances) = &instances {
            if previous.is_none() || instances.is_changed() || !same_bytes {
                let list = bytes.and_then(|bytes| match decode_instances(instances.0, bytes) {
                    Ok(list) => Some(list),
                    Err(error) => {
                        bevy::log::warn!("Ignoring invalid replicated instance list: {error}");
                        None
                    }
                });
                if let Some(list) = list {
                    entity.insert(list);
                } else {
                    entity.remove::<InstanceList>();
                }
            }
        } else if previous_bytes.is_some() {
            entity.remove::<InstanceList>();
        }

        let material_kind = material.as_ref().map(|_| {
            if instances.is_some() {
                MaterialBindingKind::Instanced
            } else {
                MaterialBindingKind::Ordinary
            }
        });
        let kind_changed = previous.and_then(|state| state.material_kind) != material_kind;
        if kind_changed
            || material
                .as_ref()
                .is_some_and(|material| material.is_changed())
        {
            match (material_kind, material) {
                (Some(MaterialBindingKind::Instanced), Some(material)) => {
                    entity.remove::<BevyMaterial>();
                    entity.insert(InstanceMaterial3d(material.0.clone()));
                }
                (Some(MaterialBindingKind::Ordinary), Some(material)) => {
                    entity.remove::<InstanceMaterial3d>();
                    entity.insert(MeshMaterial3d(material.0.clone()));
                }
                _ => {
                    entity.remove::<(BevyMaterial, InstanceMaterial3d)>();
                }
            }
        }
        if instances.is_none() && material_kind.is_none() {
            entity.remove::<ReplicatedRenderState>();
        } else if previous.is_none() || !same_bytes || kind_changed {
            entity.insert(ReplicatedRenderState {
                instance_bytes: bytes.cloned(),
                material_kind,
            });
        }
    }
}
