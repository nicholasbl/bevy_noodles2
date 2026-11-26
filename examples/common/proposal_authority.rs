use bevy::{ecs::system::SystemParam, prelude::*};
use bevy_noodles2::prelude::*;

#[derive(SystemParam)]
pub struct ProposalAuthority<'w> {
    entities: Res<'w, N2Entities>,
    ownership: Res<'w, N2Ownership>,
    roster: Res<'w, N2SessionRoster>,
    session: Res<'w, N2SessionStatus>,
}

impl ProposalAuthority<'_> {
    /// Inherited proposals stop contributing when their author disconnects.
    pub fn active(&self, proposal: Entity, target: Entity) -> Option<N2Entity> {
        let target = self.entities.get_live(target)?;
        let proposal = self.entities.get_live(proposal)?;
        (self.roster.is_connected(proposal.allocator())
            && self
                .ownership
                .is_locally_owned(target, &self.session, &self.roster))
        .then_some(proposal)
    }
}
