mod camera;
mod controls;
mod ibl;
mod manipulate;
mod overlays;
mod panels;
mod rpc;

use bevy::{
    camera::{CameraOutputMode, visibility::RenderLayers},
    diagnostic::FrameTimeDiagnosticsPlugin,
    prelude::*,
    render::render_resource::BlendState,
};
use bevy_egui::{EguiGlobalSettings, EguiPrimaryContextPass, PrimaryEguiContext};
use bevy_noodles2::prelude::*;

pub const BACKGROUND: Color = Color::BLACK;

pub struct Viewer;
impl Plugin for Viewer {
    fn build(&self, app: &mut App) {
        app.add_plugins(FrameTimeDiagnosticsPlugin::default())
            .init_resource::<View>()
            .init_resource::<overlays::Lighting>()
            .init_resource::<ibl::Workshop>()
            .init_resource::<rpc::Calls>()
            .init_resource::<camera::Orbit>()
            .add_systems(Startup, setup)
            .add_systems(EguiPrimaryContextPass, panels::draw)
            .add_systems(
                Update,
                (camera::navigate, overlays::apply_lighting, ibl::update),
            );
    }
}

#[derive(Resource, Default)]
struct View {
    selected: Option<Entity>,
    fit: bool,
    focus: bool,
    reset: bool,
    manual: bool,
    keyboard_busy: bool,
    pointer_busy: bool,
}

fn setup(mut commands: Commands, mut settings: ResMut<EguiGlobalSettings>) {
    settings.auto_create_primary_context = false;
    commands.spawn((Camera3d::default(), NoN2Publish));
    commands.spawn((
        PrimaryEguiContext,
        Camera2d,
        RenderLayers::none(),
        NoN2Publish,
        Camera {
            order: 1,
            output_mode: CameraOutputMode::Write {
                blend_state: Some(BlendState::ALPHA_BLENDING),
                clear_color: ClearColorConfig::None,
            },
            clear_color: ClearColorConfig::Custom(Color::NONE),
            ..default()
        },
    ));
    for (key, position, illuminance) in [
        (true, Vec3::new(3., 5., 4.), 12000.),
        (false, Vec3::new(-4., 2., -1.), 3000.),
    ] {
        commands.spawn((
            overlays::StudioLight {
                key,
                position,
                illuminance,
            },
            DirectionalLight {
                illuminance,
                ..default()
            },
            Transform::from_translation(position).looking_at(Vec3::ZERO, Vec3::Y),
            NoN2Publish,
        ));
    }
}

#[derive(Component)]
struct Demo;

pub fn demo(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
) {
    let mesh = meshes.add(Cuboid::default());
    for (arm, color) in [Color::srgb(1., 0.78, 0.29), Color::srgb(0.86, 0.49, 0.10)]
        .into_iter()
        .enumerate()
    {
        let instances = (0..500_000)
            .map(|i| {
                let t = i as f32 / 500_000.;
                let angle = t * 12. + arm as f32 * std::f32::consts::PI;
                let (s, c) = angle.sin_cos();
                let (u, v) = (i as f32 * 2.399963).sin_cos();
                let radius = 1. + 8. * t + u * 0.45;
                let point = Vec3::new(c * radius, (angle * 2.).sin() + v * 0.45, s * radius);
                pack_instance(
                    point,
                    Quat::IDENTITY,
                    Vec3::splat(0.012),
                    Vec2::ZERO,
                    Vec2::ONE,
                )
            })
            .collect();
        commands.spawn((
            Demo,
            Name::new(format!("Spiral {}", arm + 1)),
            Mesh3d(mesh.clone()),
            InstanceMaterial3d(materials.add(color)),
            InstanceList::new(instances),
            Transform::default(),
            NoN2Publish,
        ));
    }
}

#[cfg(test)]
mod interactions;
