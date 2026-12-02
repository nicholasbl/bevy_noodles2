pub trait N2IncomingComponent: Send + Sync + 'static {
    type Component: Component;
    const TYPE: ComponentTypeKey;

    fn decode(
        reader: &mut Cursor<&[u8]>,
        context: &IncomingDecodeContext<'_>,
    ) -> Result<Self::Component>;

    fn mirror(
        source: &Self::Component,
        context: &IncomingMirrorContext<'_>,
    ) -> Result<Self::Component>;

    fn encode_upstream(
        source: &Self::Component,
        context: &UpstreamEncodeContext<'_>,
        output: &mut Vec<u8>,
    ) -> Result<()>;
}

#[derive(Clone, Copy)]
struct IncomingComponentRegistration {
    key: ComponentTypeKey,
    modify: fn(&mut World, Option<u32>, u32, &[u8]) -> Result<()>,
    delete: fn(&mut World, &[EntityID]) -> Result<()>,
}

#[derive(Resource, Default)]
pub struct N2IncomingComponentRegistry {
    registrations: Vec<IncomingComponentRegistration>,
}

impl N2IncomingComponentRegistry {
    pub fn registered_types(&self) -> impl Iterator<Item = ComponentTypeKey> + '_ {
        self.registrations.iter().map(|entry| entry.key)
    }
}

pub trait N2IncomingAppExt {
    fn register_n2_incoming_component<T: N2IncomingComponent>(&mut self) -> &mut Self;
}

impl N2IncomingAppExt for App {
    fn register_n2_incoming_component<T: N2IncomingComponent>(&mut self) -> &mut Self {
        self.init_resource::<N2IncomingComponentRegistry>();
        if self
            .world()
            .resource::<N2IncomingComponentRegistry>()
            .registrations
            .iter()
            .any(|entry| entry.key == T::TYPE)
        {
            panic!("duplicate incoming component codec for {:?}", T::TYPE);
        }
        self.world_mut()
            .resource_mut::<N2IncomingComponentRegistry>()
            .registrations
            .push(IncomingComponentRegistration {
                key: T::TYPE,
                modify: modify_component::<T>,
                delete: delete_component::<T>,
            });
        self
    }
}

fn modify_component<T: N2IncomingComponent>(
    world: &mut World,
    origin: Option<u32>,
    count: u32,
    content: &[u8],
) -> Result<()> {
    let mut reader = Cursor::new(content);
    for _ in 0..count {
        let raw = EntityID::jaw_read(&mut reader)?.id;
        reject_local_id(raw)?;
        if let Some(origin) = origin {
            world.resource::<N2Ownership>().validate_write(
                origin,
                raw,
                world.resource::<N2SessionRoster>(),
            )?;
        }
        let entity = world
            .resource::<N2Entities>()
            .resolve(raw)
            .with_context(|| {
                format!("modifying component {:?} on unknown entity {raw}", T::TYPE)
            })?;
        let value = {
            let assets = world.resource::<N2ReplicatedAssets>();
            T::decode(
                &mut reader,
                &IncomingDecodeContext {
                    world,
                    assets: &assets.assets,
                },
            )?
        };
        world.entity_mut(entity).insert(value);
    }
    if reader.position() != content.len() as u64 {
        return Err("trailing bytes in component batch".into());
    }
    Ok(())
}

fn delete_component<T: N2IncomingComponent>(world: &mut World, ids: &[EntityID]) -> Result<()> {
    for id in ids {
        if let Some(entity) = world.resource::<N2Entities>().resolve(id.id) {
            world.entity_mut(entity).remove::<T::Component>();
        }
    }
    Ok(())
}

