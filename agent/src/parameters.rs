use std::collections::{HashSet, VecDeque};

use bevy::prelude::*;
use bevy_noodles2::{generated as wire, prelude::*};
use serde_json::{Value, json};

use crate::{AgentError, EntityId, ParameterValue};

pub(crate) fn entity_id(world: &World, entity: Entity) -> Option<EntityId> {
    world
        .resource::<N2Entities>()
        .get_live(entity)
        .map(|id| EntityId(id.to_bits()))
}

pub(crate) fn resolve(world: &World, id: EntityId) -> Result<Entity, AgentError> {
    world
        .resource::<N2Entities>()
        .resolve(id.0)
        .filter(|entity| world.entities().contains(*entity))
        .ok_or_else(|| AgentError::unavailable(format!("Entity {} is unavailable", id.0)))
}

pub(crate) fn current(world: &World, entity: Entity) -> Option<ParameterValue> {
    let state = &world.get::<N2ParamState>(entity)?.0;
    Some(match state {
        wire::ParamStateComponent::Range(state) => numeric(&state.value),
        wire::ParamStateComponent::Number(state) => numeric(&state.value),
        wire::ParamStateComponent::Toggle(state) => ParameterValue::Bool(state.value),
        wire::ParamStateComponent::Select(state) => ParameterValue::OptionId(state.active_id),
        wire::ParamStateComponent::Modes(state) => ParameterValue::OptionId(state.active_id),
        wire::ParamStateComponent::DateTime(state) => ParameterValue::Text(label(&state.value)),
        wire::ParamStateComponent::Progress(state) => ParameterValue::F64(state.normalized),
        _ => return None,
    })
}

pub(crate) fn desired(
    world: &World,
    entity: Entity,
    value: ParameterValue,
) -> Result<wire::ParamStateComponent, AgentError> {
    use wire::{ParamDefinitionComponent as Definition, ParamStateComponent as State};

    let Some(N2ParamDefinition::Wire(definition)) = world.get::<N2ParamDefinition>(entity) else {
        return Err(AgentError::invalid(
            "Entity has no editable parameter definition",
        ));
    };
    let invalid = || AgentError::invalid("Value does not match the parameter type or constraints");
    match (
        definition,
        world.get::<N2ParamState>(entity).map(|state| &state.0),
        value,
    ) {
        (Definition::Range(def), Some(State::Range(_)), value) => {
            let value = to_numeric(value).ok_or_else(invalid)?;
            if !in_bounds(&value, Some(&def.min), Some(&def.max)) {
                return Err(invalid());
            }
            Ok(State::Range(wire::RangeState { value }))
        }
        (Definition::Number(def), Some(State::Number(_)), value) => {
            let value = to_numeric(value).ok_or_else(invalid)?;
            if matches!(value, wire::ParamValue::I64(_)) != def.is_int
                || !in_bounds(
                    &value,
                    optional_numeric(&def.min).as_ref(),
                    optional_numeric(&def.max).as_ref(),
                )
            {
                return Err(invalid());
            }
            Ok(State::Number(wire::NumberState { value }))
        }
        (Definition::Toggle(_), Some(State::Toggle(_)), ParameterValue::Bool(value)) => {
            Ok(State::Toggle(wire::ToggleState { value: value }))
        }
        (Definition::Select(def), Some(State::Select(_)), ParameterValue::OptionId(active_id))
            if active_id == -1 && def.none_allowed
                || def.options.0.iter().any(|option| option.id == active_id) =>
        {
            Ok(State::Select(wire::SelectState { active_id }))
        }
        (Definition::Modes(def), Some(State::Modes(_)), ParameterValue::OptionId(active_id))
            if active_id == -1 && def.none_allowed
                || def.list.0.iter().any(|option| option.id == active_id) =>
        {
            Ok(State::Modes(wire::ModesState { active_id }))
        }
        _ => Err(invalid()),
    }
}

pub(crate) fn editable(world: &mut World, target: Entity) -> bool {
    let mut roots = world.query_filtered::<Entity, With<N2ParameterRoot>>();
    let mut queue: VecDeque<_> = roots.iter(world).collect();
    let mut visited = HashSet::new();
    while let Some(entity) = queue.pop_front() {
        if entity_id(world, entity).is_none()
            || !visited.insert(entity)
            || world
                .get::<N2Parameter>(entity)
                .is_some_and(|parameter| parameter.0.disabled)
        {
            continue;
        }
        if entity == target {
            return world.get::<N2Parameter>(entity).is_some();
        }
        queue.extend(children(world, entity, true));
    }
    false
}

pub(crate) fn describe_tree(world: &World, root: Entity) -> Value {
    let mut queue = VecDeque::from([root]);
    let mut visited = HashSet::new();
    let mut nodes = Vec::new();
    while let Some(entity) = queue.pop_front() {
        let Some(id) = entity_id(world, entity) else {
            continue;
        };
        if !visited.insert(entity) {
            continue;
        }
        if nodes.len() == 256 {
            return json!({"nodes": nodes, "truncated": true});
        }
        let children = children(world, entity, false);
        let child_ids: Vec<_> = children
            .iter()
            .filter_map(|&child| entity_id(world, child))
            .collect();
        queue.extend(children);
        let parameter = world.get::<N2Parameter>(entity);
        nodes.push(json!({
            "id": id,
            "label": parameter.map(|parameter| label(&parameter.0.label)),
            "disabled": parameter.is_some_and(|parameter| parameter.0.disabled),
            "definition": definition_json(world.get::<N2ParamDefinition>(entity)),
            "value": current(world, entity),
            "children": child_ids,
        }));
    }
    json!({"nodes": nodes, "truncated": false})
}

