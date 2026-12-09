use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{Mutex, mpsc},
};

use bevy::{
    camera::visibility::VisibilitySystems,
    ecs::{change_detection::DetectChangesMut, error::Result},
    prelude::*,
};
use bytes::Bytes;
use sha2::{Digest, Sha256};
use wasmtime::{
    Caller, Config, Engine, Linker, Memory, Module, Store, StoreLimits, StoreLimitsBuilder,
    TypedFunc,
};

use super::{CODE_ASSET_TYPE, CodeSystems, N2CodeInstance, N2CodeSettings, N2LocalIds, is_local};
use crate::{
    asset::{AssetTable, AssetTypeKey, N2Asset},
    component::{N2ComponentRegistry, NoN2Publish},
    core::{BUFFER_ASSET_TYPE, CoreAssets, N2Buffer},
    entity::N2Entities,
    generated::{self as wire, JawRead},
    peer::{N2ReplicatedAssets, N2SessionPhase, N2SessionStatus},
};

#[path = "commands.rs"]
mod commands;
use commands::{DENIED, INVALID, LIMIT};

pub(super) const BUFFER_TAG: u16 = wire::CORE_ASSET_BUFFER;
pub(super) const MAX_LOCAL_CONTENT: usize = 512;
pub(super) const MAX_PRIVATE_BYTES: usize = 4 * 1024 * 1024;
const MAX_MODULE_BYTES: usize = 1024 * 1024;
const MAX_COMMAND_BYTES: usize = 64 * 1024;
const MAX_BINDINGS: usize = 64;
const MAX_READ_ASSETS: usize = 256;
const MAX_HOST_CALLS: usize = 256;
const MAX_INSTANCES: usize = 16;
const MAX_QUEUED_DELIVERIES: usize = 128;
const MAX_CALLBACKS_PER_UPDATE: usize = 16;
const FUEL: u64 = 100_000;

const ABSENT: i32 = -2;
const SHORT: i32 = -4;

type Key = (u32, u64);
type EventKey = (u64, u16);

#[derive(Clone, Default)]
pub(super) struct LocalEntity {
    pub(super) components: HashMap<u16, Vec<u8>>,
}

#[derive(Clone)]
pub(super) struct Buffer {
    pub(super) payload: Bytes,
    pub(super) bytes: Bytes,
}

#[derive(Clone, Default)]
pub(super) struct PrivateContent {
    pub(super) entities: HashMap<u64, LocalEntity>,
    pub(super) buffers: HashMap<u64, Buffer>,
    pub(super) entity_reservations: HashSet<u64>,
    pub(super) buffer_reservations: HashSet<u64>,
}

impl PrivateContent {
    pub(super) fn byte_len(&self) -> usize {
        self.entities
            .values()
            .flat_map(|entity| entity.components.values())
            .map(Vec::len)
            .sum::<usize>()
            + self
                .buffers
                .values()
                .map(|buffer| buffer.payload.len())
                .sum::<usize>()
    }

    fn len(&self) -> usize {
        self.entities.len()
            + self.buffers.len()
            + self.entity_reservations.len()
            + self.buffer_reservations.len()
    }
}

#[derive(Default)]
struct ReadView {
    entities: HashSet<u64>,
    allowed_assets: HashSet<Key>,
    components: HashMap<Key, Bytes>,
    assets: HashMap<Key, Bytes>,
    buffers: HashMap<u64, Bytes>,
}

pub(super) struct GuestData {
    limits: StoreLimits,
    ids: N2LocalIds,
    active: bool,
    failed: bool,
    input: Bytes,
    calls_left: usize,
    reads: ReadView,
    pub(super) staged: PrivateContent,
    pub(super) bound_entities: HashSet<u64>,
    pub(super) event_scopes: HashMap<EventKey, wire::EventScopeValue>,
    pub(super) events: Vec<wire::CodeEventInput>,
    pub(super) node: u32,
    write_budget: usize,
    copy_budget: usize,
}

struct Guest {
    store: Store<GuestData>,
    init: TypedFunc<i32, i32>,
    event: TypedFunc<i32, i32>,
    private: PrivateContent,
    projection: HashMap<u64, Entity>,
}

#[derive(Clone)]
struct Source {
    declaration: wire::CodeInstanceComponent,
    bytes: Bytes,
    digest: [u8; 32],
}

impl Source {
    fn matches(&self, other: &Self) -> bool {
        self.declaration == other.declaration
            && self.digest == other.digest
            && self.bytes.len() == other.bytes.len()
            && (self.bytes.as_ptr() == other.bytes.as_ptr() || self.bytes == other.bytes)
    }
}

type CompileResult = std::result::Result<Option<Module>, String>;

#[derive(Resource, Default)]
struct Runtime {
    engine: Option<Engine>,
    running: HashMap<u64, (Source, Guest)>,
    compiling: HashMap<u64, (Source, Mutex<mpsc::Receiver<CompileResult>>)>,
    unavailable: HashMap<u64, Source>,
    sealed: HashSet<u64>,
    removed: HashSet<u64>,
    inbox: VecDeque<(u64, wire::CodeEventInput)>,
}

