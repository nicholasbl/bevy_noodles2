//! Local environment lighting for the viewer camera. Keep the background independent.
use super::overlays::Lighting;
use bevy::{asset::LoadState, image::ImageLoaderSettings, prelude::*};
use bevy_egui::egui;

const DIFFUSE: &str = "ibl/workshop_diffuse.ktx2";
const SPECULAR: &str = "ibl/workshop_specular.ktx2";

#[derive(Clone, PartialEq)]
pub(super) struct Settings {
    enabled: bool,
    intensity: f32,
    rotation: f32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: false,
            intensity: 2500.,
            rotation: 0.,
        }
    }
}

#[derive(Default, Resource)]
pub(super) enum Workshop {
    #[default]
    Off,
    Loading {
        diffuse: Handle<Image>,
        specular: Handle<Image>,
    },
    Active {
        previous: Option<EnvironmentMapLight>,
    },
    Failed(String),
}

impl Workshop {
    pub fn controls(&self, ui: &mut egui::Ui, settings: &mut Settings) {
        ui.checkbox(&mut settings.enabled, "Workshop IBL")
            .on_hover_text("Use the Workshop cubemaps for indirect light and reflections.");
        if !settings.enabled {
            return;
        }
        match self {
            Self::Off | Self::Loading { .. } => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Loading cubemaps…");
                });
            }
            Self::Failed(error) => {
                ui.colored_label(egui::Color32::LIGHT_RED, error);
                return;
            }
            Self::Active { .. } => {}
        }
        ui.add(egui::Slider::new(&mut settings.intensity, 0.0..=10000.).text("Intensity"));
        ui.add(
            egui::Slider::new(&mut settings.rotation, -180.0..=180.)
                .text("Rotation")
                .suffix("°"),
        );
    }
}

pub(super) fn update(
    mut commands: Commands,
    settings: Res<Lighting>,
    mut workshop: ResMut<Workshop>,
    server: Res<AssetServer>,
    camera: Single<(Entity, Option<&mut EnvironmentMapLight>), With<Camera3d>>,
) {
    let (entity, environment) = camera.into_inner();
    let config = &settings.ibl;
    if !config.enabled {
        if matches!(*workshop, Workshop::Off) {
            return;
        }
        // Drop pending handles on cancellation and restore the original light
        // only if the Workshop maps actually replaced it.
        if let Workshop::Active { previous } = std::mem::take(&mut *workshop) {
            if let Some(old) = previous {
                commands.entity(entity).insert(old);
            } else {
                commands.entity(entity).remove::<EnvironmentMapLight>();
            }
        }
        return;
    }
    let rotation = Quat::from_rotation_y(config.rotation.to_radians());
    match &*workshop {
        Workshop::Off => {
            let load = |path: &'static str| {
                server
                    .load_builder()
                    .with_settings(|s: &mut ImageLoaderSettings| s.is_srgb = false)
                    .load(path)
            };
            *workshop = Workshop::Loading {
                diffuse: load(DIFFUSE),
                specular: load(SPECULAR),
            };
        }
        Workshop::Loading { diffuse, specular } => {
            for (path, map) in [(DIFFUSE, diffuse.id()), (SPECULAR, specular.id())] {
                match server.load_state(map) {
                    LoadState::Loaded => {}
                    LoadState::Failed(error) => {
                        warn!("Could not load {path}: {error}");
                        *workshop = Workshop::Failed(format!(
                            "Could not load {path}. Check the assets folder and toggle IBL to retry."
                        ));
                        return;
                    }
                    _ => return,
                }
            }
            let previous = environment.as_deref().cloned();
            commands.entity(entity).insert(EnvironmentMapLight {
                diffuse_map: diffuse.clone(),
                specular_map: specular.clone(),
                intensity: config.intensity,
                rotation,
                ..default()
            });
            *workshop = Workshop::Active { previous };
        }
        Workshop::Active { .. } => {
            if settings.is_changed()
                && let Some(mut map) = environment
            {
                map.intensity = config.intensity;
                map.rotation = rotation;
            }
        }
        Workshop::Failed(_) => {}
    }
}

#[test]
fn workshop_loads_both_cubemaps_and_restores_camera() {
    use bevy::{
        image::{CompressedImageFormats, ImageLoader},
        render::render_resource::TextureViewDimension,
    };
    use std::time::{Duration, Instant};
    let mut app = App::new();
    app.add_plugins((MinimalPlugins, crate::asset_plugin()))
        .init_asset::<Image>()
        .register_asset_loader(ImageLoader::new(CompressedImageFormats::NONE))
        .init_resource::<Lighting>()
        .init_resource::<Workshop>()
        .add_systems(Update, update);
    let camera = app
        .world_mut()
        .spawn((
            Camera3d::default(),
            EnvironmentMapLight {
                intensity: 77.,
                ..default()
            },
        ))
        .id();
    app.update();
    assert!(matches!(app.world().resource::<Workshop>(), Workshop::Off));
    app.world_mut().resource_mut::<Lighting>().ibl.enabled = true;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        app.update();
        match app.world().resource::<Workshop>() {
            Workshop::Active { .. } => break,
            Workshop::Failed(error) => panic!("{error}"),
            _ => assert!(Instant::now() < deadline, "timed out loading Workshop"),
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let env = app.world().get::<EnvironmentMapLight>(camera).unwrap();
    let assets = app.world().resource::<Assets<Image>>();
    for (handle, levels) in [(&env.diffuse_map, 1), (&env.specular_map, 10)] {
        let image = assets.get(handle).unwrap();
        assert_eq!(image.texture_descriptor.mip_level_count, levels);
        assert_eq!(
            image.texture_view_descriptor.as_ref().unwrap().dimension,
            Some(TextureViewDimension::Cube)
        );
    }
    let mut settings = app.world_mut().resource_mut::<Lighting>();
    settings.ibl.rotation = 90.;
    settings.ibl.intensity = 1000.;
    app.update();
    let env = app.world().get::<EnvironmentMapLight>(camera).unwrap();
    assert_eq!(env.intensity, 1000.);
    assert!((env.rotation * Vec3::Z).abs_diff_eq(Vec3::X, 0.0001));
    app.world_mut().resource_mut::<Lighting>().ibl.enabled = false;
    app.update();
    assert_eq!(
        app.world()
            .get::<EnvironmentMapLight>(camera)
            .unwrap()
            .intensity,
        77.
    );
}
