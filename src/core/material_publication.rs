use bevy::{color::ColorToPacked, pbr::MeshMaterial3d};

type BevyMaterial = MeshMaterial3d<StandardMaterial>;

const MATERIAL_COMPONENT: ComponentTypeKey =
    ComponentTypeKey::new(EXTENSION_CORE, generated::CORE_COMP_PBR_MATERIAL);

fn encode_material_binding(id: u64, output: &mut Vec<u8>) -> Result<()> {
    generated::PBRMaterialComponent {
        asset: generated::PBRMaterialAssetID { id: AssetID { id } },
    }
    .jaw_write(output)?;
    Ok(())
}

struct BevyMaterialProjection;

impl N2ComponentProjection for BevyMaterialProjection {
    type Source = BevyMaterial;
    const TYPE: ComponentTypeKey = MATERIAL_COMPONENT;

    fn is_available(source: &BevyMaterial, world: &World) -> bool {
        material_binding_id(&source.0, world).is_some()
    }

    fn encode(source: &BevyMaterial, world: &World, output: &mut Vec<u8>) -> Result<()> {
        let id = material_binding_id(&source.0, world)
            .context("encoding an unprepared Bevy material")?;
        encode_material_binding(id, output)
    }
}

struct InstancedMaterialProjection;

impl N2ComponentProjection for InstancedMaterialProjection {
    type Source = InstanceMaterial3d;
    const TYPE: ComponentTypeKey = MATERIAL_COMPONENT;

    fn is_available(source: &Self::Source, world: &World) -> bool {
        material_binding_id(&source.0, world).is_some()
    }

    fn encode(source: &Self::Source, world: &World, output: &mut Vec<u8>) -> Result<()> {
        let id = material_binding_id(&source.0, world)
            .context("encoding an unprepared instance material")?;
        encode_material_binding(id, output)
    }
}

#[derive(Component)]
struct ReplicatedMaterial(Handle<StandardMaterial>);

struct ReplicatedMaterialProjection;

impl N2ComponentProjection for ReplicatedMaterialProjection {
    type Source = ReplicatedMaterial;
    const TYPE: ComponentTypeKey = MATERIAL_COMPONENT;

    fn is_available(source: &Self::Source, world: &World) -> bool {
        material_binding_id(&source.0, world).is_some()
    }

    fn encode(source: &Self::Source, world: &World, output: &mut Vec<u8>) -> Result<()> {
        let id = material_binding_id(&source.0, world)
            .context("encoding an unavailable replicated material")?;
        encode_material_binding(id, output)
    }
}

fn material_binding_id(source: &Handle<StandardMaterial>, world: &World) -> Option<u64> {
    world
        .resource::<BevyMaterialPublicationCache>()
        .entries
        .get(&source.id())
        .map(|entry| entry.material.raw())
        .or_else(|| replicated_asset_id(world, PBR_MATERIAL_ASSET_TYPE, source))
}

struct IncomingBevyMaterial;

impl N2IncomingComponent for IncomingBevyMaterial {
    type Component = ReplicatedMaterial;
    const TYPE: ComponentTypeKey = MATERIAL_COMPONENT;

    fn decode(
        reader: &mut Cursor<&[u8]>,
        context: &IncomingDecodeContext<'_>,
    ) -> Result<Self::Component> {
        let value = generated::PBRMaterialComponent::jaw_read(reader)?;
        let handle = context
            .asset(PBR_MATERIAL_ASSET_TYPE, value.asset.id.id)
            .context("material binding references an unavailable PBR asset")?;
        Ok(ReplicatedMaterial(handle))
    }

    fn mirror(
        source: &Self::Component,
        context: &IncomingMirrorContext<'_>,
    ) -> Result<Self::Component> {
        Ok(ReplicatedMaterial(
            context
                .asset(&source.0)
                .context("mirroring an unavailable PBR asset")?,
        ))
    }

    fn encode_upstream(
        source: &Self::Component,
        context: &UpstreamEncodeContext<'_>,
        output: &mut Vec<u8>,
    ) -> Result<()> {
        let (_, id) = context
            .asset(&source.0)
            .filter(|(key, _)| *key == PBR_MATERIAL_ASSET_TYPE)
            .context("encoding an unmapped PBR material")?;
        encode_material_binding(id, output)
    }
}