pub(super) fn status(world: &World, entity: Entity) -> Option<super::N2CodeStatus> {
    use super::N2CodeStatus;
    let id = world
        .get_resource::<N2Entities>()?
        .get_live(entity)?
        .to_bits();
    let runtime = world.get_resource::<Runtime>()?;
    Some(if runtime.sealed.contains(&id) {
        N2CodeStatus::Sealed
    } else if runtime.running.contains_key(&id) {
        N2CodeStatus::Running
    } else {
        N2CodeStatus::Inactive
    })
}

#[derive(Component)]
struct LocalOverride(u64);

#[derive(Component)]
struct GuestEntity(u64);

pub(super) fn install(app: &mut App) {
    app.init_resource::<Runtime>()
        .init_resource::<VisibilityMask>()
        .add_observer(on_declaration_removed)
        .add_systems(PreUpdate, update.after(CodeSystems::Events))
        .add_systems(
            PostUpdate,
            restore_visibility.before(VisibilitySystems::VisibilityPropagate),
        )
        .add_systems(
            PostUpdate,
            mask_visibility
                .in_set(CodeSystems::VisibilityOverrides)
                .after(restore_visibility)
                .after(VisibilitySystems::VisibilityPropagate)
                .before(VisibilitySystems::CheckVisibility),
        );
}

fn on_declaration_removed(
    event: On<Remove<N2CodeInstance>>,
    ids: Res<N2Entities>,
    runtime: Option<ResMut<Runtime>>,
) {
    let Some(mut runtime) = runtime else { return };
    if let Some(id) = ids.get(event.entity).map(|id| id.to_bits())
        && (runtime.running.contains_key(&id) || runtime.compiling.contains_key(&id))
    {
        runtime.removed.insert(id);
    }
}

fn event_key(event: &wire::CodeEventInput) -> EventKey {
    let event = match event {
        wire::CodeEventInput::Broadcast(event) => event.event_type,
        wire::CodeEventInput::Local(event) => event.event_type,
    };
    (event.registry.id, event.definition_identifier)
}

pub(crate) fn record_event(world: &mut World, event: wire::CodeEventInput) {
    let Some(mut runtime) = world.get_resource_mut::<Runtime>() else {
        return;
    };
    let key = event_key(&event);
    let available = MAX_QUEUED_DELIVERIES.saturating_sub(runtime.inbox.len());
    let recipients: Vec<_> = runtime
        .running
        .iter()
        .filter(|(_, (source, _))| {
            source
                .declaration
                .subscriptions
                .0
                .iter()
                .any(|subscription| {
                    key == (subscription.registry.id, subscription.definition_identifier)
                })
        })
        .map(|(&id, _)| id)
        .take(available)
        .collect();
    runtime
        .inbox
        .extend(recipients.into_iter().map(|id| (id, event.clone())));
}

fn update(world: &mut World) {
    world.resource_scope(|world, mut runtime: Mut<Runtime>| runtime.update(world));
}

