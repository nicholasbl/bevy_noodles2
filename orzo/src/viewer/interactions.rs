//! Exercise the inspector against the same publishers used by the desktop examples.
#![allow(dead_code)]
#[path = "../../../examples/common/global_spacing.rs"]
#[allow(clippy::type_complexity, clippy::collapsible_if)]
mod global_spacing;
#[path = "../../../examples/common/interaction_demo.rs"]
mod interaction_demo;
#[path = "../../../examples/common/proposal_authority.rs"]
mod proposal_authority;
#[path = "../../../examples/common/rpc_recolor.rs"]
mod rpc_recolor;
#[path = "../../../tests/support/mod.rs"]
mod support;
#[path = "../../../examples/common/transform_proposal.rs"]
#[allow(clippy::too_many_arguments)]
mod transform_proposal;

use super::{controls::Controls, rpc::Calls};
use bevy::prelude::*;
use bevy_egui::egui::{self, Pos2};
use bevy_noodles2::prelude::*;

#[derive(Resource, Default)]
struct Inspector {
    context: egui::Context,
    input: egui::RawInput,
    labels: Vec<(String, Pos2)>,
    selected: Option<Entity>,
}

fn frame(mut inspector: ResMut<Inspector>, mut controls: Controls, ids: Res<N2Entities>) {
    if inspector.is_added() {
        crate::theme::install(&inspector.context);
    }
    let input = std::mem::take(&mut inspector.input);
    let selected = inspector.selected;
    let mut output = inspector.context.run_ui(input, |ui| {
        controls.manipulation.refresh(selected);
        controls.manipulation.editor(ui);
        controls.show(ui, &ids, selected);
    });
    output.textures_delta.clear();
    inspector.labels = output
        .shapes
        .iter()
        .filter_map(|shape| {
            if let egui::Shape::Text(t) = &shape.shape {
                Some((t.galley.text().to_owned(), t.pos + t.galley.size() * 0.5))
            } else {
                None
            }
        })
        .collect();
}

fn peers(configure: fn(&mut App)) -> (App, App) {
    let address = support::free_address();
    let mut host = support::app(
        N2SessionRole::Bookkeeper,
        N2TransportPlugin::default().with_tcp(address.clone(), "127.0.0.1:0"),
    );
    host.init_resource::<ButtonInput<KeyCode>>();
    interaction_demo::install(&mut host);
    configure(&mut host);
    host.update();
    let mut client = support::app(
        N2SessionRole::Join {
            parent: N2ParentEndpoint::Tcp { address },
        },
        N2TransportPlugin::default(),
    );
    client
        .add_plugins(N2InteractionPlugin)
        .init_resource::<Inspector>()
        .init_resource::<Calls>()
        .add_systems(Update, frame);
    support::drive_pair_until(&mut host, &mut client, |_, app| {
        app.world().resource::<N2SessionStatus>().phase == N2SessionPhase::Live
    });
    client.update();
    (host, client)
}

fn find(app: &App, text: &str) -> Pos2 {
    let labels = &app.world().resource::<Inspector>().labels;
    labels
        .iter()
        .find(|(s, _)| s.starts_with(text))
        .unwrap_or_else(|| panic!("Missing {text} in {labels:?}"))
        .1
}

fn press(app: &mut App, at: Pos2, delta: egui::Vec2) {
    use egui::Event::*;
    let button = |pressed| PointerButton {
        pos: if pressed { at } else { at + delta },
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: default(),
    };
    for event in [
        PointerMoved(at),
        button(true),
        PointerMoved(at + delta),
        button(false),
    ] {
        app.world_mut()
            .resource_mut::<Inspector>()
            .input
            .events
            .push(event);
        app.update();
    }
}

#[test]
fn recolor_button() {
    let (mut host, mut client) = peers(rpc_recolor::install);
    let at = find(&client, "Recolor");
    press(&mut client, at, egui::Vec2::ZERO);
    support::drive_pair_until(&mut host, &mut client, |_, app| {
        app.world()
            .resource::<Calls>()
            .message
            .starts_with("Completed")
    });
}

fn named(app: &mut App, name: &str) -> Entity {
    app.world_mut()
        .query::<(Entity, &Name)>()
        .iter(app.world())
        .find(|(_, n)| n.as_str() == name)
        .unwrap()
        .0
}

#[test]
fn parameter_slider() {
    let (mut host, mut client) = peers(global_spacing::install);
    let e = named(&mut client, global_spacing::SPACING);
    let at = find(&client, "Scene spacing");
    press(&mut client, egui::pos2(85., at.y + 21.), egui::Vec2::ZERO);
    support::drive_pair_until(&mut host, &mut client, |_, app| {
        global_spacing::spacing_value(&app.world().get::<N2ParamState>(e).unwrap().0).unwrap() > 1.
    });
    client.update();
    assert!(
        client
            .world_mut()
            .query::<&N2ParameterValueProposal>()
            .iter(client.world())
            .next()
            .is_none()
    );
}