pub trait N2IncomingAsset: Send + Sync + 'static {
    type Asset: Asset + Clone;
    const TYPE: AssetTypeKey;
    const MIRROR_TO_MAIN: bool = true;
    const IMMUTABLE: bool = false;

    fn decode(
        reader: &mut Cursor<&[u8]>,
        context: &mut IncomingAssetDecodeContext<'_>,
    ) -> Result<Self::Asset>;

    fn project(
        _world: &mut World,
        _value: &Self::Asset,
        _previous: Option<UntypedHandle>,
    ) -> Option<UntypedHandle> {
        None
    }

    fn remove_projection(_world: &mut World, _handle: UntypedHandle) {}
}

#[derive(Clone, Copy)]
struct IncomingAssetRegistration {
    key: AssetTypeKey,
    modify: fn(&mut World, u64, &[u8]) -> Result<()>,
    delete: fn(&mut World, u64) -> Result<()>,
}

#[derive(Resource, Default)]
pub struct N2IncomingAssetRegistry {
    registrations: Vec<IncomingAssetRegistration>,
}

pub trait N2IncomingAssetAppExt {
    fn register_n2_incoming_asset<T: N2IncomingAsset>(&mut self) -> &mut Self;
}

impl N2IncomingAssetAppExt for App {
    fn register_n2_incoming_asset<T: N2IncomingAsset>(&mut self) -> &mut Self {
        self.init_resource::<N2IncomingAssetRegistry>()
            .init_resource::<N2ReplicatedAssets>();
        if !self.world().contains_resource::<Assets<T::Asset>>() {
            self.init_asset::<T::Asset>();
        }
        if self
            .world()
            .resource::<N2IncomingAssetRegistry>()
            .registrations
            .iter()
            .any(|entry| entry.key == T::TYPE)
        {
            panic!("duplicate incoming asset codec for {:?}", T::TYPE);
        }
        self.world_mut()
            .resource_mut::<N2IncomingAssetRegistry>()
            .registrations
            .push(IncomingAssetRegistration {
                key: T::TYPE,
                modify: modify_asset::<T>,
                delete: delete_asset::<T>,
            });
        self
    }
}

fn modify_asset<T: N2IncomingAsset>(world: &mut World, raw: u64, content: &[u8]) -> Result<()> {
    if T::IMMUTABLE
        && let Some(existing) = world
            .resource::<N2ReplicatedAssets>()
            .assets
            .get(&(T::TYPE, raw))
    {
        return if existing.content == content {
            Ok(())
        } else {
            Err("received replacement for an immutable asset".into())
        };
    }
    let value = world.resource_scope(|world, assets: bevy::prelude::Mut<N2ReplicatedAssets>| {
        let mut reader = Cursor::new(content);
        let value = T::decode(
            &mut reader,
            &mut IncomingAssetDecodeContext {
                world,
                assets: &assets.assets,
            },
        )?;
        if reader.position() != content.len() as u64 {
            return Err("trailing bytes in asset payload".into());
        }
        Ok::<_, bevy::ecs::error::BevyError>(value)
    })?;

    let key = (T::TYPE, raw);
    let existing = world
        .resource::<N2ReplicatedAssets>()
        .assets
        .get(&key)
        .map(|entry| {
            (
                entry.handle.clone().typed::<T::Asset>(),
                entry.projection.clone(),
            )
        });
    let projection = T::project(
        world,
        &value,
        existing.as_ref().and_then(|(_, native)| native.clone()),
    );
    if projection.is_none() {
        if let Some(previous) = existing.as_ref().and_then(|(_, native)| native.clone()) {
            T::remove_projection(world, previous);
        }
    }
    let handle = if let Some((handle, _)) = existing {
        world
            .resource_mut::<Assets<T::Asset>>()
            .insert(handle.id(), value)
            .context("replacing a replicated asset")?;
        handle
    } else {
        world.resource_mut::<Assets<T::Asset>>().add(value)
    };
    world.resource_mut::<N2ReplicatedAssets>().insert(
        key,
        MirroredAsset {
            handle: handle.untyped(),
            content: content.to_vec(),
            projection,
        },
    );
    Ok(())
}