impl Runtime {
    fn update(&mut self, world: &mut World) {
        let status = *world.resource::<N2SessionStatus>();
        let enabled =
            world.resource::<N2CodeSettings>().enabled && status.phase == N2SessionPhase::Live;
        if !enabled {
            for (_, (_, guest)) in self.running.drain() {
                guest.stop(world);
            }
            self.inbox.clear();
            self.compiling.retain(|_, (_, task)| {
                matches!(
                    task.get_mut().unwrap().try_recv(),
                    Err(mpsc::TryRecvError::Empty)
                )
            });
            self.unavailable.clear();
            return;
        }

        let mut declarations = world.query::<(Entity, &N2CodeInstance)>();
        let ids = world.resource::<N2Entities>();
        let current: HashMap<_, _> = declarations
            .iter(world)
            .filter_map(|(entity, instance)| {
                let id = ids.get_live(entity)?.to_bits();
                if is_local(id) || self.sealed.contains(&id) {
                    return None;
                }
                resolve_source(world, &instance.0).map(|source| (id, source))
            })
            .collect();

        let stopped: Vec<_> = self
            .running
            .iter()
            .filter(|(id, (source, _))| {
                self.removed.contains(id)
                    || !current
                        .get(id)
                        .is_some_and(|candidate| source.matches(candidate))
            })
            .map(|(&id, _)| id)
            .collect();
        for id in stopped {
            self.inbox.retain(|(target, _)| *target != id);
            self.running.remove(&id).unwrap().1.stop(world);
        }

        let mut ready = Vec::new();
        self.compiling.retain(
            |&id, (source, task)| match task.get_mut().unwrap().try_recv() {
                Err(mpsc::TryRecvError::Empty) => true,
                result => {
                    if !self.removed.contains(&id)
                        && current
                            .get(&id)
                            .is_some_and(|candidate| source.matches(candidate))
                    {
                        let result =
                            result.unwrap_or_else(|_| Err("compiler worker stopped".into()));
                        ready.push((id, source.clone(), result));
                    }
                    false
                }
            },
        );

        let mut remaining = MAX_CALLBACKS_PER_UPDATE;
        for (id, source, module) in ready {
            let module = match module {
                Ok(Some(module)) => module,
                Ok(None) => {
                    self.unavailable.insert(id, source);
                    continue;
                }
                Err(error) => {
                    self.seal(id, &error);
                    continue;
                }
            };
            remaining -= 1;
            let result = Guest::new(
                self.engine.as_ref().unwrap(),
                &module,
                world.resource::<N2LocalIds>().clone(),
            )
            .and_then(|mut guest| {
                let input = commands::encode(&wire::CodeInitInput {
                    instance: wire::EntityID { id },
                    bindings: source.declaration.bindings.clone(),
                    subscriptions: source.declaration.subscriptions.clone(),
                })?;
                guest.invoke(
                    world,
                    &source,
                    input,
                    guest.init.clone(),
                    status.local_node.unwrap_or(0),
                )?;
                Ok(guest)
            });
            match result {
                Ok(guest) => {
                    self.running.insert(id, (source, guest));
                }
                Err(error) => self.seal(id, &error.to_string()),
            }
        }
        self.removed.retain(|id| self.compiling.contains_key(id));

        self.unavailable
            .retain(|id, old| current.get(id).is_some_and(|source| old.matches(source)));
        let mut eligible: Vec<_> = current.into_iter().collect();
        eligible.sort_by_key(|(id, _)| *id);
        for (id, source) in eligible {
            if self.compiling.len() >= 2
                || self.running.len() + self.compiling.len() >= MAX_INSTANCES
                || self.sealed.len() >= 4096
            {
                break;
            }
            if self.running.contains_key(&id)
                || self.compiling.contains_key(&id)
                || self.unavailable.contains_key(&id)
                || self.sealed.contains(&id)
            {
                continue;
            }
            if let Err(error) = self.compile(id, source) {
                self.seal(id, &error.to_string());
            }
        }

        for _ in 0..remaining {
            let Some((id, event)) = self.inbox.pop_front() else {
                break;
            };
            let Some((source, mut guest)) = self.running.remove(&id) else {
                continue;
            };
            let result = commands::encode(&event).and_then(|input| {
                guest.invoke(
                    world,
                    &source,
                    input,
                    guest.event.clone(),
                    status.local_node.unwrap_or(0),
                )
            });
            match result {
                Ok(()) => {
                    self.running.insert(id, (source, guest));
                }
                Err(error) => {
                    guest.stop(world);
                    self.seal(id, &error.to_string());
                }
            }
        }
    }

    fn seal(&mut self, id: u64, error: &str) {
        self.sealed.insert(id);
        self.inbox.retain(|(target, _)| *target != id);
        bevy::log::warn!("NOODLES2 sealed Wasm declaration {id}: {error}");
    }

    fn compile(&mut self, id: u64, source: Source) -> Result<()> {
        if self.engine.is_none() {
            let mut config = Config::new();
            config
                .consume_fuel(true)
                .wasm_simd(false)
                .wasm_relaxed_simd(false)
                .wasm_multi_memory(false)
                .wasm_memory64(false)
                .wasm_multi_value(false);
            self.engine = Some(Engine::new(&config).map_err(|error| error.to_string())?);
        }
        let engine = self.engine.as_ref().unwrap().clone();
        let bytes = source.bytes.clone();
        let digest = source.digest;
        let (tx, rx) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("noodles-wasm-compile".into())
            .spawn(move || {
                let actual: [u8; 32] = Sha256::digest(&bytes).into();
                let module = if actual == digest {
                    Module::from_binary(&engine, &bytes)
                        .map(Some)
                        .map_err(|error| error.to_string())
                } else {
                    Ok(None)
                };
                let _ = tx.send(module);
            })?;
        self.compiling.insert(id, (source, Mutex::new(rx)));
        Ok(())
    }
}

fn storage<'a, T: N2Asset>(world: &'a World, table: &AssetTable<T>, id: u64) -> Option<&'a T> {
    let id = table.storage_id(id).or_else(|| {
        world
            .resource::<N2ReplicatedAssets>()
            .storage_id(T::TYPE, id)
    })?;
    world.get_resource::<Assets<T>>()?.get(id)
}

fn buffer_bytes(world: &World, raw: u64) -> Option<&Bytes> {
    storage(world, &world.resource::<CoreAssets>().buffers, raw).map(N2Buffer::bytes)
}

fn type_bits(extension: u16, id: u16) -> u32 {
    u32::from(extension) | u32::from(id) << 16
}

fn asset_type(asset: wire::AnAsset) -> AssetTypeKey {
    AssetTypeKey::new(asset.asset_type.extension.id, asset.asset_type.identifier)
}

