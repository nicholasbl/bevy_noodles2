//! NOODLES2's logical asset store.
//!
//! Protocol identities and Bevy asset identities are deliberately separate:
//! a NOODLES2 identity is stable for a session, while the Bevy asset backing it
//! may need to be recreated after the protocol asset has been discarded and
//! all of its strong handles have gone away.
//!
//! This is currently only the shape of the API. Transaction construction,
//! serialization, and reference validation belong above this layer.

use std::{
    collections::HashSet,
    fmt,
    hash::{Hash, Hasher},
    marker::PhantomData,
};

use bevy::{
    asset::{Asset, AssetApp, AssetId, Assets, Handle},
    ecs::error::{ContextExt, Result},
    platform::collections::HashMap,
    prelude::{App, Plugin, Resource},
    reflect::TypePath,
};
use bytes::Bytes;

use crate::generated::{AnAsset, AssetID, AssetTypeID, EXTENSION_CORE, ExtensionID};

const PATCH_LOCAL_BIT: u64 = 1 << 63;

/// An aligned, hashable counterpart to the packed wire `AssetTypeID`.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct AssetTypeKey {
    pub extension: u16,
    pub identifier: u16,
}

impl AssetTypeKey {
    pub const fn new(extension: u16, identifier: u16) -> Self {
        Self {
            extension,
            identifier,
        }
    }

    fn to_wire(self) -> AssetTypeID {
        AssetTypeID {
            extension: ExtensionID { id: self.extension },
            identifier: self.identifier,
        }
    }
}

/// Implemented by each protocol-level Bevy asset type.
pub trait N2Asset: Asset {
    const TYPE: AssetTypeKey;
}

/// A typed canonical NOODLES2 asset ID.
///
/// This is not a Bevy `AssetId`: it is the stable identity placed on the wire.
pub struct N2AssetId<T: N2Asset> {
    raw: u64,
    marker: PhantomData<fn() -> T>,
}

impl<T: N2Asset> N2AssetId<T> {
    pub fn raw(self) -> u64 {
        self.raw
    }

    pub(crate) fn to_wire(self) -> AnAsset {
        AnAsset {
            asset_type: T::TYPE.to_wire(),
            asset_id: AssetID { id: self.raw },
        }
    }
}

impl<T: N2Asset> Clone for N2AssetId<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T: N2Asset> Copy for N2AssetId<T> {}

impl<T: N2Asset> fmt::Debug for N2AssetId<T> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("N2AssetId")
            .field("asset_type", &T::TYPE)
            .field("raw", &self.raw)
            .finish()
    }
}

impl<T: N2Asset> PartialEq for N2AssetId<T> {
    fn eq(&self, other: &Self) -> bool {
        self.raw == other.raw
    }
}

impl<T: N2Asset> Eq for N2AssetId<T> {}

impl<T: N2Asset> Hash for N2AssetId<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.raw.hash(state);
    }
}

/// Raw buffer content. Delivery (inline or OOB) is chosen by the transaction
/// encoder, rather than being part of the logical asset.
#[derive(Asset, TypePath)]
pub struct N2Buffer {
    pub bytes: Bytes,
    pub download_hint: BufferDownloadHint,
}

impl N2Asset for N2Buffer {
    const TYPE: AssetTypeKey = AssetTypeKey::new(EXTENSION_CORE, 0);
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum BufferDownloadHint {
    #[default]
    Immediate,
    Defer,
}

/// A strong protocol dependency on a slice of an `N2Buffer`.
///
/// Future image, mesh, animation, and audio asset types can store this directly.
/// The `Handle` keeps a discarded buffer alive, while `AssetTable::id_for`
/// recovers its protocol ID during encoding.
#[derive(Clone)]
pub struct BufferSlice {
    pub buffer: Handle<N2Buffer>,
    pub offset: u64,
    pub length: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PublicationState {
    Published,
    Discarded,
}

struct AssetEntry<T: N2Asset> {
    bevy_id: AssetId<T>,
    /// The strong reference owned by the protocol's active asset table.
    /// `None` represents `ContentDiscardAsset`.
    table_handle: Option<Handle<T>>,
    /// Local bookkeeping only; revisions are not part of the wire identity.
    revision: u64,
}

/// Identity and lifecycle bookkeeping for one NOODLES2 asset type.
pub struct AssetTable<T: N2Asset> {
    next_id: u64,
    entries: HashMap<u64, AssetEntry<T>>,
    protocol_id_by_bevy_id: HashMap<AssetId<T>, u64>,
    tombstones: HashSet<u64>,
}

impl<T: N2Asset> Default for AssetTable<T> {
    fn default() -> Self {
        Self {
            next_id: 0,
            entries: HashMap::default(),
            protocol_id_by_bevy_id: HashMap::default(),
            tombstones: HashSet::default(),
        }
    }
}

impl<T: N2Asset> AssetTable<T> {
    /// Publishes a new logical asset and allocates its canonical protocol ID.
    pub fn provision(&mut self, assets: &mut Assets<T>, value: T) -> Result<N2AssetId<T>> {
        let id = self.allocate_id()?;
        let handle = assets.add(value);
        let bevy_id = handle.id();

        self.entries.insert(
            id.raw,
            AssetEntry {
                bevy_id,
                table_handle: Some(handle),
                revision: 0,
            },
        );
        self.protocol_id_by_bevy_id.insert(bevy_id, id.raw);

        Ok(id)
    }

