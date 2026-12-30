use super::View;
use bevy::{
    camera::primitives::Aabb,
    input::mouse::{AccumulatedMouseMotion, AccumulatedMouseScroll, MouseScrollUnit},
    prelude::*,
};
use bevy_noodles2::prelude::*;

#[derive(Resource)]
pub(super) struct Orbit {
    center: Vec3,
    distance: f32,
    yaw: f32,
    pitch: f32,
    last_count: usize,
}
impl Default for Orbit {
    fn default() -> Self {
        Self {
            center: Vec3::ZERO,
            distance: 8.,
            yaw: 0.6,
            pitch: -0.5,
            last_count: 0,
        }
    }
}

fn world_bounds(transform: &GlobalTransform, bounds: &Aabb) -> (Vec3, Vec3) {
    let center = transform.transform_point(bounds.center.into());
    let matrix = transform.affine().matrix3;
    let half: Vec3 = (matrix.x_axis.abs() * bounds.half_extents.x
        + matrix.y_axis.abs() * bounds.half_extents.y
        + matrix.z_axis.abs() * bounds.half_extents.z)
        .into();
    (center - half, center + half)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn navigate(
    mut view: ResMut<View>,
    mut orbit: ResMut<Orbit>,
    window: Single<&Window>,
    mut camera: Single<
        (&Camera, &GlobalTransform, &mut Transform, &mut Projection),
        With<Camera3d>,
    >,
    meshes: Query<(Entity, &GlobalTransform, &Aabb, Has<InstanceList>), With<Mesh3d>>,
    buttons: Res<ButtonInput<MouseButton>>,
    keys: Res<ButtonInput<KeyCode>>,
    motion: Res<AccumulatedMouseMotion>,
    scroll: Res<AccumulatedMouseScroll>,
    time: Res<Time>,
    mut rays: MeshRayCast,
    mut gizmos: Gizmos,
) {
    let (cam, global, transform, projection) = &mut *camera;
    let orbit = &mut *orbit;
    let pointer = window.cursor_position().filter(|p| {
        window.focused
            && !view.pointer_busy
            && cam
                .logical_viewport_rect()
                .is_some_and(|rect| rect.contains(*p))
    });
    if let Some(cursor) = pointer
        && buttons.just_pressed(MouseButton::Left)
        && let Ok(ray) = cam.viewport_to_world(global, cursor)
    {
        let filter = |entity| meshes.get(entity).is_ok_and(|(_, _, _, batch)| !batch);
        view.selected = rays
            .cast_ray(ray, &MeshRayCastSettings::default().with_filter(&filter))
            .first()
            .map(|hit| hit.0);
    }
    let keyboard = window.focused && !view.keyboard_busy;
    let selected = view.selected.and_then(|e| meshes.get(e).ok());
    if let Some((_, world, bounds, _)) = selected {
        let (min, max) = world_bounds(world, bounds);
        gizmos.cube(
            Transform::from_translation((min + max) * 0.5).with_scale(max - min),
            Color::srgb(1., 0.75, 0.24),
        );
    }
    if std::mem::take(&mut view.reset) {
        *orbit = Orbit::default();
        view.fit = true;
    }
    let focus = std::mem::take(&mut view.focus) || (keyboard && keys.just_pressed(KeyCode::KeyF));
    let count = meshes.iter().len();
    if view.fit || focus || (!view.manual && count != orbit.last_count) {
        let mut min = Vec3::splat(f32::INFINITY);
        let mut max = -min;
        for (entity, world, bounds, _) in &meshes {
            if focus && selected.is_some() && view.selected != Some(entity) {
                continue;
            }
            let (a, b) = world_bounds(world, bounds);
            if a.is_finite() && b.is_finite() {
                min = min.min(a);
                max = max.max(b);
            }
        }
        if min.is_finite() {
            orbit.center = (min + max) * 0.5;
            let size = cam.logical_viewport_size().unwrap_or(Vec2::ONE);
            let aspect = (size.x / size.y.max(1.)).clamp(0.01, 1.);
            orbit.distance = ((max - min).length() * 1.5 / aspect).max(0.01);
        }
        view.fit = false;
        view.manual = focus;
    }
    orbit.last_count = count;
    if pointer.is_some() {
        let delta = motion.delta;
        if buttons.pressed(MouseButton::Right) {
            orbit.yaw -= delta.x * 0.006;
            orbit.pitch = (orbit.pitch - delta.y * 0.006).clamp(-1.56, 1.56);
            view.manual = true;
        } else if buttons.pressed(MouseButton::Middle) {
            orbit.center +=
                transform.rotation * Vec3::new(-delta.x, delta.y, 0.) * orbit.distance * 0.0015;
            view.manual = true;
        }
        if scroll.delta.y != 0. {
            let rate = if scroll.unit == MouseScrollUnit::Line {
                0.13
            } else {
                0.002
            };
            orbit.distance = (orbit.distance * (-scroll.delta.y * rate).exp()).clamp(0.001, 1e12);
            view.manual = true;
        }
    }
    let rotation = Quat::from_euler(EulerRot::YXZ, orbit.yaw, orbit.pitch, 0.);
    if keyboard && buttons.pressed(MouseButton::Right) && pointer.is_some() {
        let down = |code| keys.pressed(code) as u8 as f32;
        let direction = Vec3::new(
            down(KeyCode::KeyD) - down(KeyCode::KeyA),
            down(KeyCode::KeyE) - down(KeyCode::KeyQ),
            down(KeyCode::KeyS) - down(KeyCode::KeyW),
        );
        orbit.center += rotation * direction * orbit.distance * time.delta_secs();
    }
    if let Projection::Perspective(lens) = &mut **projection {
        lens.near = orbit.distance * 0.0001;
        lens.far = orbit.distance * 1000.;
    }
    **transform = Transform::from_translation(orbit.center + rotation * Vec3::Z * orbit.distance)
        .with_rotation(rotation);
}

#[test]
fn bounds_cover_rotation_and_negative_scale() {
    let world = GlobalTransform::from(
        Transform::from_xyz(5., 0., 0.)
            .with_scale(Vec3::new(-2., 3., 1.))
            .with_rotation(Quat::from_rotation_z(std::f32::consts::FRAC_PI_2)),
    );
    let (min, max) = world_bounds(&world, &Aabb::from_min_max(Vec3::ZERO, Vec3::ONE));
    assert!(min.abs_diff_eq(Vec3::new(2., -2., 0.), 1e-5));
    assert!(max.abs_diff_eq(Vec3::new(5., 0., 1.), 1e-5));
}