fn asset_payload(world: &World, kind: AssetTypeKey, raw: u64) -> Option<Bytes> {
    if let Some(bytes) = world.resource::<N2ReplicatedAssets>().payload(kind, raw) {
        return (bytes.len() <= MAX_PRIVATE_BYTES).then(|| Bytes::copy_from_slice(bytes));
    }
    let core = world.resource::<CoreAssets>();
    let mut out = Vec::new();
    macro_rules! encode {
        ($table:expr) => {
            storage(world, $table, raw)?.encode(world, &mut out).ok()?
        };
    }
    match kind {
        crate::core::BUFFER_ASSET_TYPE => {
            if buffer_bytes(world, raw)?.len() > MAX_PRIVATE_BYTES {
                return None;
            }
            encode!(&core.buffers);
        }
        CODE_ASSET_TYPE => encode!(&core.code),
        crate::core::IMAGE_ASSET_TYPE => encode!(&core.images),
        crate::core::MESH_ASSET_TYPE => encode!(&core.meshes),
        crate::core::PBR_MATERIAL_ASSET_TYPE => encode!(&core.pbr_materials),
        crate::core::PBR_MATERIAL_FEATURE_SET_ASSET_TYPE => {
            encode!(&core.pbr_material_feature_sets)
        }
        crate::core::ANIMATION_ASSET_TYPE => encode!(&core.animations),
        crate::core::ANIM_SAMPLER_ASSET_TYPE => encode!(&core.anim_samplers),
        crate::core::ENVIRONMENT_ASSET_TYPE => encode!(&core.environments),
        _ => return None,
    }
    (out.len() <= MAX_PRIVATE_BYTES).then(|| out.into())
}

fn has_asset(world: &World, kind: AssetTypeKey, id: u64) -> bool {
    let core = world.resource::<CoreAssets>();
    if world
        .resource::<N2ReplicatedAssets>()
        .payload(kind, id)
        .is_some()
    {
        return true;
    }
    match kind {
        crate::core::BUFFER_ASSET_TYPE => storage(world, &core.buffers, id).is_some(),
        CODE_ASSET_TYPE => storage(world, &core.code, id).is_some(),
        crate::core::IMAGE_ASSET_TYPE => storage(world, &core.images, id).is_some(),
        crate::core::MESH_ASSET_TYPE => storage(world, &core.meshes, id).is_some(),
        crate::core::PBR_MATERIAL_ASSET_TYPE => storage(world, &core.pbr_materials, id).is_some(),
        crate::core::PBR_MATERIAL_FEATURE_SET_ASSET_TYPE => {
            storage(world, &core.pbr_material_feature_sets, id).is_some()
        }
        crate::core::ANIMATION_ASSET_TYPE => storage(world, &core.animations, id).is_some(),
        crate::core::ANIM_SAMPLER_ASSET_TYPE => storage(world, &core.anim_samplers, id).is_some(),
        crate::core::ENVIRONMENT_ASSET_TYPE => storage(world, &core.environments, id).is_some(),
        _ => false,
    }
}

fn resolve_source(world: &World, declaration: &wire::CodeInstanceComponent) -> Option<Source> {
    if declaration.bindings.0.len() > MAX_BINDINGS
        || declaration.subscriptions.0.len() > MAX_BINDINGS
        || super::validate_instance(declaration).is_err()
    {
        return None;
    }
    let code = &storage(
        world,
        &world.resource::<CoreAssets>().code,
        declaration.code.id.id,
    )?
    .0;
    if code.abi_version != wire::CODE_ABI_VERSION {
        return None;
    }
    let start = usize::try_from(code.module.offset).ok()?;
    let length = usize::try_from(code.module.length).ok()?;
    if length > MAX_MODULE_BYTES {
        return None;
    }
    let bytes = buffer_bytes(world, code.module.asset_id.id.id)?;
    let end = start.checked_add(length)?;
    if end > bytes.len() {
        return None;
    }
    let ids = world.resource::<N2Entities>();
    for binding in &declaration.bindings.0 {
        match binding.target {
            wire::CodeBindingTarget::Entity(entity)
                if ids
                    .resolve(entity.id)
                    .is_some_and(|e| world.entities().contains(e)) => {}
            wire::CodeBindingTarget::Asset(asset)
                if has_asset(world, asset_type(asset), asset.asset_id.id) => {}
            _ => return None,
        }
    }
    Some(Source {
        declaration: declaration.clone(),
        bytes: bytes.slice(start..end),
        digest: code.sha256.0,
    })
}

