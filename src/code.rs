//! Replicated Core code and peer-local native Wasm execution.

use std::{
    collections::HashMap,
    io::Cursor,
    sync::{Arc, Mutex},
};

use bevy::{asset::AssetApp, ecs::error::Result, prelude::*};

use crate::{
    asset::{AssetTypeKey, N2Asset, N2AssetId},
    component::{ComponentTypeKey, N2Component, N2ComponentAppExt},
    core::N2Buffer,
    generated::{self as wire, JawRead, JawWrite},
    peer::{
        IncomingAssetDecodeContext, IncomingDecodeContext, IncomingMirrorContext, N2IncomingAppExt,
        N2IncomingAsset, N2IncomingAssetAppExt, N2IncomingComponent, UpstreamEncodeContext,
    },
};

#[cfg(feature = "wasm")]
mod runtime;
#[cfg(feature = "wasm")]
pub(crate) use runtime::record_event;

#[derive(SystemSet, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum CodeSystems {
    Events,
    VisibilityOverrides,
}

pub const CODE_ASSET_TYPE: AssetTypeKey =
    AssetTypeKey::new(wire::EXTENSION_CORE, wire::CORE_ASSET_CODE);

/// An immutable module, pointing at its bytes in a published Core buffer.
#[derive(Asset, TypePath, Clone, Debug, PartialEq)]
pub struct N2CodeAsset(pub wire::CodeAsset);

impl N2CodeAsset {
    pub fn new(buffer: N2AssetId<N2Buffer>, offset: u64, bytes: &[u8]) -> Self {
        use sha2::{Digest, Sha256};
        Self(wire::CodeAsset {
            abi_version: wire::CODE_ABI_VERSION,
            module: wire::BufferView {
                offset,
                length: bytes.len() as u64,
                asset_id: wire::BufferAssetID {
                    id: wire::AssetID { id: buffer.raw() },
                },
            },
            sha256: wire::SHA256Digest(Sha256::digest(bytes).into()),
        })
    }
}

impl N2Asset for N2CodeAsset {
    const TYPE: AssetTypeKey = CODE_ASSET_TYPE;
    const IMMUTABLE: bool = true;

    fn encode(&self, _: &World, output: &mut Vec<u8>) -> Result<()> {
        validate_view(self.0.module)?;
        Ok(self.0.jaw_write(output)?)
    }
}

impl N2IncomingAsset for N2CodeAsset {
    type Asset = Self;
    const TYPE: AssetTypeKey = CODE_ASSET_TYPE;
    const IMMUTABLE: bool = true;

    fn decode(reader: &mut Cursor<&[u8]>, _: &mut IncomingAssetDecodeContext<'_>) -> Result<Self> {
        let code = wire::CodeAsset::jaw_read(reader)?;
        validate_view(code.module)?;
        Ok(Self(code))
    }
}

fn validate_view(view: wire::BufferView) -> Result<()> {
    if is_local(view.asset_id.id.id) || view.offset.checked_add(view.length).is_none() {
        return Err("invalid Code buffer view".into());
    }
    Ok(())
}

pub(crate) fn is_local(id: u64) -> bool {
    (id >> 32) as u32 == wire::LOCAL_ALLOCATOR
}

/// A shared allocator for native and guest peer-local IDs. A reservation is
/// consumed for the session even if the caller never creates the object.
#[derive(Resource, Clone, Default)]
pub struct N2LocalIds(Arc<Mutex<LocalIdCounters>>);

#[derive(Default)]
struct LocalIdCounters {
    entity: u64,
    assets: HashMap<AssetTypeKey, u64>,
}

impl N2LocalIds {
    pub fn reserve_entity(&self) -> Option<crate::entity::N2Entity> {
        Self::reserve(&mut self.0.lock().unwrap().entity).map(crate::entity::N2Entity::from_bits)
    }

    pub fn reserve_asset(&self, kind: AssetTypeKey) -> Option<u64> {
        Self::reserve(self.0.lock().unwrap().assets.entry(kind).or_default())
    }

    fn reserve(next: &mut u64) -> Option<u64> {
        let low = u32::try_from(*next).ok()?;
        *next += 1;
        Some(u64::from(wire::LOCAL_ALLOCATOR) << 32 | u64::from(low))
    }
}

/// Replicated declaration of one guest per executing peer.
#[derive(Component, Clone, Debug, PartialEq)]
pub struct N2CodeInstance(pub wire::CodeInstanceComponent);

