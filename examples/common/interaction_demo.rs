#[path = "scene.rs"]
mod scene;
#[path = "transport.rs"]
mod transport;
#[path = "view.rs"]
mod view;

use bevy::prelude::*;
use bevy_noodles2::prelude::*;

#[derive(Resource, Default)]
pub struct DemoStatus(pub String);

pub fn install(app: &mut App) {
    app.init_resource::<DemoStatus>()
        .add_systems(Startup, scene::spawn_axis_scene.run_if(is_host));
}

pub fn is_host(role: Res<N2SessionRole>) -> bool {
    *role == N2SessionRole::Bookkeeper
}

pub fn is_client(role: Res<N2SessionRole>) -> bool {
    matches!(*role, N2SessionRole::Join { .. })
}

pub fn run(
    title: &str,
    instructions: &'static str,
    configure: fn(&mut App),
) -> Result<(), &'static str> {
    let (role, transport) = match std::env::args().nth(1).as_deref() {
        None => (
            N2SessionRole::Bookkeeper,
            transport::host_transport(view::MAIN),
        ),
        Some("--join") => (
            N2SessionRole::Join {
                parent: N2ParentEndpoint::Tcp {
                    address: view::MAIN.into(),
                },
            },
            N2TransportPlugin::default(),
        ),
        _ => return Err("start without arguments to host, or pass --join"),
    };
    let title = format!(
        "{title} ({})",
        if role == N2SessionRole::Bookkeeper {
            "host"
        } else {
            "client"
        }
    );
    let mut app = App::new();
    app.insert_resource(role)
        .add_plugins(DefaultPlugins.set(WindowPlugin {
            primary_window: Some(Window {
                title,
                ..Default::default()
            }),
            ..Default::default()
        }))
        .add_plugins((N2Plugin, transport))
        .add_systems(Startup, move |mut commands: Commands| {
            view::spawn_view(&mut commands, ());
            commands.spawn((
                DemoHud,
                Text::new(instructions),
                TextFont {
                    font_size: FontSize::Px(22.0),
                    ..Default::default()
                },
                Node {
                    position_type: PositionType::Absolute,
                    left: Val::Px(20.0),
                    top: Val::Px(20.0),
                    ..Default::default()
                },
                NoN2Publish,
            ));
        })
        .add_systems(
            Update,
            move |status: Res<DemoStatus>, mut hud: Single<&mut Text, With<DemoHud>>| {
                if status.is_changed() {
                    ***hud = if status.0.is_empty() {
                        instructions.into()
                    } else {
                        format!("{instructions}\n{}", status.0)
                    };
                }
            },
        );
    install(&mut app);
    configure(&mut app);
    app.run();
    Ok(())
}

#[derive(Component)]
struct DemoHud;