pub(crate) fn replicated_asset_snapshot_count(world: &World) -> usize {
    world.resource::<N2ReplicatedAssets>().assets.len()
}

pub(crate) fn refresh_asset_projections<T: N2IncomingAsset>(
    world: &mut World,
    is_affected: impl Fn(&T::Asset) -> bool,
) {
    let storage = world.resource::<Assets<T::Asset>>();
    let updates: Vec<_> = world
        .resource::<N2ReplicatedAssets>()
        .assets
        .iter()
        .filter(|((kind, _), _)| *kind == T::TYPE)
        .filter_map(|(&key, entry)| {
            let handle = entry.handle.clone().typed::<T::Asset>();
            let value = storage.get(&handle).filter(|value| is_affected(value))?;
            Some((key, value.clone(), entry.projection.clone()))
        })
        .collect();
    for (key, value, previous) in updates {
        let projection = T::project(world, &value, previous);
        world
            .resource_mut::<N2ReplicatedAssets>()
            .set_projection(key, projection);
    }
}

pub(crate) fn encode_replicated_asset_snapshot(world: &World, output: &mut Vec<u8>) -> Result<()> {
    let assets = &world.resource::<N2ReplicatedAssets>().assets;
    let mut entries: Vec<_> = assets.iter().collect();
    entries.sort_by_key(|((key, raw), _)| {
        // Feature sets are a prerequisite of materials although their wire tag is higher.
        let order = match *key {
            crate::core::PBR_MATERIAL_FEATURE_SET_ASSET_TYPE => 1,
            crate::core::ENVIRONMENT_ASSET_TYPE => 4,
            crate::core::PBR_MATERIAL_ASSET_TYPE => 5,
            crate::core::ANIM_SAMPLER_ASSET_TYPE => 6,
            crate::core::ANIMATION_ASSET_TYPE => 7,
            _ => key.identifier,
        };
        (
            *key == crate::core::ANIMATION_ASSET_TYPE,
            key.extension,
            order,
            *raw,
        )
    });
    for ((key, raw), asset) in entries {
        // ContentMessage::ModifyAsset
        4u8.jaw_write(output)?;
        key.to_wire().jaw_write(output)?;
        generated::AssetID { id: *raw }.jaw_write(output)?;
        u32::try_from(asset.content.len())?.jaw_write(output)?;
        output.extend_from_slice(&asset.content);
    }
    Ok(())
}

fn delete_asset<T: N2IncomingAsset>(world: &mut World, raw: u64) -> Result<()> {
    let Some(entry) = world
        .resource_mut::<N2ReplicatedAssets>()
        .remove((T::TYPE, raw))
    else {
        return Ok(());
    };
    if let Some(projection) = entry.projection {
        T::remove_projection(world, projection);
    }
    world
        .resource_mut::<Assets<T::Asset>>()
        .remove(entry.handle.typed::<T::Asset>().id());
    Ok(())
}

