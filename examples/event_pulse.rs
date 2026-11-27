//! Start with `cargo run --example event_pulse`, then launch a second
//! instance with `cargo run --example event_pulse -- --join`.
//! Press Space in either window to flash the indicator on both peers.

#[path = "common/transport.rs"]
mod transport;

use bevy::prelude::*;
use bevy_noodles2::prelude::*;

const ADDRESS: &str = "127.0.0.1:7100";
const REGISTRY: &str = "Pulse demo";
const PULSE: u16 = 0;

#[derive(Resource, Default)]
struct Flash {
    source: u32,
    remaining: f32,
}

#[derive(Component)]
struct Indicator;

fn main() -> Result<(), &'static str> {
    let (role, transport, title) = match std::env::args().nth(1).as_deref() {
        None => (
            N2SessionRole::Bookkeeper,
            transport::host_transport(ADDRESS),
            "NOODLES2 pulse host",
        ),
        Some("--join") => (
            N2SessionRole::Join {
                parent: N2ParentEndpoint::Tcp {
                    address: ADDRESS.into(),
                },
            },
            N2TransportPlugin::default(),
            "NOODLES2 pulse client",
        ),
        _ => return Err("usage: cargo run --example event_pulse -- [--join]"),
    };
    App::new()
        .insert_resource(role)
        .init_resource::<Flash>()
        .add_plugins(DefaultPlugins.set(WindowPlugin {
            primary_window: Some(Window {
                title: title.into(),
                ..Default::default()
            }),
            ..Default::default()
        }))
        .add_plugins((N2Plugin, transport))
        .add_systems(Startup, setup)
        .add_systems(
            Update,
            (observe_registry, emit_on_space, animate_indicator).chain(),
        )
        .run();
    Ok(())
}

fn setup(mut commands: Commands, role: Res<N2SessionRole>) {
    commands.spawn((Camera2d, NoN2Publish));
    commands.spawn((
        Indicator,
        Text::new("Press Space to send a pulse"),
        TextFont {
            font_size: FontSize::Px(32.0),
            ..Default::default()
        },
        TextColor(Color::WHITE),
        Node {
            position_type: PositionType::Absolute,
            left: Val::Px(24.0),
            top: Val::Px(24.0),
            ..Default::default()
        },
        NoN2Publish,
    ));
    if *role == N2SessionRole::Bookkeeper {
        commands.spawn((
            Name::new(REGISTRY),
            N2EventRegistry::new([N2EventDefinition::new(PULSE, "Pulse")]),
        ));
    }
}

fn observe_registry(
    mut commands: Commands,
    registries: Query<(Entity, &Name), Added<N2EventRegistry>>,
) {
    for (entity, name) in &registries {
        if name.as_str() == REGISTRY {
            commands
                .entity(entity)
                .observe(|event: On<N2Event>, mut flash: ResMut<Flash>| {
                    if event.definition == PULSE {
                        flash.source = event.source;
                        flash.remaining = 0.6;
                    }
                });
        }
    }
}

fn emit_on_space(
    keys: Res<ButtonInput<KeyCode>>,
    registries: Query<(Entity, &Name), With<N2EventRegistry>>,
    mut events: N2EventWriter,
) {
    if keys.just_pressed(KeyCode::Space) {
        if let Some((registry, _)) = registries
            .iter()
            .find(|(_, name)| name.as_str() == REGISTRY)
        {
            if let Err(error) = events.emit(registry, PULSE, Vec::new()) {
                bevy::log::warn!("{error}");
            }
        }
    }
}

fn animate_indicator(
    time: Res<Time>,
    mut flash: ResMut<Flash>,
    indicator: Single<(&mut Text, &mut TextColor), With<Indicator>>,
) {
    let (mut text, mut color) = indicator.into_inner();
    if flash.remaining > 0.0 {
        **text = format!("Pulse from node {}", flash.source);
        color.0 = Color::srgb(1.0, 0.8, 0.15);
        flash.remaining -= time.delta_secs();
    } else {
        **text = "Press Space to send a pulse".into();
        color.0 = Color::WHITE;
    }
}