fn read_view(world: &World, source: &Source, private: &PrivateContent) -> ReadView {
    let mut view = ReadView::default();
    let mut budget = MAX_PRIVATE_BYTES;
    let ids = world.resource::<N2Entities>();
    let mut assets = VecDeque::new();
    for binding in &source.declaration.bindings.0 {
        match binding.target {
            wire::CodeBindingTarget::Entity(id) => {
                view.entities.insert(id.id);
                let Some(entity) = ids.resolve(id.id) else {
                    continue;
                };
                for registration in &world.resource::<N2ComponentRegistry>().registrations {
                    if !registration.contains(world, entity) {
                        continue;
                    }
                    let mut bytes = Vec::new();
                    let key = registration.key;
                    let effective = (key.extension == wire::EXTENSION_CORE
                        && key.identifier == wire::CORE_COMP_PARAM_STATE)
                        .then(|| world.get::<crate::parameter::N2EffectiveParamState>(entity))
                        .flatten();
                    let encoded = if let Some(effective) = effective {
                        match commands::encode(&effective.0) {
                            Ok(value) => {
                                bytes = value;
                                true
                            }
                            Err(_) => false,
                        }
                    } else {
                        registration
                            .encode(world, entity, &mut bytes)
                            .unwrap_or(false)
                    };
                    if encoded && bytes.len() <= budget {
                        let mut payload = bytes.as_slice();
                        if key.extension == wire::EXTENSION_CORE {
                            match key.identifier {
                                wire::CORE_COMP_MESH => {
                                    if let Ok(mesh) = wire::MeshComponent::jaw_read(&mut payload) {
                                        assets.push_back((
                                            crate::core::MESH_ASSET_TYPE,
                                            mesh.asset.id.id,
                                        ));
                                    }
                                }
                                wire::CORE_COMP_PBR_MATERIAL => {
                                    if let Ok(material) =
                                        wire::PBRMaterialComponent::jaw_read(&mut payload)
                                    {
                                        assets.push_back((
                                            crate::core::PBR_MATERIAL_ASSET_TYPE,
                                            material.asset.id.id,
                                        ));
                                    }
                                }
                                wire::CORE_COMP_INSTANCE => {
                                    if let Ok(instances) =
                                        wire::InstanceComponent::jaw_read(&mut payload)
                                    {
                                        assets.push_back((
                                            BUFFER_ASSET_TYPE,
                                            instances.view.asset_id.id.id,
                                        ));
                                    }
                                }
                                _ => {}
                            }
                        }
                        budget -= bytes.len();
                        view.components.insert(
                            (type_bits(key.extension, key.identifier), id.id),
                            bytes.into(),
                        );
                    }
                }
            }
            wire::CodeBindingTarget::Asset(asset) => {
                assets.push_back((asset_type(asset), asset.asset_id.id));
            }
        }
    }
    while let Some((kind, raw)) = assets.pop_front() {
        if view.allowed_assets.len() >= MAX_READ_ASSETS {
            break;
        }
        let key = (type_bits(kind.extension, kind.identifier), raw);
        if is_local(raw) || !view.allowed_assets.insert(key) {
            continue;
        }
        if kind == BUFFER_ASSET_TYPE
            && let Some(bytes) = buffer_bytes(world, raw)
        {
            view.buffers.insert(raw, bytes.clone());
        }
        if let Some(payload) = asset_payload(world, kind, raw).filter(|bytes| bytes.len() <= budget)
        {
            let mut bytes = payload.as_ref();
            match kind {
                crate::core::MESH_ASSET_TYPE | crate::core::IMAGE_ASSET_TYPE => {
                    if let Ok(view) = wire::BufferView::jaw_read(&mut bytes) {
                        assets.push_back((BUFFER_ASSET_TYPE, view.asset_id.id.id));
                    }
                }
                crate::core::ANIM_SAMPLER_ASSET_TYPE => {
                    if let Ok(sampler) = wire::AnimSamplerAsset::jaw_read(&mut bytes) {
                        assets.push_back((BUFFER_ASSET_TYPE, sampler.input.asset_id.id.id));
                        assets.push_back((BUFFER_ASSET_TYPE, sampler.output.asset_id.id.id));
                    }
                }
                crate::core::PBR_MATERIAL_ASSET_TYPE => {
                    if let Ok(material) = wire::PBRMaterialAsset::jaw_read(&mut bytes) {
                        assets.push_back((
                            crate::core::PBR_MATERIAL_FEATURE_SET_ASSET_TYPE,
                            material.feature_set.id.id,
                        ));
                        assets.extend(
                            material
                                .table
                                .0
                                .into_iter()
                                .take(MAX_READ_ASSETS)
                                .map(|id| (crate::core::IMAGE_ASSET_TYPE, id.id.id)),
                        );
                    }
                }
                CODE_ASSET_TYPE => {
                    if let Ok(code) = wire::CodeAsset::jaw_read(&mut bytes) {
                        assets.push_back((BUFFER_ASSET_TYPE, code.module.asset_id.id.id));
                    }
                }
                _ => {}
            }
            budget -= payload.len();
            view.assets.insert(key, payload);
        }
    }
    for (&id, entity) in &private.entities {
        view.entities.insert(id);
        for (&kind, bytes) in &entity.components {
            view.components.insert(
                (type_bits(wire::EXTENSION_CORE, kind), id),
                Bytes::copy_from_slice(bytes),
            );
        }
    }
    for (&id, buffer) in &private.buffers {
        view.allowed_assets
            .insert((type_bits(wire::EXTENSION_CORE, BUFFER_TAG), id));
        view.assets.insert(
            (type_bits(wire::EXTENSION_CORE, BUFFER_TAG), id),
            buffer.payload.clone(),
        );
        view.buffers.insert(id, buffer.bytes.clone());
    }
    view
}

