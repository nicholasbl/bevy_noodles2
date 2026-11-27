use std::io::Cursor;

use bevy::{ecs::error::Result, prelude::*};
use bevy_noodles2::{
    component::{ComponentTypeKey, N2Component, N2ComponentAppExt},
    generated as wire,
    peer::{
        IncomingDecodeContext, IncomingMirrorContext, N2IncomingAppExt, N2IncomingComponent,
        UpstreamEncodeContext,
    },
    prelude::*,
};

use super::{
    interaction_demo::{DemoStatus, is_client, is_host},
    proposal_authority::ProposalAuthority,
};

const TARGET: &str = "Green cube";
pub const LIMIT: f32 = 1.25;

#[derive(Component)]
struct Movable;

#[derive(Component)]
struct DemoComponent<T: Send + Sync + 'static, const ID: u16>(T);

impl<T: wire::JawWrite + Send + Sync + 'static, const ID: u16> N2Component
    for DemoComponent<T, ID>
{
    const TYPE: ComponentTypeKey = ComponentTypeKey::new(wire::EXTENSION_CORE, ID);

    fn encode(&self, _world: &World, output: &mut Vec<u8>) -> Result<()> {
        self.0.jaw_write(output)?;
        Ok(())
    }
}

impl<T, const ID: u16> N2IncomingComponent for DemoComponent<T, ID>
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

impl<T: Send + Sync + 'static, const ID: u16> From<T> for DemoComponent<T, ID> {
    fn from(value: T) -> Self {
        Self(value)
    }
}

type Selectable = DemoComponent<wire::CanSelectComponent, { wire::CORE_COMP_CAN_SELECT }>;
type Interactive = DemoComponent<wire::InteractiveComponent, { wire::CORE_COMP_INTERACTIVE }>;
type HitBounds =
    DemoComponent<wire::InteractionBoundsComponent, { wire::CORE_COMP_INTERACTION_BOUNDS }>;
type Translation = DemoComponent<wire::CanTranslateComponent, { wire::CORE_COMP_CAN_TRANSLATE }>;

struct Drag {
    target: Entity,
    parent: Entity,
    proposal: Entity,
    preview: Entity,
    desired: Transform,
}

pub fn install(app: &mut App) {
    app.register_n2_component::<Selectable>()
        .register_n2_component::<Interactive>()
        .register_n2_component::<HitBounds>()
        .register_n2_component::<Translation>()
        .register_n2_incoming_component::<Selectable>()
        .register_n2_incoming_component::<Interactive>()
        .register_n2_incoming_component::<HitBounds>()
        .register_n2_incoming_component::<Translation>()
        .add_systems(PostStartup, setup_target.run_if(is_host))
        .add_systems(Update, move_preview.run_if(is_client))
        .add_systems(Update, apply_transform_proposals.run_if(is_host));
}

fn setup_target(mut commands: Commands, meshes: Query<(Entity, &Name, &Transform), With<Mesh3d>>) {
    let Some((target, _, transform)) = meshes.iter().find(|(_, name, _)| name.as_str() == TARGET)
    else {
        return;
    };
    let parent = commands
        .spawn((
            Name::new("Proposal parent"),
            Transform::from_rotation(Quat::from_rotation_y(0.65)),
        ))
        .id();
    let limit = wire::AxisRange {
        min: -LIMIT,
        max: LIMIT,
    };
    let locked = wire::AxisRange {
        min: transform.translation.y,
        max: transform.translation.y,
    };
    let mut flags = wire::AllowedAxisFlags::default();
    flags.set_x_min_enable(1);
    flags.set_x_max_enable(1);
    flags.set_y_min_enable(1);
    flags.set_y_max_enable(1);
    flags.set_z_min_enable(1);
    flags.set_z_max_enable(1);
    let bounds = wire::ConservativeBounds::AABB(wire::AABB {
        min: wire::Vec3 {
            x: -0.25,
            y: -0.25,
            z: -0.25,
        },
        max: wire::Vec3 {
            x: 0.25,
            y: 0.25,
            z: 0.25,
        },
    });
    commands.entity(target).insert((
        Movable,
        ChildOf(parent),
        Selectable::from(wire::CanSelectComponent),
        Interactive::from(wire::InteractiveComponent),
        HitBounds::from(wire::InteractionBoundsComponent { bounds }),
        Translation::from(wire::CanTranslateComponent {
            axes: wire::AllowedAxis {
                x: limit,
                y: locked,
                z: limit,
                flags,
            },
        }),
    ));
}