    /// Atomically changes the value behind a stable protocol identity.
    ///
    /// Replacing a discarded asset republishes it. If its old Bevy allocation
    /// has already died, a fresh Bevy ID is associated with the same protocol
    /// identity.
    pub fn replace(&mut self, assets: &mut Assets<T>, id: N2AssetId<T>, value: T) -> Result<()> {
        let entry = self
            .entries
            .get_mut(&id.raw)
            .context("replacing an unknown or deleted asset")?;

        let table_handle = if assets.contains(entry.bevy_id) {
            assets
                .insert(entry.bevy_id, value)
                .context("replacing the Bevy asset")?;

            entry
                .table_handle
                .take()
                .or_else(|| assets.get_strong_handle(entry.bevy_id))
                .context("obtaining a strong handle for the replaced asset")?
        } else {
            self.protocol_id_by_bevy_id.remove(&entry.bevy_id);
            let handle = assets.add(value);
            entry.bevy_id = handle.id();
            self.protocol_id_by_bevy_id.insert(entry.bevy_id, id.raw);
            handle
        };

        entry.table_handle = Some(table_handle);
        entry.revision = entry
            .revision
            .checked_add(1)
            .context("incrementing the asset revision")?;
        Ok(())
    }

    /// Drops the active asset table's strong reference, retaining weak lookup.
    pub fn discard(&mut self, id: N2AssetId<T>) -> Result<()> {
        let entry = self
            .entries
            .get_mut(&id.raw)
            .context("discarding an unknown or deleted asset")?;

        entry
            .table_handle
            .take()
            .context("discarding an already discarded asset")?;
        Ok(())
    }

    /// Removes protocol lookup and permanently tombstones this identity.
    ///
    /// Reference/lifecycle validation is intentionally left to the caller for
    /// now. Private Bevy handles may keep the backing allocation alive.
    pub fn delete(&mut self, id: N2AssetId<T>) -> Result<()> {
        let entry = self
            .entries
            .remove(&id.raw)
            .context("deleting an unknown or already deleted asset")?;

        self.protocol_id_by_bevy_id.remove(&entry.bevy_id);
        self.tombstones.insert(id.raw);
        Ok(())
    }

    /// Resolves a protocol identity to a strong Bevy handle if it is still live.
    pub fn resolve(&self, assets: &mut Assets<T>, id: N2AssetId<T>) -> Option<Handle<T>> {
        let entry = self.entries.get(&id.raw)?;
        entry
            .table_handle
            .clone()
            .or_else(|| assets.get_strong_handle(entry.bevy_id))
    }

    /// Finds the protocol identity corresponding to a Bevy handle dependency.
    pub fn id_for(&self, handle: &Handle<T>) -> Option<N2AssetId<T>> {
        self.protocol_id_by_bevy_id
            .get(&handle.id())
            .copied()
            .map(|raw| N2AssetId {
                raw,
                marker: PhantomData,
            })
    }

    pub fn state(&self, id: N2AssetId<T>) -> Option<PublicationState> {
        self.entries.get(&id.raw).map(|entry| {
            if entry.table_handle.is_some() {
                PublicationState::Published
            } else {
                PublicationState::Discarded
            }
        })
    }

    pub fn is_tombstoned(&self, id: N2AssetId<T>) -> bool {
        self.tombstones.contains(&id.raw)
    }

    fn allocate_id(&mut self) -> Result<N2AssetId<T>> {
        if self.next_id & PATCH_LOCAL_BIT != 0 {
            return Err("canonical asset ID space exhausted".into());
        }

        let raw = self.next_id;
        self.next_id = self
            .next_id
            .checked_add(1)
            .context("obtaining a new asset ID")?;

        Ok(N2AssetId {
            raw,
            marker: PhantomData,
        })
    }
}

/// Tables for the asset types currently implemented by this crate.
#[derive(Resource, Default)]
pub struct AssetStore {
    pub buffers: AssetTable<N2Buffer>,
}

pub struct N2AssetPlugin;

impl Plugin for N2AssetPlugin {
    fn build(&self, app: &mut App) {
        app.init_asset::<N2Buffer>().init_resource::<AssetStore>();
    }
}
