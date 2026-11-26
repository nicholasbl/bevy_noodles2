use bevy::prelude::*;
use bevy_noodles2::prelude::NoN2Publish;

pub const MAIN: &str = "127.0.0.1:7100";
pub const CAMERA_POSITION: Vec3 = Vec3::new(3.0, 2.5, 4.0);
pub const CAMERA_TARGET: Vec3 = Vec3::splat(1.0 / 3.0);

pub fn spawn_view(commands: &mut Commands, camera_controls: impl Bundle) {
    commands.spawn((
        Camera3d::default(),
        Transform::from_translation(CAMERA_POSITION).looking_at(CAMERA_TARGET, Vec3::Y),
        NoN2Publish,
        camera_controls,
    ));
    commands.spawn((
        DirectionalLight {
            illuminance: 12_000.0,
            ..Default::default()
        },
        Transform::from_xyz(3.0, 5.0, 4.0).looking_at(Vec3::ZERO, Vec3::Y),
        NoN2Publish,
    ));
    commands.spawn((
        DirectionalLight {
            illuminance: 3_000.0,
            ..Default::default()
        },
        Transform::from_xyz(-4.0, 2.0, -1.0).looking_at(Vec3::ZERO, Vec3::Y),
        NoN2Publish,
    ));
}