struct PublishedMaterial {
    material: N2AssetId<N2PbrMaterial>,
    features: N2AssetId<N2PbrMaterialFeatureSet>,
    flags: PBRMaterialBaseFeatures,
    base: PBRMaterialBase,
    images: Vec<Handle<N2Image>>,
}

#[derive(Resource, Default)]
struct BevyMaterialPublicationCache {
    entries: HashMap<AssetId<StandardMaterial>, PublishedMaterial>,
}

/// Publishes the base PBR properties of StandardMaterial with one protocol asset
/// per Bevy handle. Feature sets receive a new ID when their topology changes.
#[allow(clippy::too_many_arguments)]
fn prepare_bevy_materials(
    source_materials: Res<Assets<StandardMaterial>>,
    session: Res<N2SessionStatus>,
    replicated: Res<N2ReplicatedAssets>,
    mut users: Query<
        (
            Entity,
            Option<&mut BevyMaterial>,
            Option<&mut InstanceMaterial3d>,
        ),
        Or<(With<BevyMaterial>, With<InstanceMaterial3d>)>,
    >,
    excluded: Query<(), With<NoN2Publish>>,
    parents: Query<&ChildOf>,
    mut cache: ResMut<BevyMaterialPublicationCache>,
    mut core: ResMut<CoreAssets>,
    mut materials: ResMut<Assets<N2PbrMaterial>>,
    mut feature_sets: ResMut<Assets<N2PbrMaterialFeatureSet>>,
    mut textures: NativeTextures,
) -> Result<()> {
    if session.phase != N2SessionPhase::Live {
        return Ok(());
    }
    textures.begin_frame();
    let mut handles = HashMap::<AssetId<StandardMaterial>, bool>::default();
    for (entity, ordinary, instanced) in &mut users {
        if bevy_entity_is_excluded(entity, &excluded, &parents) {
            continue;
        }
        let mut binding = if let Some(ordinary) = ordinary {
            ordinary.map_unchanged(|material| &mut material.0)
        } else {
            instanced.unwrap().map_unchanged(|material| &mut material.0)
        };
        let id = binding.id();
        if replicated
            .id_for_handle(PBR_MATERIAL_ASSET_TYPE, id.untyped())
            .is_some()
        {
            continue;
        }
        if let Some(&available_changed) = handles.get(&id) {
            if available_changed {
                binding.set_changed();
            }
            continue;
        }
        let previous = cache.entries.get(&id);
        let source = source_materials.get(id);
        let available_changed = previous.is_some() != source.is_some();
        if let Some(material) = source {
            let (mut flags, mut base) = base_material(material);
            let normal_kind = if material.flip_normal_map_y {
                MaterialTextureKind::FlippedNormal
            } else {
                MaterialTextureKind::Linear
            };
            let slots = [
                (
                    &material.base_color_texture,
                    &material.base_color_channel,
                    MaterialTextureKind::Color,
                    &mut base.color_map,
                    PBRMaterialBaseFeatures::set_has_color_texture as fn(&mut _, _),
                ),
                (
                    &material.metallic_roughness_texture,
                    &material.metallic_roughness_channel,
                    MaterialTextureKind::Linear,
                    &mut base.rm_map,
                    PBRMaterialBaseFeatures::set_has_rm_texture,
                ),
                (
                    &material.occlusion_texture,
                    &material.occlusion_channel,
                    MaterialTextureKind::Linear,
                    &mut base.occ_map,
                    PBRMaterialBaseFeatures::set_has_occ_texture,
                ),
                (
                    &material.normal_map_texture,
                    &material.normal_map_channel,
                    normal_kind,
                    &mut base.normal_map,
                    PBRMaterialBaseFeatures::set_has_normal_map,
                ),
            ];
            let mut images = Vec::new();
            for (texture, channel, kind, reference, set_enabled) in slots {
                let Some(texture) = texture else { continue };
                let Some(image) = textures.prepare(texture.id(), kind, &mut core)? else {
                    continue;
                };
                let index = images.iter().position(|entry| *entry == image).unwrap_or_else(|| {
                    images.push(image);
                    images.len() - 1
                });
                set_enabled(&mut flags, 1);
                reference.set_image_id(index as u8);
                reference.set_channel(match channel {
                    UvChannel::Uv0 => 0,
                    UvChannel::Uv1 => 1,
                });
            }
            if !previous.is_some_and(|entry| {
                entry.flags == flags && entry.base == base && entry.images == images
            }) {
                let old_features = previous.map(|entry| entry.features);
                let features = if let Some(entry) = previous.filter(|entry| entry.flags == flags) {
                    entry.features
                } else {
                    core.pbr_material_feature_sets.provision(
                        &mut feature_sets,
                        N2PbrMaterialFeatureSet {
                            base: flags,
                            extension: MaybePBRMaterialExtendedFeatures::BaseOnly,
                        },
                    )?
                };
                let feature_set = core
                    .pbr_material_feature_sets
                    .resolve(&mut feature_sets, features)
                    .context("resolving the derived N2 material feature set")?;
                let material = N2PbrMaterial {
                    feature_set,
                    base,
                    extension: MaybePBRMaterialExtended::BaseOnly,
                    images: images.clone(),
                };
                let material = if let Some(entry) = previous {
                    core.pbr_materials
                        .replace(&mut materials, entry.material, material)?;
                    entry.material
                } else {
                    core.pbr_materials.provision(&mut materials, material)?
                };
                if let Some(old_features) = old_features.filter(|id| *id != features) {
                    core.pbr_material_feature_sets.delete(old_features)?;
                }
                cache.entries.insert(
                    id,
                    PublishedMaterial {
                        material,
                        features,
                        flags,
                        base,
                        images,
                    },
                );
            }
        } else if let Some(entry) = cache.entries.remove(&id) {
            core.pbr_materials.delete(entry.material)?;
            core.pbr_material_feature_sets.delete(entry.features)?;
        }
        handles.insert(id, available_changed);
        if available_changed {
            binding.set_changed();
        }
    }
    let unused: Vec<_> = cache
        .entries
        .keys()
        .copied()
        .filter(|id| !handles.contains_key(id))
        .collect();
    for id in unused {
        let entry = cache.entries.remove(&id).unwrap();
        core.pbr_materials.delete(entry.material)?;
        core.pbr_material_feature_sets.delete(entry.features)?;
    }
    textures.finish_frame(&mut core)
}

