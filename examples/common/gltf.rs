use std::{fs, io, path::PathBuf};

use bevy::{
    asset::{AssetPath, LoadState, RecursiveDependencyLoadState, io::AssetSourceBuilder},
    gltf::{Gltf, GltfLoaderSettings},
    prelude::*,
};

#[derive(Resource)]
struct GltfFiles(Vec<AssetPath<'static>>);

/// Register file sources before installing AssetPlugin. Paths within the glTF
/// resolve relative to the file, including external textures and buffers.
pub fn register_files(app: &mut App, files: Vec<PathBuf>) -> io::Result<()> {
    let mut paths = Vec::with_capacity(files.len());
    for (index, input) in files.into_iter().enumerate() {
        let path = fs::canonicalize(&input).map_err(|error| {
            io::Error::new(error.kind(), format!("{}: {error}", input.display()))
        })?;
        if !path.is_file()
            || !matches!(
                path.extension().and_then(|extension| extension.to_str()),
                Some("gltf" | "glb")
            )
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("expected a .gltf or .glb file at {}", input.display()),
            ));
        }
        let directory = path.parent().and_then(|dir| dir.to_str()).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid asset directory for {}", input.display()),
            )
        })?;
        let source = format!("gltf_{index}");
        app.register_asset_source(
            source.clone(),
            AssetSourceBuilder::platform_default(directory, None),
        );
        let filename = path.file_name().expect("validated file path");
        paths.push(AssetPath::from_path_buf(PathBuf::from(filename)).with_source(source));
    }
    app.insert_resource(GltfFiles(paths))
        .add_systems(Startup, load_files)
        .add_systems(Update, spawn_loaded_scenes);
    Ok(())
}

#[derive(Component)]
struct PendingGltf(Handle<Gltf>);

fn load_files(mut commands: Commands, files: Res<GltfFiles>, assets: Res<AssetServer>) {
    for path in &files.0 {
        let handle = assets
            .load_builder()
            .with_settings(|settings: &mut GltfLoaderSettings| {
                settings.load_cameras = false;
                settings.load_lights = false;
            })
            .load(path.clone());
        commands.spawn((
            Name::new(path.path().to_string_lossy().into_owned()),
            PendingGltf(handle),
        ));
    }
}

fn spawn_loaded_scenes(
    mut commands: Commands,
    pending: Query<(Entity, &Name, &PendingGltf)>,
    assets: Res<AssetServer>,
    gltfs: Res<Assets<Gltf>>,
) {
    for (entity, name, PendingGltf(handle)) in &pending {
        if let Some(LoadState::Failed(error)) = assets.get_load_state(handle.id()) {
            bevy::log::error!("Could not load {name}: {error}");
            commands.entity(entity).despawn();
            continue;
        }
        if let Some(RecursiveDependencyLoadState::Failed(error)) =
            assets.get_recursive_dependency_load_state(handle.id())
        {
            bevy::log::error!("Could not load dependencies for {name}: {error}");
            commands.entity(entity).despawn();
            continue;
        }
        if !assets.is_loaded_with_dependencies(handle.id()) {
            continue;
        }
        let Some(gltf) = gltfs.get(handle) else {
            continue;
        };
        let mut root = commands.entity(entity);
        if let Some(scene) = gltf.default_scene.as_ref().or_else(|| gltf.scenes.first()) {
            root.insert(WorldAssetRoot(scene.clone()))
                .remove::<PendingGltf>();
        } else {
            bevy::log::error!("No scene found in {name}");
            root.despawn();
        }
    }
}
