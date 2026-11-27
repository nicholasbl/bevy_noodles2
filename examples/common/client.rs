#[path = "view.rs"]
mod view;

use bevy::{
    camera_controller::pan_orbit_camera::{
        SyncCameraPosition, controller::MinimalPanOrbitCameraPlugin, prelude::PanOrbitCamera,
    },
    input::{
        InputSystems,
        mouse::{AccumulatedMouseMotion, AccumulatedMouseScroll, MouseScrollUnit},
    },
    prelude::*,
    window::PrimaryWindow,
};
use bevy_noodles2::prelude::*;
use url::Host;

use super::network_args::TCP_PORT;

pub fn run(mut app: App, title: &str, host: &Host<String>) {
    app.insert_resource(N2SessionRole::Join {
        parent: N2ParentEndpoint::Tcp {
            address: format!("{host}:{TCP_PORT}"),
        },
    })
    .add_plugins(DefaultPlugins.set(WindowPlugin {
        primary_window: Some(Window {
            title: title.into(),
            ..Default::default()
        }),
        ..Default::default()
    }))
    .add_plugins((
        N2Plugin,
        N2TransportPlugin::default(),
        MinimalPanOrbitCameraPlugin,
    ))
    .add_systems(Startup, setup_view)
    .add_systems(
        PreUpdate,
        navigate.after(InputSystems).before(SyncCameraPosition),
    )
    .run();
}

fn setup_view(mut commands: Commands) {
    let distance = view::CAMERA_POSITION.distance(view::CAMERA_TARGET);
    let controls = PanOrbitCamera::default().with_initial_anchor_depth(f64::from(distance));
    view::spawn_view(&mut commands, controls);
}

fn navigate(
    window: Single<&Window, With<PrimaryWindow>>,
    mut camera: Single<&mut PanOrbitCamera>,
    buttons: Res<ButtonInput<MouseButton>>,
    motion: Res<AccumulatedMouseMotion>,
    scroll: Res<AccumulatedMouseScroll>,
    mut drag: Local<Option<MouseButton>>,
) {
    if !window.focused || window.cursor_position().is_none() {
        *drag = None;
        camera.end_move();
        return;
    }

    let pressed = [MouseButton::Right, MouseButton::Middle]
        .into_iter()
        .find(|&button| buttons.pressed(button));
    if pressed != *drag {
        *drag = pressed;
        match pressed {
            Some(MouseButton::Right) => camera.start_orbit(None),
            Some(MouseButton::Middle) => camera.start_pan(None),
            _ => camera.end_move(),
        }
    }

    let zoom = scroll.delta.y
        * match scroll.unit {
            MouseScrollUnit::Line => 150.0,
            MouseScrollUnit::Pixel => 1.0,
        };
    if drag.is_some() {
        camera.send_screenspace_input(motion.delta);
    } else if zoom != 0.0 && !camera.current_motion.is_zooming_only() {
        camera.start_zoom(None);
    } else if zoom == 0.0
        && camera.current_motion.is_zooming_only()
        && camera.motion_inputs().is_some_and(|inputs| {
            inputs.zoom_velocity_abs(camera.smoothing.zoom.mul_f32(2.0)) == 0.0
        })
    {
        camera.end_move();
    }
    camera.send_zoom_input(zoom);
}