fn validate_instance(value: &wire::CodeInstanceComponent) -> Result<()> {
    use std::collections::HashSet;
    let mut names = HashSet::new();
    let mut subscriptions = HashSet::new();
    if is_local(value.code.id.id) {
        return Err("a replicated Code declaration must reference shared Code".into());
    }
    for binding in &value.bindings.0 {
        let name = std::str::from_utf8(&binding.name.0)?;
        let id = match binding.target {
            wire::CodeBindingTarget::Entity(entity) => entity.id,
            wire::CodeBindingTarget::Asset(asset) => asset.asset_id.id,
        };
        if name.is_empty() || !names.insert(name) || is_local(id) {
            return Err("invalid Code instance binding".into());
        }
    }
    for event in &value.subscriptions.0 {
        if is_local(event.registry.id)
            || !subscriptions.insert((event.registry.id, event.definition_identifier))
        {
            return Err("invalid Code instance subscription".into());
        }
    }
    Ok(())
}

/// Application-owned, replicated checkpoint.
#[derive(Component, Clone, Debug, PartialEq)]
pub struct N2AnyState(pub wire::AnyStateComponent);

fn validate_state(value: &wire::AnyStateComponent) -> Result<()> {
    if std::str::from_utf8(&value.schema.0)?.is_empty() {
        return Err("AnyState requires a schema identifier".into());
    }
    if value
        .state
        .0
        .iter()
        .any(|pair| !crate::event::shared_arguments(std::slice::from_ref(&pair.value)))
    {
        return Err("replicated AnyState contains a peer-local ID".into());
    }
    Ok(())
}

macro_rules! wire_component {
    ($component:ident, $wire:ident, $id:ident, $validate:ident) => {
        impl N2Component for $component {
            const TYPE: ComponentTypeKey = ComponentTypeKey::new(wire::EXTENSION_CORE, wire::$id);
            fn encode(&self, _: &World, output: &mut Vec<u8>) -> Result<()> {
                $validate(&self.0)?;
                Ok(self.0.jaw_write(output)?)
            }
        }
        impl N2IncomingComponent for $component {
            type Component = Self;
            const TYPE: ComponentTypeKey = <Self as N2Component>::TYPE;
            fn decode(reader: &mut Cursor<&[u8]>, _: &IncomingDecodeContext<'_>) -> Result<Self> {
                let value = wire::$wire::jaw_read(reader)?;
                $validate(&value)?;
                Ok(Self(value))
            }
            fn mirror(source: &Self, _: &IncomingMirrorContext<'_>) -> Result<Self> {
                Ok(source.clone())
            }
            fn encode_upstream(
                source: &Self,
                world: &UpstreamEncodeContext<'_>,
                output: &mut Vec<u8>,
            ) -> Result<()> {
                let _ = world;
                $validate(&source.0)?;
                Ok(source.0.jaw_write(output)?)
            }
        }
    };
}

wire_component!(
    N2CodeInstance,
    CodeInstanceComponent,
    CORE_COMP_CODE_INSTANCE,
    validate_instance
);
wire_component!(
    N2AnyState,
    AnyStateComponent,
    CORE_COMP_ANY_STATE,
    validate_state
);

/// Local execution policy. Turning this off keeps Core Code replication active.
#[derive(Resource, Clone, Debug)]
pub struct N2CodeSettings {
    pub enabled: bool,
}

impl Default for N2CodeSettings {
    fn default() -> Self {
        Self { enabled: true }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum N2CodeStatus {
    Inactive,
    Running,
    Sealed,
}

impl N2CodeStatus {
    pub fn for_entity(world: &World, entity: Entity) -> Self {
        #[cfg(feature = "wasm")]
        if let Some(status) = runtime::status(world, entity) {
            return status;
        }
        let _ = (world, entity);
        Self::Inactive
    }
}

pub(crate) fn install(app: &mut App) {
    app.init_resource::<N2CodeSettings>()
        .init_resource::<N2LocalIds>()
        .init_asset::<N2CodeAsset>()
        .register_n2_component::<N2CodeInstance>()
        .register_n2_incoming_component::<N2CodeInstance>()
        .register_n2_component::<N2AnyState>()
        .register_n2_incoming_component::<N2AnyState>()
        .register_n2_incoming_asset::<N2CodeAsset>();
    #[cfg(feature = "wasm")]
    runtime::install(app);
}