impl Guest {
    fn new(engine: &Engine, module: &Module, ids: N2LocalIds) -> Result<Self> {
        let mut linker = Linker::new(engine);
        install_imports(&mut linker)?;
        let mut store = Store::new(
            engine,
            GuestData {
                limits: StoreLimitsBuilder::new()
                    .memory_size(16 * 1024 * 1024)
                    .memories(1)
                    .table_elements(4096)
                    .tables(2)
                    .instances(1)
                    .build(),
                ids,
                active: false,
                failed: false,
                input: Bytes::new(),
                calls_left: 0,
                reads: ReadView::default(),
                staged: PrivateContent::default(),
                bound_entities: HashSet::new(),
                event_scopes: HashMap::new(),
                events: Vec::new(),
                node: 0,
                write_budget: 0,
                copy_budget: 0,
            },
        );
        store.limiter(|state| &mut state.limits);
        store.set_fuel(FUEL).map_err(|error| error.to_string())?;
        let instance = linker
            .instantiate(&mut store, module)
            .map_err(|error| error.to_string())?;
        if store.data().failed {
            return Err("guest called an import from its start function".into());
        }
        let memory = instance
            .get_memory(&mut store, "memory")
            .ok_or("guest must export memory")?;
        if memory.ty(&store).is_64() || memory.ty(&store).is_shared() {
            return Err("guest must export 32-bit unshared memory".into());
        }
        let init = instance
            .get_typed_func(&mut store, "noodles_init")
            .map_err(|e| e.to_string())?;
        let event = instance
            .get_typed_func(&mut store, "noodles_on_event")
            .map_err(|e| e.to_string())?;
        if instance
            .get_export(&mut store, "noodles_on_buffer")
            .is_some()
        {
            instance
                .get_typed_func::<i32, i32>(&mut store, "noodles_on_buffer")
                .map_err(|e| e.to_string())?;
        }
        Ok(Self {
            store,
            init,
            event,
            private: PrivateContent::default(),
            projection: HashMap::new(),
        })
    }

    fn invoke(
        &mut self,
        world: &mut World,
        source: &Source,
        input: Vec<u8>,
        function: TypedFunc<i32, i32>,
        node: u32,
    ) -> Result<()> {
        let length = i32::try_from(input.len())?;
        let state = self.store.data_mut();
        state.input = input.into();
        state.calls_left = MAX_HOST_CALLS;
        state.active = true;
        state.failed = false;
        state.reads = read_view(world, source, &self.private);
        state.staged = self.private.clone();
        state.bound_entities = source
            .declaration
            .bindings
            .0
            .iter()
            .filter_map(|binding| match binding.target {
                wire::CodeBindingTarget::Entity(id) => Some(id.id),
                _ => None,
            })
            .collect();
        state.event_scopes.clear();
        let ids = world.resource::<N2Entities>();
        for (entity, id) in ids.live_entities() {
            let Some(registry) = world.get::<crate::event::N2EventRegistry>(entity) else {
                continue;
            };
            for definition in registry.definitions() {
                if let Ok(scope) = definition.scope.value() {
                    state
                        .event_scopes
                        .insert((id.to_bits(), definition.definition_identifier), scope);
                }
            }
        }
        state.events.clear();
        state.node = node;
        state.write_budget = MAX_COMMAND_BYTES;
        state.copy_budget = MAX_PRIVATE_BYTES;
        self.store
            .set_fuel(FUEL)
            .map_err(|error| error.to_string())?;
        let result = function
            .call(&mut self.store, length)
            .map_err(|error| error.to_string());
        let state = self.store.data_mut();
        state.active = false;
        state.input = Bytes::new();
        state.reads = ReadView::default();
        if result? != 0 || state.failed {
            return Err("guest callback rejected or returned an error".into());
        }
        let events = crate::event::prepare_events(world, std::mem::take(&mut state.events))?;
        self.private = std::mem::take(&mut state.staged);
        self.project(world);
        crate::event::queue_prepared(world, events);
        Ok(())
    }