#[test]
fn parent_local_transform() {
    let (mut host, mut client) = peers(transform_proposal::install);
    let e = named(&mut client, "Green cube");
    let parent = client.world().get::<ChildOf>(e).unwrap().parent();
    assert!(client.world().get::<InheritedVisibility>(parent).is_some());
    client.world_mut().resource_mut::<Inspector>().selected = Some(e);
    client.update();
    let initial = *client.world().get::<Transform>(e).unwrap();
    let x = find(&client, "X ");
    press(&mut client, x, egui::vec2(200., 0.));
    let before = *client.world().get::<Transform>(e).unwrap();
    assert_eq!(initial, before);
    assert!(
        client
            .world_mut()
            .query::<&N2TransformProposal>()
            .iter(client.world())
            .next()
            .is_none()
    );
    let apply = find(&client, "Apply");
    press(&mut client, apply, egui::Vec2::ZERO);
    support::drive_pair_until(&mut host, &mut client, |_, app| {
        app.world().get::<Transform>(e).unwrap().translation.x == transform_proposal::LIMIT
    });
    assert_eq!(
        client.world().get::<Transform>(e).unwrap().translation.y,
        before.translation.y
    );
}

#[test]
#[ignore = "requires FOSCATINI_DIR with a Python virtual environment"]
fn foscatini_pipeline() {
    use std::{
        io::{BufRead, BufReader},
        process::{Child, Command, Stdio},
        time::Duration,
    };
    struct Publisher(Child);
    impl Drop for Publisher {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let dir = std::path::PathBuf::from(
        std::env::var_os("FOSCATINI_DIR").expect("set FOSCATINI_DIR to the Foscatini checkout"),
    )
    .canonicalize()
    .unwrap();
    let address = support::free_address();
    let mut publisher = Publisher(
        Command::new(dir.join(".venv/bin/python"))
            .current_dir(&dir)
            .args(["-Bu", "examples/pipeline.py", &format!("tcp://{address}")])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut ready = String::new();
    BufReader::new(publisher.0.stdout.take().unwrap())
        .read_line(&mut ready)
        .unwrap();
    assert!(ready.contains("Sphere published"), "{ready}");
    let mut client = support::app(
        N2SessionRole::Join {
            parent: N2ParentEndpoint::Tcp { address },
        },
        N2TransportPlugin::default(),
    );
    client
        .add_plugins(N2InteractionPlugin)
        .init_resource::<Inspector>()
        .init_resource::<Calls>()
        .add_systems(Update, frame);

    let tick = |client: &mut App| {
        std::thread::sleep(Duration::from_millis(6));
        client.update();
        let status = client.world().resource::<N2SessionStatus>();
        let net = client.world().resource::<N2TransportStatus>();

        assert_ne!(
            status.phase,
            N2SessionPhase::Disconnected,
            "{:?}",
            net.last_error
        );
    };
    for _ in 0..400 {
        tick(&mut client);
        if client.world().resource::<N2SessionStatus>().phase == N2SessionPhase::Live {
            break;
        }
    }
    let e = named(&mut client, "Sphere");
    client.world_mut().resource_mut::<Inspector>().selected = Some(e);
    for _ in 0..12 {
        tick(&mut client);
    }
    let parameter = |client: &mut App, label: &str| {
        client
            .world_mut()
            .query::<(Entity, &N2Parameter)>()
            .iter(client.world())
            .find(|(_, p)| p.0.label.0 == label.as_bytes())
            .unwrap()
            .0
    };
    let radius = parameter(&mut client, "Radius");
    let read_radius = |client: &App| {
        global_spacing::spacing_value(&client.world().get::<N2ParamState>(radius).unwrap().0)
            .unwrap()
    };
    assert_eq!(
        read_radius(&client),
        0.5,
        "opening the inspector changed the sphere"
    );
    for x in [85., 35., 64.] {
        let before = read_radius(&client);
        let at = find(&client, "Radius");
        press(&mut client, egui::pos2(x, at.y + 21.), egui::Vec2::ZERO);
        for _ in 0..200 {
            tick(&mut client);
            if read_radius(&client) != before {
                break;
            }
        }
        assert_ne!(read_radius(&client), before);
        tick(&mut client);
        assert!(
            client
                .world_mut()
                .query::<&N2ParameterValueProposal>()
                .iter(client.world())
                .next()
                .is_none()
        );
    }
    for (label, button) in [
        ("Colormap", "plasma"),
        ("Visible", "Enabled"),
        ("Visible", "Enabled"),
    ] {
        let target = parameter(&mut client, label);
        let before = client.world().get::<N2ParamState>(target).unwrap().clone();
        let at = find(&client, button);
        press(&mut client, at, egui::Vec2::ZERO);
        for _ in 0..200 {
            tick(&mut client);
            if client.world().get::<N2ParamState>(target) != Some(&before) {
                break;
            }
        }
        assert_ne!(client.world().get::<N2ParamState>(target), Some(&before));
    }
    let add = find(&client, "Add clip");
    press(&mut client, add, egui::Vec2::ZERO);
    for _ in 0..90 {
        tick(&mut client);
    }
    find(&client, "Clip 1");
}