pub(crate) fn apply_content(
    world: &mut World,
    origin: Option<u32>,
    content: &[ContentMessage],
) -> Result<()> {
    for operation in content {
        match operation {
            ContentMessage::CreateEntities(create) => {
                for wire in &create.list.0 {
                    reject_local_id(wire.id)?;
                    if let Some(origin) = origin {
                        let roster = world.resource::<N2SessionRoster>();
                        world
                            .resource::<N2Ownership>()
                            .validate_create(origin, wire.id, roster)?;
                    }
                    if world.resource::<N2Entities>().resolve(wire.id).is_some() {
                        return Err("creating an already-live entity".into());
                    }
                    let entity = world.spawn(N2Publish).id();
                    world
                        .resource_mut::<N2Entities>()
                        .adopt(entity, wire.id)
                        .map_err(bevy::ecs::error::BevyError::error)?;
                }
            }
            ContentMessage::DeleteEntities(delete) => {
                for wire in &delete.list.0 {
                    reject_local_id(wire.id)?;
                    if let Some(origin) = origin {
                        let roster = world.resource::<N2SessionRoster>();
                        world
                            .resource::<N2Ownership>()
                            .validate_write(origin, wire.id, roster)?;
                    }
                    if let Some(entity) = world.resource::<N2Entities>().resolve(wire.id) {
                        world.resource_mut::<N2Entities>().release(entity);
                        if world.entities().contains(entity) {
                            world.despawn(entity);
                        }
                    }
                }
            }
            ContentMessage::ModifyComponents(modify) => {
                let key = ComponentTypeKey::new(
                    modify.component.extension.id,
                    modify.component.identifier,
                );
                let registration = world
                    .resource::<N2IncomingComponentRegistry>()
                    .registrations
                    .iter()
                    .find(|entry| entry.key == key)
                    .copied()
                    .with_context(|| format!("unknown session component type: {:?}", key))?;
                (registration.modify)(world, origin, modify.count, &modify.content.0)?;
            }
            ContentMessage::DeleteComponents(delete) => {
                for entity in &delete.list.0 {
                    reject_local_id(entity.id)?;
                }
                if let Some(origin) = origin {
                    for entity in &delete.list.0 {
                        let roster = world.resource::<N2SessionRoster>();
                        world
                            .resource::<N2Ownership>()
                            .validate_write(origin, entity.id, roster)?;
                    }
                }
                let key = ComponentTypeKey::new(
                    delete.component.extension.id,
                    delete.component.identifier,
                );
                let registration = world
                    .resource::<N2IncomingComponentRegistry>()
                    .registrations
                    .iter()
                    .find(|entry| entry.key == key)
                    .copied()
                    .with_context(|| format!("unknown session component type: {:?}", key))?;
                (registration.delete)(world, &delete.list.0)?;
            }
            ContentMessage::ModifyAsset(modify) => {
                let key = AssetTypeKey::new(
                    modify.an_asset.asset_type.extension.id,
                    modify.an_asset.asset_type.identifier,
                );
                let raw = modify.an_asset.asset_id.id;
                reject_local_id(raw)?;
                if let Some(origin) = origin {
                    let roster = world.resource::<N2SessionRoster>();
                    if world
                        .resource::<N2ReplicatedAssets>()
                        .assets
                        .contains_key(&(key, raw))
                    {
                        world
                            .resource::<N2Ownership>()
                            .validate_write(origin, raw, roster)?;
                    } else {
                        world
                            .resource::<N2Ownership>()
                            .validate_create(origin, raw, roster)?;
                    }
                }
                let registration = world
                    .resource::<N2IncomingAssetRegistry>()
                    .registrations
                    .iter()
                    .find(|entry| entry.key == key)
                    .copied()
                    .with_context(|| format!("unknown session asset type: {:?}", key))?;
                (registration.modify)(world, raw, &modify.content.0)?;
            }
            ContentMessage::DeleteAsset(delete) => {
                let key = AssetTypeKey::new(
                    delete.an_asset.asset_type.extension.id,
                    delete.an_asset.asset_type.identifier,
                );
                let raw = delete.an_asset.asset_id.id;
                reject_local_id(raw)?;
                if let Some(origin) = origin {
                    let roster = world.resource::<N2SessionRoster>();
                    world
                        .resource::<N2Ownership>()
                        .validate_write(origin, raw, roster)?;
                }
                if let Some(registration) = world
                    .resource::<N2IncomingAssetRegistry>()
                    .registrations
                    .iter()
                    .find(|entry| entry.key == key)
                    .copied()
                {
                    (registration.delete)(world, raw)?;
                }
            }
        }
    }
    Ok(())
}

fn reject_local_id(id: u64) -> Result<()> {
    if crate::code::is_local(id) {
        return Err("replicated content carries a peer-local ID".into());
    }
    Ok(())
}