fn base_material(source: &StandardMaterial) -> (PBRMaterialBaseFeatures, PBRMaterialBase) {
    let normalized = |value: f32| (value.clamp(0.0, 1.0) * f32::from(u16::MAX)).round() as u16;
    let (alpha_mode, alpha_cutoff) = match source.alpha_mode {
        AlphaMode::Opaque => (generated::AlphaMode::Opaque, 0.0),
        AlphaMode::Mask(cutoff) => (generated::AlphaMode::Mask, cutoff),
        // The wire format has four alpha modes. Keep unsupported modes visible
        // with ordinary transparency or Bevy's non-MSAA coverage cutoff.
        AlphaMode::Blend | AlphaMode::Add | AlphaMode::Multiply => (generated::AlphaMode::Blend, 0.0),
        AlphaMode::Premultiplied => (generated::AlphaMode::Premultiplied, 0.0),
        AlphaMode::AlphaToCoverage => (generated::AlphaMode::Mask, 0.5),
    };
    let mut flags = PBRMaterialBaseFeatures::default();
    flags.set_unlit(u8::from(source.unlit));
    flags.set_fog_disabled(u8::from(!source.fog_enabled));
    flags.set_alpha(alpha_mode);
    flags.set_culling(match source.cull_mode {
        Some(Face::Front) => generated::FaceCulling::Front,
        Some(Face::Back) => generated::FaceCulling::Back,
        None => generated::FaceCulling::None,
    });
    let [r, g, b, a] = source.base_color.to_srgba().to_u8_array();
    let base = PBRMaterialBase {
        base_color: generated::SRGBA8 { r, g, b, a },
        roughness: generated::NormalizedUShort {
            value: normalized(source.perceptual_roughness),
        },
        metallic: generated::NormalizedUShort {
            value: normalized(source.metallic),
        },
        ior: normalized((source.ior - 1.0) / 4.0),
        alpha_cutoff: generated::NormalizedUShort {
            value: normalized(alpha_cutoff),
        },
        ..Default::default()
    };
    (flags, base)
}
