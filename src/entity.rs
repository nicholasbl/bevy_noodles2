//! Session-scoped entity identities.

use bevy::{platform::collections::HashMap, prelude::Entity};

use crate::generated::EntityID;

/// A NOODLES2 entity identity in this peer session.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct N2Entity {
    raw: u64,
}

impl N2Entity {
    pub const fn allocator(self) -> u32 {
        (self.raw >> 32) as u32
    }

    #[deprecated(note = "use allocator")]
    pub const fn namespace(self) -> u32 {
        self.allocator()
    }

    pub const fn local(self) -> u32 {
        self.raw as u32
    }

    pub const fn index(self) -> u32 {
        self.local()
    }

    pub const fn generation(self) -> u32 {
        self.allocator()
    }

    pub const fn to_bits(self) -> u64 {
        self.raw
    }

    pub const fn from_bits(raw: u64) -> Self {
        Self { raw }
    }

    pub const fn from_parts(local: u32, namespace: u32) -> Option<Self> {
        Some(Self {
            raw: ((namespace as u64) << 32) | local as u64,
        })
    }

    pub(crate) const fn to_wire(self) -> EntityID {
        EntityID { id: self.raw }
    }
}

/// Maps Bevy entities onto stable session identities.
#[derive(bevy::prelude::Resource)]
pub struct N2Entities {
    allocator: u32,
    next_local: u64,
    live: HashMap<Entity, N2Entity>,
    historical: HashMap<Entity, N2Entity>,
    entity_by_id: HashMap<u64, Entity>,
    tombstones: bevy::platform::collections::HashSet<u64>,
    order: Vec<N2Entity>,
}

impl Default for N2Entities {
    fn default() -> Self {
        Self {
            allocator: 0,
            next_local: 0,
            live: HashMap::default(),
            historical: HashMap::default(),
            entity_by_id: HashMap::default(),
            tombstones: bevy::platform::collections::HashSet::default(),
            order: Vec::new(),
        }
    }
}

impl N2Entities {
    pub fn get(&self, entity: Entity) -> Option<N2Entity> {
        self.historical.get(&entity).copied()
    }

    pub fn get_live(&self, entity: Entity) -> Option<N2Entity> {
        self.live.get(&entity).copied()
    }

    pub fn resolve(&self, id: u64) -> Option<Entity> {
        self.entity_by_id.get(&id).copied()
    }

    pub fn is_live(&self, id: N2Entity) -> bool {
        self.entity_by_id.contains_key(&id.raw)
    }

    pub fn is_tombstoned(&self, id: u64) -> bool {
        self.tombstones.contains(&id)
    }

    pub(crate) fn ensure(&mut self, entity: Entity) -> N2Entity {
        if let Some(id) = self.live.get(&entity) {
            return *id;
        }

        let local =
            u32::try_from(self.next_local).expect("NOODLES2 peer entity local-ID space exhausted");
        self.next_local = self
            .next_local
            .checked_add(1)
            .expect("NOODLES2 peer entity ID counter exhausted");
        let id = N2Entity::from_parts(local, self.allocator).unwrap();
        self.insert_live(entity, id)
            .expect("fresh peer entity ID collided");
        id
    }

    pub(crate) fn set_allocator(&mut self, allocator: u32) -> Result<(), &'static str> {
        if self
            .live
            .values()
            .any(|id| id.allocator() == self.allocator)
            && allocator != self.allocator
        {
            return Err("cannot change NodeID after allocating local entities");
        }
        self.allocator = allocator;
        Ok(())
    }

    pub(crate) fn adopt(&mut self, entity: Entity, raw: u64) -> Result<N2Entity, &'static str> {
        let id = N2Entity::from_bits(raw);
        self.insert_live(entity, id)?;
        Ok(id)
    }

    fn insert_live(&mut self, entity: Entity, id: N2Entity) -> Result<(), &'static str> {
        if self.live.contains_key(&entity) {
            return Err("Bevy entity already has a NOODLES2 identity");
        }
        if self.entity_by_id.contains_key(&id.raw) || self.tombstones.contains(&id.raw) {
            return Err("NOODLES2 entity identity was already used");
        }
        self.live.insert(entity, id);
        self.historical.insert(entity, id);
        self.entity_by_id.insert(id.raw, entity);
        self.order.push(id);
        Ok(())
    }

    pub(crate) fn release(&mut self, entity: Entity) -> Option<N2Entity> {
        let id = self.live.remove(&entity)?;
        self.entity_by_id.remove(&id.raw);
        self.tombstones.insert(id.raw);
        Some(id)
    }

    pub(crate) fn live_bevy_entities(&self) -> impl Iterator<Item = Entity> + '_ {
        self.live.keys().copied()
    }

    pub(crate) fn live_entities(&self) -> impl Iterator<Item = (Entity, N2Entity)> + '_ {
        self.order
            .iter()
            .filter_map(|id| self.entity_by_id.get(&id.raw).map(|entity| (*entity, *id)))
    }

    pub(crate) fn live_count(&self) -> usize {
        self.live.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_and_adopted_ids_are_stable_and_never_reused() {
        let mut ids = N2Entities::default();
        let first_bevy = Entity::from_bits(1);
        let second_bevy = Entity::from_bits(2);
        let adopted_bevy = Entity::from_bits(3);

        let first = ids.ensure(first_bevy);
        ids.release(first_bevy);
        let second = ids.ensure(second_bevy);
        let adopted = ids.adopt(adopted_bevy, (9u64 << 32) | 4).unwrap();

        assert_eq!(first.to_bits(), 0);
        assert_eq!(second.to_bits(), 1);
        assert_eq!(adopted.allocator(), 9);
        assert_eq!(ids.resolve(adopted.to_bits()), Some(adopted_bevy));
        assert!(ids.adopt(Entity::from_bits(4), first.to_bits()).is_err());
    }
}