    fn project(&mut self, world: &mut World) {
        self.projection.retain(|id, entity| {
            if self.private.entities.contains_key(id) && world.entities().contains(*entity) {
                return true;
            }
            world.despawn(*entity);
            false
        });
        for (&id, local) in &self.private.entities {
            let entity = *self
                .projection
                .entry(id)
                .or_insert_with(|| world.spawn((NoN2Publish, GuestEntity(id))).id());
            let mut entity = world.entity_mut(entity);
            if let Some(target) = local
                .components
                .get(&wire::CORE_COMP_VISIBILITY_OVERRIDE)
                .and_then(|bytes| {
                    wire::VisibilityOverrideComponent::jaw_read(&mut bytes.as_slice()).ok()
                })
            {
                entity.insert(LocalOverride(target.target.id));
            } else {
                entity.remove::<LocalOverride>();
            }
            if let Some(name) = local
                .components
                .get(&wire::CORE_COMP_NAME)
                .and_then(|bytes| wire::NameComponent::jaw_read(&mut bytes.as_slice()).ok())
                .and_then(|name| String::from_utf8(name.0).ok())
            {
                entity.insert(Name::new(name));
            } else {
                entity.remove::<Name>();
            }
            if let Some(state) = local
                .components
                .get(&wire::CORE_COMP_ANY_STATE)
                .and_then(|bytes| wire::AnyStateComponent::jaw_read(&mut bytes.as_slice()).ok())
            {
                entity.insert(super::N2AnyState(state));
            } else {
                entity.remove::<super::N2AnyState>();
            }
        }
    }

    fn stop(self, world: &mut World) {
        for entity in self.projection.into_values() {
            world.despawn(entity);
        }
    }
}

fn restore_visibility(
    mut visibility: Query<&mut InheritedVisibility>,
    mut saved: ResMut<VisibilityMask>,
) {
    // The mask runs after built-in propagation. Restore before the next propagation.
    for (entity, value) in saved.0.drain() {
        if let Ok(mut current) = visibility.get_mut(entity) {
            *current.bypass_change_detection() = value;
        }
    }
}

// Both systems use this resource so the temporary mask is never mistaken for authored state.
#[derive(Resource, Default)]
struct VisibilityMask(HashMap<Entity, InheritedVisibility>);

fn mask_visibility(
    overrides: Query<&LocalOverride>,
    guests: Query<(Entity, &GuestEntity)>,
    children: Query<&Children>,
    ids: Res<N2Entities>,
    mut visibility: Query<&mut InheritedVisibility>,
    mut saved: ResMut<VisibilityMask>,
) {
    let local: HashMap<_, _> = guests.iter().map(|(entity, id)| (id.0, entity)).collect();
    let mut pending: Vec<_> = overrides
        .iter()
        .filter_map(|target| {
            ids.resolve(target.0)
                .or_else(|| local.get(&target.0).copied())
        })
        .collect();
    let mut visited = HashSet::new();
    while let Some(entity) = pending.pop() {
        if !visited.insert(entity) {
            continue;
        }
        if let Ok(mut value) = visibility.get_mut(entity) {
            saved.0.insert(entity, *value);
            *value.bypass_change_detection() = InheritedVisibility::HIDDEN;
        }
        if let Ok(descendants) = children.get(entity) {
            pending.extend(descendants.iter());
        }
    }
}

fn enter(caller: &mut Caller<'_, GuestData>) -> std::result::Result<(), i32> {
    let data = caller.data_mut();
    if !data.active || data.failed {
        data.failed = true;
        return Err(DENIED);
    }
    if data.calls_left == 0 {
        data.failed = true;
        return Err(LIMIT);
    }
    data.calls_left -= 1;
    Ok(())
}

fn memory(caller: &mut Caller<'_, GuestData>) -> Option<Memory> {
    caller.get_export("memory")?.into_memory()
}

fn write(caller: &mut Caller<'_, GuestData>, pointer: i32, bytes: &[u8]) -> i32 {
    if bytes.len() > caller.data().copy_budget {
        return LIMIT;
    }
    let Some(memory) = memory(caller) else {
        return INVALID;
    };
    if memory
        .write(&mut *caller, pointer as u32 as usize, bytes)
        .is_err()
    {
        return INVALID;
    }
    caller.data_mut().copy_budget -= bytes.len();
    i32::try_from(bytes.len()).unwrap_or(LIMIT)
}

fn copy_payload(
    caller: &mut Caller<'_, GuestData>,
    pointer: i32,
    capacity: i32,
    payload: Option<Bytes>,
    probe: bool,
) -> i32 {
    let Some(payload) = payload else {
        return ABSENT;
    };
    let capacity = capacity as u32 as usize;
    if probe && capacity == 0 {
        return i32::try_from(payload.len()).unwrap_or(LIMIT);
    }
    if capacity < payload.len() {
        return SHORT;
    }
    write(caller, pointer, &payload)
}

fn allocate(caller: &mut Caller<'_, GuestData>, pointer: i32, is_buffer: bool) -> i32 {
    if caller.data().staged.len() >= MAX_LOCAL_CONTENT {
        return LIMIT;
    }
    let Some(memory) = memory(caller) else {
        return INVALID;
    };
    let offset = pointer as u32 as usize;
    if offset
        .checked_add(8)
        .is_none_or(|end| end > memory.data_size(&*caller))
    {
        return INVALID;
    }
    let ids = &caller.data().ids;
    let id = if is_buffer {
        ids.reserve_asset(BUFFER_ASSET_TYPE)
    } else {
        ids.reserve_entity().map(|id| id.to_bits())
    };
    let Some(id) = id else {
        return LIMIT;
    };
    if write(caller, pointer, &id.to_le_bytes()) != 8 {
        return LIMIT;
    }
    let state = &mut caller.data_mut().staged;
    if is_buffer {
        state.buffer_reservations.insert(id);
    } else {
        state.entity_reservations.insert(id);
    }
    0
}

