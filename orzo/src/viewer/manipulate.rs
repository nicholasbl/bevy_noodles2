use crate::theme::{self, fa};
use bevy::{camera::primitives::Aabb, ecs::system::SystemParam, prelude::*};
use bevy_egui::egui;
use bevy_noodles2::{generated as w, prelude::*};
use std::f32::consts::PI;

type Limits = [(f32, f32); 3];
fn limits(axes: w::AllowedAxis) -> Option<Limits> {
    let f = axes.flags;
    let mut result = [(0., 0.); 3];
    for (out, (range, min, max)) in result.iter_mut().zip([
        (axes.x, f.x_min_enable(), f.x_max_enable()),
        (axes.y, f.y_min_enable(), f.y_max_enable()),
        (axes.z, f.z_min_enable(), f.z_max_enable()),
    ]) {
        let lo = if min != 0 { range.min } else { f32::MIN };
        let hi = if max != 0 { range.max } else { f32::MAX };
        if !lo.is_finite() || !hi.is_finite() || lo > hi {
            return None;
        }
        *out = (lo, hi);
    }
    Some(result)
}

fn fields(ui: &mut egui::Ui, v: &mut Vec3, limits: Limits, speed: f32) {
    ui.horizontal_wrapped(|ui| {
        for (i, (lo, hi)) in limits.into_iter().enumerate() {
            ui.add_enabled(
                lo < hi,
                egui::DragValue::new(&mut v[i])
                    .speed(speed)
                    .range(lo..=hi)
                    .prefix(["X ", "Y ", "Z "][i]),
            );
        }
    });
}

fn rotation(ui: &mut egui::Ui, q: &mut Quat, limit: &w::RotationConstraint) {
    match limit {
        w::RotationConstraint::Unrestricted => {
            let (x, y, z) = q.to_euler(EulerRot::XYZ);
            let mut angles = Vec3::new(x, y, z) * 180. / PI;
            let base = angles;
            fields(ui, &mut angles, [(-180., 180.); 3], 0.5);
            if angles != base {
                let a = angles * PI / 180.;
                *q = Quat::from_euler(EulerRot::XYZ, a.x, a.y, a.z);
            }
        }
        w::RotationConstraint::Axis(c) => {
            let a = c.parent_local_axis;
            let r = c.reference;
            let axis = Vec3::new(a.x, a.y, a.z);
            let reference = Quat::from_xyzw(r.x, r.y, r.z, r.w);
            let flags = c.flags;
            let lo = if flags.min_enable() != 0 {
                c.min_angle
            } else {
                -PI
            };
            let hi = if flags.max_enable() != 0 {
                c.max_angle
            } else {
                PI
            };
            if !axis.is_normalized()
                || !reference.is_normalized()
                || !(-PI..=PI).contains(&lo)
                || !(lo..=PI).contains(&hi)
            {
                ui.small("Invalid rotation limits");
                return;
            }
            let relative = *q * reference.inverse();
            let angle = 2. * relative.xyz().dot(axis).atan2(relative.w);
            let mut degrees = ((angle + PI).rem_euclid(2. * PI) - PI).to_degrees();
            if ui
                .add(
                    egui::DragValue::new(&mut degrees)
                        .range(lo.to_degrees()..=hi.to_degrees())
                        .speed(0.5)
                        .suffix("°"),
                )
                .changed()
            {
                *q = Quat::from_axis_angle(axis, degrees.to_radians().clamp(lo, hi)) * reference;
            }
        }
    }
}

fn proposal(t: Transform) -> N2TransformProposal {
    let vector = |v: Vec3| w::Vec3 {
        x: v.x,
        y: v.y,
        z: v.z,
    };
    let [x, y, z, w] = t.rotation.to_array();
    N2TransformProposal(N2Transform {
        position: vector(t.translation),
        rotation: w::UnitQuaternion { x, y, z, w },
        scale: vector(t.scale),
    })
}

#[derive(Clone, PartialEq)]
struct Base {
    entity: Entity,
    transform: Transform,
    parent: Option<Entity>,
    translation: Option<Limits>,
    scale: Option<Limits>,
    rotation: Option<w::RotationConstraint>,
}

type Target = (
    &'static Transform,
    Option<&'static ChildOf>,
    Option<&'static N2CanTranslate>,
    Option<&'static N2CanScale>,
    Option<&'static N2CanRotate>,
    Has<N2InteractionBounds>,
);
#[derive(SystemParam)]
pub(super) struct Manipulation<'w, 's> {
    commands: Commands<'w, 's>,
    targets: Query<'w, 's, Target, With<N2Interactive>>,
    globals: Query<'w, 's, &'static GlobalTransform>,
    bounds: Query<'w, 's, &'static Aabb>,
    draft: Local<'s, Option<(Base, Transform)>>,
    pending: Local<'s, Option<(Entity, f64)>>,
    time: Res<'w, Time<Real>>,
}

impl Manipulation<'_, '_> {
    pub fn refresh(&mut self, selected: Option<Entity>) {
        let current = selected.and_then(|entity| {
            let (t, parent, pos, scale, rot, _) = self.targets.get(entity).ok()?;
            if pos.is_none() && rot.is_none() && scale.is_none() {
                return None;
            }
            Some(Base {
                entity,
                transform: *t,
                parent: parent.map(ChildOf::parent),
                translation: pos.and_then(|p| limits(p.0.axes)),
                scale: scale.and_then(|p| limits(p.0.axes)),
                rotation: rot.map(|r| r.0.constraint.clone()),
            })
        });
        let reset = self.draft.as_ref().map(|d| &d.0) != current.as_ref();
        if reset
            || self
                .pending
                .is_some_and(|(_, until)| until <= self.time.elapsed_secs_f64())
        {
            if let Some((e, _)) = self.pending.take() {
                self.commands.entity(e).try_despawn();
            }
            *self.draft = current.map(|b| {
                let t = b.transform;
                (b, t)
            });
        }
    }

