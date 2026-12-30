mod launcher;
mod theme;
mod viewer;

use bevy::prelude::*;
use bevy_egui::{EguiPlugin, EguiPrimaryContextPass, egui};
use bevy_noodles2::prelude::*;

const ACCENT: egui::Color32 = egui::Color32::from_rgb(245, 196, 85);

fn main() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    let target = args.next();
    if target.as_deref() == Some("--font-licenses") {
        for (name, license) in [
            ("Inter", include_str!("../fonts/Inter-LICENSE")),
            ("Fira Mono", include_str!("../fonts/FiraMono-LICENSE")),
            (
                "Font Awesome Free Solid",
                include_str!("../fonts/fa_solid_7.LICENSE.txt"),
            ),
        ] {
            println!("{name}\n{license}");
        }
        return Ok(());
    }
    if matches!(target.as_deref(), Some("-h" | "--help")) {
        println!("orzo [HOST:PORT | ws://HOST:PORT/main | --demo | --font-licenses]");
        return Ok(());
    }
    if args.next().is_some() {
        return Err("Expected one address or --demo".into());
    }
    let mut app = App::new();
    let mut window = Window {
        title: "Orzo".into(),
        ..default()
    };
    if let Some(target) = target.as_deref() {
        window.title = format!("Orzo  /  {target}");
        if target == "--demo" {
            app.add_systems(Startup, viewer::demo);
        } else {
            app.insert_resource(N2SessionRole::Join {
                parent: launcher::endpoint(target)?,
            });
        }
        app.insert_resource(N2PeerIdentity {
            name: "Orzo".into(),
            ..default()
        })
        .insert_resource(N2CodeSettings { enabled: false });
    } else {
        window.resolution = (560, 600).into();
    }
    app.insert_resource(ClearColor(viewer::BACKGROUND))
        .add_plugins(DefaultPlugins.set(asset_plugin()).set(WindowPlugin {
            primary_window: Some(window),
            ..default()
        }))
        .add_plugins(EguiPlugin::default())
        .add_systems(
            PreUpdate,
            theme::initialize
                .after(bevy_egui::EguiPreUpdateSet::InitContexts)
                .before(bevy_egui::EguiPreUpdateSet::BeginPass),
        );
    if target.is_some() {
        app.add_plugins((
            N2Plugin,
            N2InteractionPlugin,
            N2TransportPlugin::default(),
            viewer::Viewer,
        ));
    } else {
        app.init_resource::<launcher::Launcher>()
            .add_systems(Startup, |mut commands: Commands| {
                commands.spawn(Camera2d);
            })
            .add_systems(EguiPrimaryContextPass, launcher::panel);
    }
    app.run();
    Ok(())
}

// Cargo sets the asset root for `cargo run`. A directly launched development
// binary lives under target/, so fall back to the package's own assets.
fn asset_plugin() -> AssetPlugin {
    let mut assets = AssetPlugin::default();
    let root = bevy::asset::io::file::FileAssetReader::get_base_path();
    if std::env::var_os("BEVY_ASSET_ROOT").is_none()
        && !root.join(&assets.file_path).join("ibl").is_dir()
    {
        assets.file_path = concat!(env!("CARGO_MANIFEST_DIR"), "/assets").into();
    }
    assets
}
