use bevy::prelude::*;
use bevy_noodles2::{generated as wire, prelude::*};

use super::{
    interaction_demo::{DemoStatus, is_client, is_host},
    proposal_authority::ProposalAuthority,
};

const ROOT: &str = "Scene settings";
pub const SPACING: &str = "Scene spacing";
const MIN: f64 = 0.5;
pub const MAX: f64 = 2.25;
const STEP: f64 = 0.25;

#[derive(Component)]
struct Axis(Vec3);

pub fn install(app: &mut App) {
    app.add_systems(PostStartup, setup_parameters.run_if(is_host))
        .add_systems(
            Update,
            (apply_spacing_proposals, position_shapes)
                .chain()
                .run_if(is_host),
        )
        .add_systems(
            Update,
            (edit_spacing, show_spacing).chain().run_if(is_client),
        );
}

fn setup_parameters(mut commands: Commands, shapes: Query<(Entity, &Transform), With<Mesh3d>>) {
    for (entity, transform) in &shapes {
        commands.entity(entity).insert(Axis(transform.translation));
    }
    let spacing = commands
        .spawn((
            Name::new(SPACING),
            N2Parameter::new(SPACING),
            N2ParamDefinition::Wire(wire::ParamDefinitionComponent::Range(
                wire::RangeDefinition {
                    min: wire::ParamValue::F64(MIN),
                    max: wire::ParamValue::F64(MAX),
                    step: wire::MaybeParamValue::F64(STEP),
                    unit: wire::ParamLabelString(b"m".to_vec()),
                    kind: wire::RangeKind::Slider,
                },
            )),
            N2ParamState(range(1.0)),
        ))
        .id();
    commands.spawn((
        Name::new(ROOT),
        N2Global::default(),
        N2ParameterRoot::default(),
        N2Parameter::new(ROOT),
        N2ParamDefinition::Container {
            kind: wire::ContainerKind::Group,
            children: vec![spacing],
        },
        N2ParamState(wire::ParamStateComponent::Container(wire::ContainerState)),
    ));
}

fn range(value: f64) -> wire::ParamStateComponent {
    wire::ParamStateComponent::Range(wire::RangeState {
        value: wire::ParamValue::F64(value),
    })
}

pub fn spacing_value(state: &wire::ParamStateComponent) -> Option<f64> {
    match state {
        wire::ParamStateComponent::Range(wire::RangeState {
            value: wire::ParamValue::F64(value),
        }) if value.is_finite() => Some(*value),
        _ => None,
    }
}

fn spacing_entity(
    roots: &Query<(&Name, &N2ParamDefinition), (With<N2Global>, With<N2ParameterRoot>)>,
) -> Option<Entity> {
    roots.iter().find_map(|(name, definition)| {
        if name.as_str() != ROOT {
            return None;
        }
        let N2ParamDefinition::Container { children, .. } = definition else {
            return None;
        };
        children.first().copied()
    })
}

fn edit_spacing(
    keys: Res<ButtonInput<KeyCode>>,
    roots: Query<(&Name, &N2ParamDefinition), (With<N2Global>, With<N2ParameterRoot>)>,
    parameters: Query<(&N2Parameter, &N2ParamState, &N2ParamDefinition)>,
    mut pending: Local<Option<(Entity, Entity)>>,
    proposals: Query<&N2ProposalTarget>,
    mut commands: Commands,
) {
    let direction = i8::from(keys.just_pressed(KeyCode::ArrowUp))
        - i8::from(keys.just_pressed(KeyCode::ArrowDown));
    if direction == 0 {
        return;
    }
    let Some(target) = spacing_entity(&roots) else {
        return;
    };
    let Ok((
        parameter,
        value,
        N2ParamDefinition::Wire(wire::ParamDefinitionComponent::Range(definition)),
    )) = parameters.get(target)
    else {
        return;
    };
    let (Some(current), wire::MaybeParamValue::F64(step)) =
        (spacing_value(&value.0), &definition.step)
    else {
        return;
    };
    if parameter.0.disabled {
        return;
    }
    let proposal = N2ParameterValueProposal(range(current + f64::from(direction) * *step));
    if let Some((previous, entity)) = pending.take() {
        if proposals.contains(entity) {
            if previous == target {
                commands.entity(entity).insert(proposal);
                *pending = Some((target, entity));
                return;
            }
            commands.entity(entity).despawn();
        }
    }
    let entity = commands.spawn((N2ProposalTarget(target), proposal)).id();
    *pending = Some((target, entity));
}

fn apply_spacing_proposals(
    roots: Query<(&Name, &N2ParamDefinition), (With<N2Global>, With<N2ParameterRoot>)>,
    mut parameters: Query<(&N2Parameter, &mut N2ParamState), Without<N2ParameterRoot>>,
    proposals: Query<(Entity, &N2ProposalTarget, &N2ParameterValueProposal)>,
    authority: ProposalAuthority,
) {
    let Some(target) = spacing_entity(&roots) else {
        return;
    };
    let Ok((parameter, mut value)) = parameters.get_mut(target) else {
        return;
    };
    if parameter.0.disabled {
        return;
    }
    let selected = proposals
        .iter()
        .filter_map(|(entity, proposal_target, proposal)| {
            if proposal_target.0 != target {
                return None;
            }
            Some((
                authority.active(entity, target)?,
                spacing_value(&proposal.0)?,
            ))
        })
        .min_by_key(|(id, _)| *id);
    if let Some((_, proposed)) = selected {
        let next = range(proposed.clamp(MIN, MAX));
        if value.0 != next {
            value.0 = next;
        }
    }
}

fn position_shapes(
    roots: Query<(&Name, &N2ParamDefinition), (With<N2Global>, With<N2ParameterRoot>)>,
    values: Query<Ref<N2ParamState>>,
    mut shapes: Query<(&Axis, &mut Transform)>,
    mut status: ResMut<DemoStatus>,
) {
    let Some(value) = spacing_entity(&roots).and_then(|entity| values.get(entity).ok()) else {
        return;
    };
    if value.is_changed() {
        if let Some(spacing) = spacing_value(&value.0) {
            for (axis, mut transform) in &mut shapes {
                transform.translation = axis.0 * spacing as f32;
            }
            status.0 = format!("Scene spacing: {spacing:.2} m");
        }
    }
}

fn show_spacing(
    roots: Query<(&Name, &N2ParamDefinition), (With<N2Global>, With<N2ParameterRoot>)>,
    values: Query<Ref<N2ParamState>>,
    mut status: ResMut<DemoStatus>,
) {
    let Some(value) = spacing_entity(&roots).and_then(|entity| values.get(entity).ok()) else {
        return;
    };
    if value.is_changed() {
        if let Some(spacing) = spacing_value(&value.0) {
            status.0 = format!("Scene spacing: {spacing:.2} m");
        }
    }
}