fn install_imports(linker: &mut Linker<GuestData>) -> Result<()> {
    const NS: &str = "noodles_v1";
    linker
        .func_wrap(
            NS,
            "read_input",
            |mut caller: Caller<'_, GuestData>, pointer: i32, capacity: i32| {
                if let Err(status) = enter(&mut caller) {
                    return status;
                }
                let payload = caller.data().input.clone();
                copy_payload(&mut caller, pointer, capacity, Some(payload), false)
            },
        )
        .map_err(|error| error.to_string())?;
    linker
        .func_wrap(
            NS,
            "read_component",
            |mut caller: Caller<'_, GuestData>,
             entity: i64,
             kind: i32,
             pointer: i32,
             capacity: i32| {
                if let Err(status) = enter(&mut caller) {
                    return status;
                }
                let data = caller.data();
                let entity = entity as u64;
                if !data.reads.entities.contains(&entity) {
                    return DENIED;
                }
                let payload = data.reads.components.get(&(kind as u32, entity)).cloned();
                copy_payload(&mut caller, pointer, capacity, payload, true)
            },
        )
        .map_err(|error| error.to_string())?;
    linker
        .func_wrap(
            NS,
            "read_asset",
            |mut caller: Caller<'_, GuestData>,
             kind: i32,
             asset: i64,
             pointer: i32,
             capacity: i32| {
                if let Err(status) = enter(&mut caller) {
                    return status;
                }
                let reads = &caller.data().reads;
                let key = (kind as u32, asset as u64);
                if !reads.allowed_assets.contains(&key) {
                    return DENIED;
                }
                let payload = reads.assets.get(&key).cloned();
                copy_payload(&mut caller, pointer, capacity, payload, true)
            },
        )
        .map_err(|error| error.to_string())?;
    linker
        .func_wrap(
            NS,
            "read_buffer",
            |mut caller: Caller<'_, GuestData>,
             buffer: i64,
             offset: i64,
             pointer: i32,
             length: i32| {
                if let Err(status) = enter(&mut caller) {
                    return status;
                }
                let reads = &caller.data().reads;
                let buffer = buffer as u64;
                if !reads
                    .allowed_assets
                    .contains(&(type_bits(wire::EXTENSION_CORE, BUFFER_TAG), buffer))
                {
                    return DENIED;
                }
                let Some(buffer) = reads.buffers.get(&buffer).cloned() else {
                    return ABSENT;
                };
                let Ok(offset) = usize::try_from(offset as u64) else {
                    return INVALID;
                };
                let len = length as u32 as usize;
                let Some(data) = offset
                    .checked_add(len)
                    .and_then(|end| buffer.get(offset..end))
                else {
                    return INVALID;
                };
                write(&mut caller, pointer, data)
            },
        )
        .map_err(|error| error.to_string())?;
    linker
        .func_wrap(
            NS,
            "alloc_local_entity",
            |mut caller: Caller<'_, GuestData>, pointer: i32| {
                if let Err(status) = enter(&mut caller) {
                    return status;
                }
                allocate(&mut caller, pointer, false)
            },
        )
        .map_err(|error| error.to_string())?;
    linker
        .func_wrap(
            NS,
            "alloc_local_asset",
            |mut caller: Caller<'_, GuestData>, kind: i32, pointer: i32| {
                if let Err(status) = enter(&mut caller) {
                    return status;
                }
                if kind as u32 != type_bits(wire::EXTENSION_CORE, BUFFER_TAG) {
                    return DENIED;
                }
                allocate(&mut caller, pointer, true)
            },
        )
        .map_err(|error| error.to_string())?;
    linker
        .func_wrap(
            NS,
            "submit",
            |mut caller: Caller<'_, GuestData>, pointer: i32, len: i32| {
                if let Err(status) = enter(&mut caller) {
                    return status;
                }
                let len = len as u32 as usize;
                let outcome = if len > caller.data().write_budget {
                    LIMIT
                } else {
                    let mut bytes = vec![0; len];
                    if memory(&mut caller).is_some_and(|memory| {
                        memory
                            .read(&caller, pointer as u32 as usize, &mut bytes)
                            .is_ok()
                    }) {
                        let data = caller.data_mut();
                        data.write_budget -= len;
                        match commands::apply(data, &bytes) {
                            Ok(()) => return 0,
                            Err(error) => {
                                bevy::log::debug!("NOODLES2 guest rejected submit: {error}");
                                INVALID
                            }
                        }
                    } else {
                        INVALID
                    }
                };
                caller.data_mut().failed = true;
                outcome
            },
        )
        .map_err(|error| error.to_string())?;
    Ok(())
}
