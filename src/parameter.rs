//! Replicated parameters and scene-wide parameter roots.

use std::io::Cursor;

use bevy::{
    ecs::error::{ContextExt, Result},
    prelude::*,
};

use crate::{
    component::{ComponentTypeKey, N2Component, N2ComponentAppExt},
    entity::N2Entities,
    generated::{self as wire, JawRead, JawWrite},
    peer::{
        IncomingDecodeContext, IncomingMirrorContext, N2IncomingAppExt, N2IncomingComponent,
        UpstreamEncodeContext,
    },
};

macro_rules! wire_component {
    ($(#[$doc:meta])* $name:ident, $wire:ident, $id:ident) => {
        $(#[$doc])*
        #[derive(Component, Clone, Debug, PartialEq)]
        pub struct $name(pub wire::$wire);

        impl N2Component for $name {
            const TYPE: ComponentTypeKey = ComponentTypeKey::new(wire::EXTENSION_CORE, wire::$id);

            fn encode(&self, _: &World, output: &mut Vec<u8>) -> Result<()> {
                Ok(self.0.jaw_write(output)?)
            }
        }

        impl N2IncomingComponent for $name {
            type Component = Self;
            const TYPE: ComponentTypeKey = <Self as N2Component>::TYPE;

            fn decode(reader: &mut Cursor<&[u8]>, _: &IncomingDecodeContext<'_>) -> Result<Self> {
                Ok(Self(wire::$wire::jaw_read(reader)?))
            }

            fn mirror(source: &Self, _: &IncomingMirrorContext<'_>) -> Result<Self> {
                Ok(source.clone())
            }

            fn encode_upstream(source: &Self, _: &UpstreamEncodeContext<'_>, output: &mut Vec<u8>) -> Result<()> {
                Ok(source.0.jaw_write(output)?)
            }
        }
    };
}

wire_component!(
    /// Marks effects that apply to the entire scene.
    N2Global,
    GlobalComponent,
    CORE_COMP_GLOBAL
);
wire_component!(
    /// Marks the entry point for a parameter graph.
    N2ParameterRoot,
    ParameterRootComponent,
    CORE_COMP_PARAMETER_ROOT
);
wire_component!(
    /// The common label and editability of a parameter.
    N2Parameter,
    ParameterComponent,
    CORE_COMP_PARAMETER
);
wire_component!(
    /// The owner-authored current state of a parameter.
    N2ParamState,
    ParamStateComponent,
    CORE_COMP_PARAM_STATE
);

impl Default for N2Global {
    fn default() -> Self {
        Self(wire::GlobalComponent)
    }
}

impl Default for N2ParameterRoot {
    fn default() -> Self {
        Self(wire::ParameterRootComponent)
    }
}

impl N2Parameter {
    pub fn new(label: impl Into<String>) -> Self {
        Self(wire::ParameterComponent {
            disabled: false,
            label: wire::ParamLabelString(label.into().into_bytes()),
            value_scope: wire::ParameterValueScopeValue::Replicated.into(),
            on_change: wire::ParameterChangeEvent::Absent,
        })
    }

    pub fn peer_local_toggle(label: impl Into<String>, on_change: wire::EventTypeID) -> Self {
        let mut param = Self::new(label);
        param.0.value_scope = wire::ParameterValueScopeValue::PeerLocal.into();
        param.0.on_change = wire::ParameterChangeEvent::LocalEvent(on_change);
        param
    }
}

/// The effective value on this viewer. Published ParamState supplies the initial value.
#[derive(Component, Clone, Debug, PartialEq)]
pub struct N2EffectiveParamState(pub wire::ParamStateComponent);

fn refresh_peer_local_toggles(world: &mut World) {
    let mut params = world.query_filtered::<(
        Entity,
        Option<&N2Parameter>,
        Option<&N2ParamDefinition>,
        Option<&N2ParamState>,
        Option<&N2EffectiveParamState>,
    ), Or<(With<N2Parameter>, With<N2EffectiveParamState>)>>();
    let updates: Vec<_> = params
        .iter(world)
        .filter_map(|(entity, param, definition, state, effective)| {
            let valid = param.is_some_and(|p| {
                p.0.value_scope.value().ok() == Some(wire::ParameterValueScopeValue::PeerLocal)
            }) && matches!(
                definition,
                Some(N2ParamDefinition::Wire(
                    wire::ParamDefinitionComponent::Toggle(_)
                ))
            );
            let initial = state.filter(|s| matches!(s.0, wire::ParamStateComponent::Toggle(_)));
            match (valid, initial, effective) {
                (true, Some(initial), None) => Some((entity, Some(initial.0.clone()))),
                (false, _, Some(_)) | (_, None, Some(_)) => Some((entity, None)),
                _ => None,
            }
        })
        .collect();
    for (entity, state) in updates {
        if let Some(state) = state {
            world
                .entity_mut(entity)
                .insert(N2EffectiveParamState(state));
        } else {
            world.entity_mut(entity).remove::<N2EffectiveParamState>();
        }
    }
}

/// Change a peer-local toggle without modifying its replicated ParamState.
pub fn set_peer_local_toggle(world: &mut World, entity: Entity, value: bool) -> Result<()> {
    use crate::generated::{Any, EventScopeValue, ParamStateComponent, ParameterChangeEvent};
    let param = world
        .get::<N2Parameter>(entity)
        .context("parameter is unavailable")?;
    if param.0.value_scope.value()? != wire::ParameterValueScopeValue::PeerLocal
        || !matches!(
            world.get::<N2ParamDefinition>(entity),
            Some(N2ParamDefinition::Wire(
                wire::ParamDefinitionComponent::Toggle(_)
            ))
        )
    {
        return Err("parameter is not a peer-local toggle".into());
    }
    let on_change = param.0.on_change.clone();
    let mut containers = world.query::<(Entity, &N2ParamDefinition)>();
    let mut pending = vec![entity];
    let mut visited = std::collections::HashSet::new();
    while let Some(child) = pending.pop() {
        if !visited.insert(child) {
            continue;
        }
        if world
            .get::<N2Parameter>(child)
            .is_some_and(|p| p.0.disabled)
        {
            return Err("parameter is disabled".into());
        }
        for (parent, definition) in containers.iter(world) {
            if let N2ParamDefinition::Container { children, .. } = definition
                && children.contains(&child)
            {
                pending.push(parent);
            }
        }
    }
    let Some(N2EffectiveParamState(ParamStateComponent::Toggle(previous))) =
        world.get::<N2EffectiveParamState>(entity)
    else {
        return Err("toggle is not initialized".into());
    };
    if previous.value == value {
        return Ok(());
    }
    if let ParameterChangeEvent::LocalEvent(event) = on_change
        && crate::event::event_scope(world, event) == Some(EventScopeValue::Local)
    {
        crate::event::emit_local(world, event, vec![Any::Bool(value)])?;
    }
    world
        .entity_mut(entity)
        .insert(N2EffectiveParamState(ParamStateComponent::Toggle(
            wire::ToggleState { value },
        )));
    Ok(())
}

/// Parameter widget definition. Containers accept ordinary Bevy child entities.
#[derive(Component, Clone, Debug, PartialEq)]
pub enum N2ParamDefinition {
    Container {
        kind: wire::ContainerKind,
        children: Vec<Entity>,
    },
    /// Definitions using wire values. Any embedded entity IDs are session IDs.
    Wire(wire::ParamDefinitionComponent),
}

impl N2ParamDefinition {
    fn to_wire(
        &self,
        mut resolve: impl FnMut(Entity) -> Option<u64>,
    ) -> Result<wire::ParamDefinitionComponent> {
        Ok(match self {
            Self::Wire(definition) => definition.clone(),
            Self::Container { kind, children } => {
                let ids = children
                    .iter()
                    .map(|&entity| {
                        let id = resolve(entity)
                            .context("parameter container child is not published")?;
                        Ok(wire::EntityID { id })
                    })
                    .collect::<Result<Vec<_>>>()?;
                wire::ParamDefinitionComponent::Container(wire::ContainerDefinition {
                    kind: *kind,
                    list: wire::ParameterChildList(ids),
                })
            }
        })
    }
}

impl N2Component for N2ParamDefinition {
    const TYPE: ComponentTypeKey =
        ComponentTypeKey::new(wire::EXTENSION_CORE, wire::CORE_COMP_PARAM_DEFINITION);

    fn visit_required_entities(&self, visitor: &mut dyn FnMut(Entity)) {
        if let Self::Container { children, .. } = self {
            children.iter().copied().for_each(visitor);
        }
    }

    fn encode(&self, world: &World, output: &mut Vec<u8>) -> Result<()> {
        let entities = world.resource::<N2Entities>();
        self.to_wire(|entity| entities.get_live(entity).map(|id| id.to_bits()))?
            .jaw_write(output)?;
        Ok(())
    }
}

impl N2IncomingComponent for N2ParamDefinition {
    type Component = Self;
    const TYPE: ComponentTypeKey = <Self as N2Component>::TYPE;

    fn decode(reader: &mut Cursor<&[u8]>, context: &IncomingDecodeContext<'_>) -> Result<Self> {
        Ok(match wire::ParamDefinitionComponent::jaw_read(reader)? {
            wire::ParamDefinitionComponent::Container(definition) => Self::Container {
                kind: definition.kind,
                children: definition
                    .list
                    .0
                    .iter()
                    .map(|id| {
                        context
                            .entity(id.id)
                            .context("parameter container child is not live")
                    })
                    .collect::<Result<Vec<_>>>()?,
            },
            definition => Self::Wire(definition),
        })
    }

    fn mirror(source: &Self, context: &IncomingMirrorContext<'_>) -> Result<Self> {
        Ok(match source {
            Self::Container { kind, children } => Self::Container {
                kind: *kind,
                children: children
                    .iter()
                    .map(|&entity| {
                        context
                            .entity(entity)
                            .context("parameter container child is not mirrored")
                    })
                    .collect::<Result<Vec<_>>>()?,
            },
            Self::Wire(definition) => Self::Wire(definition.clone()),
        })
    }

    fn encode_upstream(
        source: &Self,
        context: &UpstreamEncodeContext<'_>,
        output: &mut Vec<u8>,
    ) -> Result<()> {
        source
            .to_wire(|entity| context.entity(entity))?
            .jaw_write(output)?;
        Ok(())
    }
}

pub(crate) fn install(app: &mut App) {
    app.register_n2_component::<N2Global>()
        .register_n2_incoming_component::<N2Global>()
        .register_n2_component::<N2ParameterRoot>()
        .register_n2_incoming_component::<N2ParameterRoot>()
        .register_n2_component::<N2Parameter>()
        .register_n2_incoming_component::<N2Parameter>()
        .register_n2_component::<N2ParamDefinition>()
        .register_n2_incoming_component::<N2ParamDefinition>()
        .register_n2_component::<N2ParamState>()
        .register_n2_incoming_component::<N2ParamState>()
        .add_systems(
            PreUpdate,
            refresh_peer_local_toggles.before(crate::code::CodeSystems::Events),
        );
}