fn proposal_value(value: &Transform) -> N2TransformProposal {
    let vector = |v: Vec3| wire::Vec3 {
        x: v.x,
        y: v.y,
        z: v.z,
    };
    N2TransformProposal(N2Transform {
        position: vector(value.translation),
        rotation: wire::UnitQuaternion {
            x: value.rotation.x,
            y: value.rotation.y,
            z: value.rotation.z,
            w: value.rotation.w,
        },
        scale: vector(value.scale),
    })
}

fn move_preview(
    keys: Res<ButtonInput<KeyCode>>,
    time: Res<Time>,
    entities: Res<N2Entities>,
    targets: Query<(Entity, &Name, &ChildOf, &Mesh3d, &Transform)>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut preview_material: Local<Option<Handle<StandardMaterial>>>,
    mut drag: Local<Option<Drag>>,
    mut status: ResMut<DemoStatus>,
    mut commands: Commands,
) {
    let pressed = |key| f32::from(u8::from(keys.pressed(key)));
    let direction = Vec3::new(
        pressed(KeyCode::ArrowRight) - pressed(KeyCode::ArrowLeft),
        0.0,
        pressed(KeyCode::ArrowDown) - pressed(KeyCode::ArrowUp),
    );
    let target = targets.iter().find(|(entity, name, _, _, _)| {
        name.as_str() == TARGET && entities.get_live(*entity).is_some()
    });
    let desired_target = target
        .as_ref()
        .map(|(entity, _, parent, _, _)| (*entity, parent.parent()));
    if drag.as_ref().is_some_and(|drag| {
        direction == Vec3::ZERO || desired_target != Some((drag.target, drag.parent))
    }) {
        let previous = drag.take().unwrap();
        commands.entity(previous.proposal).try_despawn();
        commands.entity(previous.preview).try_despawn();
        status.0 = "Proposal withdrawn".into();
    }
    if direction == Vec3::ZERO {
        return;
    }
    let Some((target, _, parent, mesh, transform)) = target else {
        return;
    };
    let offset = direction.normalize() * (2.5 * time.delta_secs());
    if let Some(drag) = drag.as_mut() {
        drag.desired.translation += offset;
        commands
            .entity(drag.proposal)
            .insert(proposal_value(&drag.desired));
        commands.entity(drag.preview).insert(drag.desired);
    } else {
        let mut desired = *transform;
        desired.translation += offset;
        let material = preview_material
            .get_or_insert_with(|| {
                materials.add(StandardMaterial {
                    base_color: Color::srgba(1.0, 1.0, 1.0, 0.33),
                    alpha_mode: AlphaMode::Blend,
                    unlit: true,
                    ..Default::default()
                })
            })
            .clone();
        let proposal = commands
            .spawn((N2ProposalTarget(target), proposal_value(&desired)))
            .id();
        let preview = commands
            .spawn((
                Name::new("Local proposal preview"),
                mesh.clone(),
                MeshMaterial3d(material),
                desired,
                ChildOf(parent.parent()),
                NoN2Publish,
            ))
            .id();
        *drag = Some(Drag {
            target,
            parent: parent.parent(),
            proposal,
            preview,
            desired,
        });
    }
    if let Some(drag) = drag.as_ref() {
        let p = drag.desired.translation;
        status.0 = format!("Proposed parent-local x={:.2}, z={:.2}", p.x, p.z);
    }
}

fn apply_transform_proposals(
    authority: ProposalAuthority,
    proposals: Query<(Entity, &N2ProposalTarget, &N2TransformProposal)>,
    mut targets: Query<(Entity, Ref<ChildOf>, &mut Transform), With<Movable>>,
    mut status: ResMut<DemoStatus>,
) {
    for (target, parent, mut transform) in &mut targets {
        if parent.is_changed() {
            continue;
        }
        let selected = proposals
            .iter()
            .filter_map(|(entity, proposal_target, proposal)| {
                if proposal_target.0 != target {
                    return None;
                }
                let position = proposal.0.position;
                let translation = Vec3::new(position.x, position.y, position.z);
                if !translation.is_finite() {
                    return None;
                }
                Some((authority.active(entity, target)?, translation))
            })
            .min_by_key(|(id, _)| *id);
        if let Some((_, proposed)) = selected {
            // This owner accepts only horizontal movement in the target's
            // existing parent frame, within the demonstrated scene bounds.
            let next = Vec3::new(
                proposed.x.clamp(-LIMIT, LIMIT),
                transform.translation.y,
                proposed.z.clamp(-LIMIT, LIMIT),
            );
            if transform.translation != next {
                transform.translation = next;
                status.0 = format!("Applied parent-local x={:.2}, z={:.2}", next.x, next.z);
            }
        }
    }
}
