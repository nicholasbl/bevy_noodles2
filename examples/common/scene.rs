use bevy::{
    prelude::*,
    shape::{Cone, Cuboid, Sphere},
};

pub fn spawn_axis_scene(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
) {
    for (name, mesh, color, translation) in [
        (
            "Red sphere",
            Sphere::new(0.3).mesh().uv(24, 16),
            Color::srgb(1.0, 0.0, 0.0),
            Vec3::X,
        ),
        (
            "Green cube",
            Mesh::from(Cuboid::from_size(Vec3::splat(0.5))),
            Color::srgb(0.0, 1.0, 0.0),
            Vec3::Y,
        ),
        (
            "Blue cone",
            Mesh::from(Cone {
                radius: 0.28,
                height: 0.65,
            }),
            Color::srgb(0.0, 0.0, 1.0),
            Vec3::Z,
        ),
    ] {
        commands.spawn((
            Name::new(name),
            Mesh3d(meshes.add(mesh)),
            MeshMaterial3d(materials.add(StandardMaterial {
                base_color: color,
                perceptual_roughness: 0.7,
                ..Default::default()
            })),
            Transform::from_translation(translation),
        ));
    }
}
