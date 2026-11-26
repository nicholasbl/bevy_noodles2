use bevy::prelude::*;
use bevy_noodles2::prelude::NoN2Publish;

pub const MAIN: &str = "127.0.0.1:7100";

pub fn spawn_view(mut commands: Commands) {
    commands.spawn((
        Camera3d::default(),
        Transform::from_xyz(3.0, 2.5, 4.0).looking_at(Vec3::splat(1.0 / 3.0), Vec3::Y),
        NoN2Publish,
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
