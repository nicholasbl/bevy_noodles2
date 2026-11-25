//! NOODLES2's logical asset store.
//!
//! Protocol identities and Bevy asset identities are deliberately separate.
//! The table retains a shared-ownership handle while an asset is published;
//! deletion releases the table's ownership and tombstones the wire identity.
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
    asset::{Asset, AssetId, Assets, Handle},
    ecs::error::{ContextExt, Result},
    platform::collections::HashMap,
    prelude::World,
};

use crate::generated::{AnAsset, AssetID, AssetTypeID, ExtensionID, JawWrite};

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

    fn encode(&self, world: &World, output: &mut Vec<u8>) -> Result<()>;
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

    pub(crate) const fn from_raw(raw: u64) -> Self {
        Self {
            raw,
            marker: PhantomData,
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PublicationState {
    Published,
}

struct AssetEntry<T: N2Asset> {
    bevy_id: AssetId<T>,
    /// Shared ownership keeps the asset live for as long as it is published.
    table_handle: Handle<T>,
    /// Local bookkeeping only; revisions are not part of the wire identity.
    revision: u64,
    committed: Option<CommittedAssetState>,
    queued: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CommittedAssetState {
    Published(u64),
}

#[derive(Clone, Copy, Debug)]
struct PendingDelete {
    id: u64,
}

/// Identity and lifecycle bookkeeping for one NOODLES2 asset type.
pub struct AssetTable<T: N2Asset> {
    allocator: u32,
    next_id: u64,
    entries: HashMap<u64, AssetEntry<T>>,
    protocol_id_by_bevy_id: HashMap<AssetId<T>, u64>,
    tombstones: HashSet<u64>,
    entry_order: Vec<u64>,
    dirty_ids: Vec<u64>,
    pending_deletes: Vec<PendingDelete>,
}

impl<T: N2Asset> Default for AssetTable<T> {
    fn default() -> Self {
        Self {
            allocator: 0,
            next_id: 0,
            entries: HashMap::default(),
            protocol_id_by_bevy_id: HashMap::default(),
            tombstones: HashSet::default(),
            entry_order: Vec::new(),
            dirty_ids: Vec::new(),
            pending_deletes: Vec::new(),
        }
    }
}

impl<T: N2Asset> AssetTable<T> {
    pub(crate) fn set_allocator(&mut self, allocator: u32) -> Result<()> {
        if !self.entries.is_empty() && allocator != self.allocator {
            return Err("cannot change NodeID after allocating local assets".into());
        }
        self.allocator = allocator;
        Ok(())
    }

    /// Publishes a new logical asset and allocates its canonical protocol ID.
    pub fn provision(&mut self, assets: &mut Assets<T>, value: T) -> Result<N2AssetId<T>> {
        let id = self.allocate_id()?;
        let handle = assets.add(value);
        let bevy_id = handle.id();

        self.entries.insert(
            id.raw,
            AssetEntry {
                bevy_id,
                table_handle: handle,
                revision: 0,
                committed: None,
                queued: true,
            },
        );
        self.protocol_id_by_bevy_id.insert(bevy_id, id.raw);
        self.entry_order.push(id.raw);
        self.dirty_ids.push(id.raw);

        Ok(id)
    }

    /// Adopts an externally allocated final protocol ID without renumbering it.
    /// This is used when an authority accepts a downstream-created asset.
    pub(crate) fn adopt_handle(&mut self, raw: u64, handle: Handle<T>) -> Result<N2AssetId<T>> {
        if self.entries.contains_key(&raw) || self.tombstones.contains(&raw) {
            return Err("asset identity was already or was previously used".into());
        }
        let bevy_id = handle.id();
        if self.protocol_id_by_bevy_id.contains_key(&bevy_id) {
            return Err("Bevy asset already has a protocol identity".into());
        }
        self.entries.insert(
            raw,
            AssetEntry {
                bevy_id,
                table_handle: handle,
                revision: 0,
                committed: None,
                queued: true,
            },
        );
        self.protocol_id_by_bevy_id.insert(bevy_id, raw);
        self.entry_order.push(raw);
        self.dirty_ids.push(raw);
        Ok(N2AssetId::from_raw(raw))
    }

    pub(crate) fn contains_raw(&self, raw: u64) -> bool {
        self.entries.contains_key(&raw)
    }

    pub(crate) fn mark_modified(&mut self, raw: u64) -> Result<()> {
        let entry = self
            .entries
            .get_mut(&raw)
            .context("marking an unknown asset modified")?;
        entry.revision = entry
            .revision
            .checked_add(1)
            .context("incrementing the asset revision")?;
        Self::queue_entry(&mut self.dirty_ids, raw, entry);
        Ok(())
    }

    /// Atomically changes the value behind a stable protocol identity.
    ///
    /// The protocol identity and Bevy handle remain stable across replacement.
    pub fn replace(&mut self, assets: &mut Assets<T>, id: N2AssetId<T>, value: T) -> Result<()> {
        let entry = self
            .entries
            .get_mut(&id.raw)
            .context("replacing an unknown or deleted asset")?;

        if assets.contains(entry.bevy_id) {
            assets
                .insert(entry.bevy_id, value)
                .context("replacing the Bevy asset")?;
        } else {
            self.protocol_id_by_bevy_id.remove(&entry.bevy_id);
            let handle = assets.add(value);
            entry.bevy_id = handle.id();
            self.protocol_id_by_bevy_id.insert(entry.bevy_id, id.raw);
            entry.table_handle = handle;
        }
        entry.revision = entry
            .revision
            .checked_add(1)
            .context("incrementing the asset revision")?;
        Self::queue_entry(&mut self.dirty_ids, id.raw, entry);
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
        if entry.committed.is_some() {
            self.pending_deletes.push(PendingDelete { id: id.raw });
        }
        Ok(())
    }

    /// Resolves a protocol identity to a strong Bevy handle if it is still live.
    pub fn resolve(&self, assets: &mut Assets<T>, id: N2AssetId<T>) -> Option<Handle<T>> {
        let entry = self.entries.get(&id.raw)?;
        let _ = assets;
        Some(entry.table_handle.clone())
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
        self.entries
            .get(&id.raw)
            .map(|_| PublicationState::Published)
    }

    pub fn is_tombstoned(&self, id: N2AssetId<T>) -> bool {
        self.tombstones.contains(&id.raw)
    }

    pub(crate) fn pending_operation_count(&self) -> usize {
        let dirty = self
            .dirty_ids
            .iter()
            .filter_map(|id| self.entries.get(id))
            .filter(|entry| Self::pending_state(entry).is_some())
            .count();
        let deletes = self.pending_deletes.len();
        dirty + deletes
    }

    pub(crate) fn encode_pending_modifies(
        &self,
        assets: &Assets<T>,
        world: &World,
        output: &mut Vec<u8>,
    ) -> Result<()> {
        for id in &self.dirty_ids {
            let Some(entry) = self.entries.get(id) else {
                continue;
            };
            if !matches!(
                Self::pending_state(entry),
                Some(CommittedAssetState::Published(_))
            ) {
                continue;
            }
            let asset = assets
                .get(entry.bevy_id)
                .context("encoding a published asset whose Bevy value is unavailable")?;
            Self::encode_modify(*id, asset, world, output)?;
        }
        Ok(())
    }

    pub(crate) fn encode_pending_deletes(&self, output: &mut Vec<u8>) -> Result<()> {
        for pending in &self.pending_deletes {
            Self::encode_identity_operation(5, pending.id, output)?;
        }
        Ok(())
    }

    /// Number of operations needed to reproduce this table for a late joiner.
    /// Every currently published asset is represented exactly once.
    pub(crate) fn snapshot_operation_count(&self, assets: &Assets<T>) -> usize {
        self.entry_order
            .iter()
            .filter_map(|id| self.entries.get(id))
            .filter(|entry| assets.contains(entry.bevy_id))
            .map(|_| 1)
            .sum()
    }

    pub(crate) fn encode_snapshot_modifies(
        &self,
        assets: &Assets<T>,
        world: &World,
        output: &mut Vec<u8>,
    ) -> Result<()> {
        for id in &self.entry_order {
            let Some(entry) = self.entries.get(id) else {
                continue;
            };
            let Some(asset) = assets.get(entry.bevy_id) else {
                continue;
            };
            Self::encode_modify(*id, asset, world, output)?;
        }
        Ok(())
    }

    pub(crate) fn commit_pending(&mut self) {
        for id in self.dirty_ids.drain(..) {
            let Some(entry) = self.entries.get_mut(&id) else {
                continue;
            };
            entry.queued = false;
            entry.committed = Some(CommittedAssetState::Published(entry.revision));
        }
        self.pending_deletes.clear();
    }

    fn queue_entry(dirty_ids: &mut Vec<u64>, id: u64, entry: &mut AssetEntry<T>) {
        if !entry.queued {
            entry.queued = true;
            dirty_ids.push(id);
        }
    }

    fn pending_state(entry: &AssetEntry<T>) -> Option<CommittedAssetState> {
        let current = CommittedAssetState::Published(entry.revision);
        (entry.committed != Some(current)).then_some(current)
    }

    fn encode_modify(id: u64, asset: &T, world: &World, output: &mut Vec<u8>) -> Result<()> {
        // ContentMessage::ContentModifyAsset
        4u8.jaw_write(output)?;
        N2AssetId::<T> {
            raw: id,
            marker: PhantomData,
        }
        .to_wire()
        .jaw_write(output)?;

        let length_offset = output.len();
        0u32.jaw_write(output)?;
        let content_offset = output.len();
        asset.encode(world, output)?;
        let content_length = u32::try_from(output.len() - content_offset)
            .context("encoding asset content length")?;
        output[length_offset..content_offset].copy_from_slice(&content_length.to_le_bytes());
        Ok(())
    }

    fn encode_identity_operation(tag: u8, id: u64, output: &mut Vec<u8>) -> Result<()> {
        tag.jaw_write(output)?;
        N2AssetId::<T> {
            raw: id,
            marker: PhantomData,
        }
        .to_wire()
        .jaw_write(output)?;
        Ok(())
    }

    fn allocate_id(&mut self) -> Result<N2AssetId<T>> {
        if self.next_id > u64::from(u32::MAX) {
            return Err("authority asset local-ID space exhausted".into());
        }
        let raw = (u64::from(self.allocator) << 32) | self.next_id;
        self.next_id = self
            .next_id
            .checked_add(1)
            .context("authority asset local-ID space exhausted")?;

        Ok(N2AssetId {
            raw,
            marker: PhantomData,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use bevy::{asset::Asset, reflect::TypePath};

    use super::*;
    use crate::generated::{ContentMessage, JawRead};

    #[derive(Asset, TypePath)]
    struct TestAsset(u8);

    impl N2Asset for TestAsset {
        const TYPE: AssetTypeKey = AssetTypeKey::new(42, 3);

        fn encode(&self, _world: &World, output: &mut Vec<u8>) -> Result<()> {
            output.push(self.0);
            Ok(())
        }
    }

    #[test]
    fn lifecycle_changes_coalesce_and_delete_once() {
        let world = World::new();
        let mut assets = Assets::<TestAsset>::default();
        let mut table = AssetTable::default();

        let id = table.provision(&mut assets, TestAsset(1)).unwrap();
        table.replace(&mut assets, id, TestAsset(2)).unwrap();
        assert_eq!(table.pending_operation_count(), 1);

        let mut encoded = Vec::new();
        table
            .encode_pending_modifies(&assets, &world, &mut encoded)
            .unwrap();
        let message = ContentMessage::jaw_read(&mut Cursor::new(encoded)).unwrap();
        assert!(matches!(
            message,
            ContentMessage::ModifyAsset(modify) if modify.content.0 == [2]
        ));

        table.commit_pending();
        assert_eq!(table.pending_operation_count(), 0);
        table.delete(id).unwrap();
        assert_eq!(table.pending_operation_count(), 1);

        let mut encoded = Vec::new();
        table.encode_pending_deletes(&mut encoded).unwrap();
        let mut cursor = Cursor::new(encoded);
        assert!(matches!(
            ContentMessage::jaw_read(&mut cursor).unwrap(),
            ContentMessage::DeleteAsset(_)
        ));
    }

    #[test]
    fn snapshot_contains_each_live_asset_once() {
        let world = World::new();
        let mut assets = Assets::<TestAsset>::default();
        let mut table = AssetTable::default();
        let id = table.provision(&mut assets, TestAsset(7)).unwrap();
        let retained = table.resolve(&mut assets, id).unwrap();
        table.commit_pending();

        assert_eq!(table.snapshot_operation_count(&assets), 1);
        let mut encoded = Vec::new();
        table
            .encode_snapshot_modifies(&assets, &world, &mut encoded)
            .unwrap();
        let mut cursor = Cursor::new(encoded);
        assert!(matches!(
            ContentMessage::jaw_read(&mut cursor).unwrap(),
            ContentMessage::ModifyAsset(_)
        ));
        assert_eq!(cursor.position(), cursor.get_ref().len() as u64);
        drop(retained);
    }
}