fn children(world: &World, entity: Entity, active_only: bool) -> Vec<Entity> {
    use wire::ParamDefinitionComponent as Definition;
    if let Some(N2ParamDefinition::Container { children, .. }) =
        world.get::<N2ParamDefinition>(entity)
    {
        return children.clone();
    }
    let ids = match world.get::<N2ParamDefinition>(entity) {
        Some(N2ParamDefinition::Wire(Definition::Container(def))) => {
            def.list.0.iter().collect::<Vec<_>>()
        }
        Some(N2ParamDefinition::Wire(Definition::Modes(def))) => {
            let active = match world.get::<N2ParamState>(entity) {
                Some(N2ParamState(wire::ParamStateComponent::Modes(state))) => {
                    Some(state.active_id)
                }
                _ => None,
            };
            def.list
                .0
                .iter()
                .filter(|option| !active_only || Some(option.id) == active)
                .flat_map(|option| &option.list.0)
                .collect()
        }
        Some(N2ParamDefinition::Wire(Definition::List(_))) => {
            match world.get::<N2ParamState>(entity) {
                Some(N2ParamState(wire::ParamStateComponent::List(state))) => {
                    state.list.0.iter().collect()
                }
                _ => Vec::new(),
            }
        }
        _ => Vec::new(),
    };
    let entities = world.resource::<N2Entities>();
    ids.into_iter()
        .filter_map(|id| entities.resolve(id.id))
        .collect()
}

fn definition_json(def: Option<&N2ParamDefinition>) -> Value {
    use wire::ParamDefinitionComponent as Definition;
    match def {
        None => Value::Null,
        Some(
            N2ParamDefinition::Container { .. } | N2ParamDefinition::Wire(Definition::Container(_)),
        ) => json!({"kind":"container"}),
        Some(N2ParamDefinition::Wire(def)) => match def {
            Definition::Range(def) => json!({
                "kind":"range", "min":numeric(&def.min), "max":numeric(&def.max),
                "step":optional_numeric(&def.step).as_ref().map(numeric), "unit":label(&def.unit),
            }),
            Definition::Number(def) => json!({
                "kind":"number", "is_int":def.is_int,
                "min":optional_numeric(&def.min).as_ref().map(numeric),
                "max":optional_numeric(&def.max).as_ref().map(numeric),
                "step":optional_numeric(&def.step).as_ref().map(numeric),
            }),
            Definition::Select(def) => {
                let options: Vec<_> = def
                    .options
                    .0
                    .iter()
                    .map(|option| json!({"id":option.id,"label":label(&option.label)}))
                    .collect();
                json!({"kind":"select","none_allowed":def.none_allowed,"options":options})
            }
            Definition::Modes(def) => {
                let options: Vec<_> = def
                    .list
                    .0
                    .iter()
                    .map(|option| json!({"id":option.id,"label":label(&option.label)}))
                    .collect();
                json!({"kind":"modes","none_allowed":def.none_allowed,"options":options})
            }
            Definition::Label(def) => {
                json!({"kind":"label", "text":String::from_utf8_lossy(&def.text.0)})
            }
            Definition::Toggle(_) => json!({"kind":"toggle"}),
            Definition::Button(_) => json!({"kind":"button"}),
            Definition::DateTime(_) => json!({"kind":"date_time"}),
            Definition::List(_) => json!({"kind":"list"}),
            Definition::Container(_) => json!({"kind":"container"}),
            Definition::Progress(_) => json!({"kind":"progress"}),
        },
    }
}

fn label(value: &wire::ParamLabelString) -> String {
    String::from_utf8_lossy(&value.0).into_owned()
}

fn numeric(value: &wire::ParamValue) -> ParameterValue {
    match value {
        wire::ParamValue::I64(value) => ParameterValue::I64(value.to_string()),
        wire::ParamValue::F64(value) => ParameterValue::F64(*value),
    }
}

fn optional_numeric(value: &wire::MaybeParamValue) -> Option<wire::ParamValue> {
    match value {
        wire::MaybeParamValue::Absent => None,
        wire::MaybeParamValue::I64(value) => Some(wire::ParamValue::I64(*value)),
        wire::MaybeParamValue::F64(value) => Some(wire::ParamValue::F64(*value)),
    }
}

fn to_numeric(value: ParameterValue) -> Option<wire::ParamValue> {
    match value {
        ParameterValue::I64(value) => value.parse().ok().map(wire::ParamValue::I64),
        ParameterValue::F64(value) if value.is_finite() => Some(wire::ParamValue::F64(value)),
        _ => None,
    }
}

fn in_bounds(
    value: &wire::ParamValue,
    min: Option<&wire::ParamValue>,
    max: Option<&wire::ParamValue>,
) -> bool {
    fn le(left: &wire::ParamValue, right: &wire::ParamValue) -> bool {
        match (left, right) {
            (wire::ParamValue::I64(a), wire::ParamValue::I64(b)) => a <= b,
            (wire::ParamValue::F64(a), wire::ParamValue::F64(b)) => a <= b,
            _ => false,
        }
    }
    min.is_none_or(|min| le(min, value)) && max.is_none_or(|max| le(value, max))
}