    pub fn editor(&mut self, ui: &mut egui::Ui) -> bool {
        let Some((base, t)) = self.draft.as_mut() else {
            return false;
        };
        ui.separator();
        theme::section(ui, fa::MOVE, "Edit local transform");
        if self.pending.is_some() {
            if ui.button("Pending · Withdraw").clicked() {
                self.commands
                    .entity(self.pending.take().unwrap().0)
                    .try_despawn();
                *t = base.transform;
            }
            return true;
        }
        if let Some(ranges) = base.translation {
            ui.small("Position");
            fields(ui, &mut t.translation, ranges, 0.01);
        }
        if let Some(limit) = &base.rotation {
            ui.small("Rotation (degrees)");
            rotation(ui, &mut t.rotation, limit);
        }
        if let Some(ranges) = base.scale {
            ui.small("Scale");
            fields(ui, &mut t.scale, ranges, 0.01);
        }
        let valid = t.translation.is_finite() && t.scale.is_finite() && t.rotation.is_normalized();
        ui.horizontal(|ui| {
            if ui
                .add_enabled(valid && *t != base.transform, egui::Button::new("Apply"))
                .clicked()
            {
                let entity = self
                    .commands
                    .spawn((N2ProposalTarget(base.entity), proposal(*t)))
                    .id();
                *self.pending = Some((entity, self.time.elapsed_secs_f64() + 5.));
            }
            if ui.button("Reset").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                *t = base.transform;
            }
        });
        true
    }

    pub fn handles(
        &mut self,
        ui: &mut egui::Ui,
        cam: &Camera,
        camera_entity: Entity,
        scale: f32,
    ) -> bool {
        let Some((base, t)) = self.draft.as_mut() else {
            return false;
        };
        let Ok((_, _, _, _, _, true)) = self.targets.get(base.entity) else {
            return false;
        };
        let Ok(camera) = self.globals.get(camera_entity) else {
            return false;
        };
        let parent = base
            .parent
            .and_then(|p| self.globals.get(p).ok())
            .copied()
            .unwrap_or_default();
        let project = |p| {
            cam.world_to_viewport(camera, p)
                .ok()
                .map(|p| egui::pos2(p.x * scale, p.y * scale))
        };
        let rect = ui.available_rect_before_wrap();
        let painter = ui.painter().with_clip_rect(rect);
        let world = parent.mul_transform(*t);
        if *t != base.transform
            && let Ok(bounds) = self.bounds.get(base.entity)
        {
            let corner = |bits: usize| {
                let signs = Vec3::new(
                    if bits & 1 == 0 { -1. } else { 1. },
                    if bits & 2 == 0 { -1. } else { 1. },
                    if bits & 4 == 0 { -1. } else { 1. },
                );
                project(world.transform_point(
                    Vec3::from(bounds.center) + signs * Vec3::from(bounds.half_extents),
                ))
            };
            for i in 0..8 {
                for mask in [1, 2, 4] {
                    if i & mask == 0
                        && let (Some(a), Some(b)) = (corner(i), corner(i | mask))
                    {
                        painter.line_segment([a, b], (1.5, crate::ACCENT));
                    }
                }
            }
        }
        let Some(ranges) = base.translation else {
            return false;
        };
        let Some(origin) = project(world.translation()).filter(|p| rect.contains(*p)) else {
            return false;
        };
        let mut busy = false;
        for (i, (lo, hi)) in ranges.into_iter().enumerate() {
            if lo == hi || self.pending.is_some() {
                continue;
            }
            let axis = parent
                .affine()
                .transform_vector3([Vec3::X, Vec3::Y, Vec3::Z][i]);
            let step = world.translation().distance(camera.translation()) * 0.01 / axis.length();
            let Some(end) = project(world.translation() + axis * step) else {
                continue;
            };
            let delta = end - origin;
            if !delta.is_finite() || delta.length() < 0.1 {
                continue;
            }
            let tip = origin + delta.normalized() * 64.;
            let color = [
                egui::Color32::LIGHT_RED,
                egui::Color32::LIGHT_GREEN,
                egui::Color32::LIGHT_BLUE,
            ][i];
            painter.line_segment([origin, tip], (2., color));
            let response = ui.interact(
                egui::Rect::from_center_size(tip, egui::Vec2::splat(24.)).intersect(rect),
                ui.id().with((base.entity, i)),
                egui::Sense::drag(),
            );
            busy |= response.hovered() || response.dragged();
            painter.circle_filled(tip, if response.hovered() { 9. } else { 7. }, color);
            if response.dragged() {
                let change = response.drag_delta().dot(delta) / delta.length_sq() * step;
                t.translation[i] = (t.translation[i] + change).clamp(lo, hi);
            }
        }
        busy
    }
}

#[test]
fn enabled_limits_only() {
    let mut axes = w::AllowedAxis {
        x: w::AxisRange { min: 2., max: 1. },
        ..default()
    };
    assert_eq!(limits(axes).unwrap()[0], (f32::MIN, f32::MAX));
    axes.flags.set_x_min_enable(1);
    axes.flags.set_x_max_enable(1);
    assert!(limits(axes).is_none());
}
