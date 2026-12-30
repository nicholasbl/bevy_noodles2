//! Core manipulation permissions and hit bounds.
use std::io::Cursor;

use crate::{
    component::{ComponentTypeKey, N2Component, N2ComponentAppExt},
    generated as wire,
    peer::{
        IncomingDecodeContext, IncomingMirrorContext, N2IncomingAppExt, N2IncomingComponent,
        UpstreamEncodeContext,
    },
};
use bevy::{ecs::error::Result, prelude::*};

#[derive(Component)]
pub struct InteractionComponent<T: Send + Sync + 'static, const ID: u16>(pub T);

impl<T: wire::JawWrite + Send + Sync + 'static, const ID: u16> N2Component
    for InteractionComponent<T, ID>
{
    const TYPE: ComponentTypeKey = ComponentTypeKey::new(wire::EXTENSION_CORE, ID);

    fn encode(&self, _world: &World, output: &mut Vec<u8>) -> Result<()> {
        self.0.jaw_write(output)?;
        Ok(())
    }
}

impl<T, const ID: u16> N2IncomingComponent for InteractionComponent<T, ID>
where
    T: wire::JawRead + wire::JawWrite + Clone + Send + Sync + 'static,
{
    type Component = Self;
    const TYPE: ComponentTypeKey = <Self as N2Component>::TYPE;

    fn decode(reader: &mut Cursor<&[u8]>, _context: &IncomingDecodeContext<'_>) -> Result<Self> {
        Ok(Self(T::jaw_read(reader)?))
    }

    fn mirror(source: &Self, _context: &IncomingMirrorContext<'_>) -> Result<Self> {
        Ok(Self(source.0.clone()))
    }

    fn encode_upstream(
        source: &Self,
        _context: &UpstreamEncodeContext<'_>,
        output: &mut Vec<u8>,
    ) -> Result<()> {
        source.0.jaw_write(output)?;
        Ok(())
    }
}

impl<T: Send + Sync + 'static, const ID: u16> From<T> for InteractionComponent<T, ID> {
    fn from(value: T) -> Self {
        Self(value)
    }
}

pub type N2CanSelect =
    InteractionComponent<wire::CanSelectComponent, { wire::CORE_COMP_CAN_SELECT }>;
pub type N2Interactive =
    InteractionComponent<wire::InteractiveComponent, { wire::CORE_COMP_INTERACTIVE }>;
pub type N2InteractionBounds =
    InteractionComponent<wire::InteractionBoundsComponent, { wire::CORE_COMP_INTERACTION_BOUNDS }>;
pub type N2CanTranslate =
    InteractionComponent<wire::CanTranslateComponent, { wire::CORE_COMP_CAN_TRANSLATE }>;

pub type N2CanRotate =
    InteractionComponent<wire::CanRotateComponent, { wire::CORE_COMP_CAN_ROTATE }>;
pub type N2CanScale = InteractionComponent<wire::CanScaleComponent, { wire::CORE_COMP_CAN_SCALE }>;

/// Opt in to Core interaction affordances alongside N2Plugin.
pub struct N2InteractionPlugin;
impl Plugin for N2InteractionPlugin {
    fn build(&self, app: &mut App) {
        app.register_n2_component::<N2CanSelect>()
            .register_n2_incoming_component::<N2CanSelect>()
            .register_n2_component::<N2Interactive>()
            .register_n2_incoming_component::<N2Interactive>()
            .register_n2_component::<N2InteractionBounds>()
            .register_n2_incoming_component::<N2InteractionBounds>()
            .register_n2_component::<N2CanTranslate>()
            .register_n2_incoming_component::<N2CanTranslate>()
            .register_n2_component::<N2CanRotate>()
            .register_n2_incoming_component::<N2CanRotate>()
            .register_n2_component::<N2CanScale>()
            .register_n2_incoming_component::<N2CanScale>();
    }
}
