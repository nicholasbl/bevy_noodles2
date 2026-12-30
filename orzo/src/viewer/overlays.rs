use super::View;
use crate::{
    ACCENT, launcher,
    theme::{self, fa, icon},
};
use bevy::{
    diagnostic::{DiagnosticsStore, FrameTimeDiagnosticsPlugin},
    ecs::system::SystemParam,
    prelude::*,
};
use bevy_egui::egui::{self, Align2, Color32, RectAlign};
use bevy_noodles2::prelude::*;

#[derive(Component)]
pub(super) struct StudioLight {
    pub key: bool,
    pub position: Vec3,
    pub illuminance: f32,
}

#[derive(Resource, PartialEq, Clone)]
pub(super) struct Lighting {
    key: f32,
    fill: f32,
    azimuth: f32,
    warm: bool,
    pub(super) ibl: super::ibl::Settings,
}

impl Default for Lighting {
    fn default() -> Self {
        Self {
            key: 1.,
            fill: 1.,
            azimuth: 0.,
            warm: false,
            ibl: default(),
        }
    }
}

pub(super) fn apply_lighting(
    settings: Res<Lighting>,
    mut lights: Query<(&StudioLight, &mut DirectionalLight, &mut Transform)>,
) {
    if !settings.is_changed() {
        return;
    }
    for (base, mut light, mut transform) in &mut lights {
        let key = base.key;
        light.illuminance = base.illuminance * if key { settings.key } else { settings.fill };
        light.color = if settings.warm && key {
            Color::srgb(1., 0.85, 0.68)
        } else {
            Color::WHITE
        };
        let position = Quat::from_rotation_y(settings.azimuth.to_radians()) * base.position;
        *transform = Transform::from_translation(position).looking_at(Vec3::ZERO, Vec3::Y);
    }
}

#[derive(Default)]
struct Connection {
    address: Option<String>,
    error: Option<String>,
}

#[derive(SystemParam)]
pub(super) struct Overlays<'w, 's> {
    connection: Local<'s, Connection>,
    commands: Commands<'w, 's>,
    exit: MessageWriter<'w, AppExit>,
    status: Res<'w, N2SessionStatus>,
    role: Res<'w, N2SessionRole>,
    transport: Res<'w, N2TransportStatus>,
    stats: Res<'w, DiagnosticsStore>,
    lighting: ResMut<'w, Lighting>,
    workshop: Res<'w, super::ibl::Workshop>,
    background: ResMut<'w, ClearColor>,
}

fn pill(
    ctx: &egui::Context,
    name: &str,
    anchor: Align2,
    offset: [f32; 2],
    content: impl FnOnce(&mut egui::Ui),
) {
    egui::Area::new(egui::Id::new(name))
        .anchor(anchor, offset)
        .order(egui::Order::Middle)
        .show(ctx, |ui| {
            egui::Frame::popup(ui.style())
                .inner_margin(egui::Margin::symmetric(10, 6))
                .corner_radius(24)
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = if ctx.viewport_rect().width() < 500. {
                            6.
                        } else {
                            12.
                        };
                        content(ui);
                    });
                });
        });
}

fn popup(response: &egui::Response, align: RectAlign, content: impl FnOnce(&mut egui::Ui)) {
    egui::Popup::from_toggle_button_response(response)
        .align(align)
        .gap(9.)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .frame(
            egui::Frame::popup(&response.ctx.global_style())
                .inner_margin(14)
                .corner_radius(14),
        )
        .show(|ui| {
            ui.set_width((ui.ctx().viewport_rect().width() - 52.).clamp(180., 282.));
            // Popups reuse the last measured area. Give the scroll view room
            // to grow when a transfer starts or a peer joins.
            ui.set_max_height((ui.ctx().viewport_rect().height() - 110.).max(100.));
            egui::ScrollArea::vertical().show(ui, content);
        });
}

fn action(ui: &mut egui::Ui, glyph: char, label: &str, compact: bool) -> egui::Response {
    if compact {
        ui.add(egui::Button::new(icon(glyph)).frame(false))
            .on_hover_text(label)
    } else {
        ui.add(egui::Button::new((icon(glyph), label)).frame(false))
    }
}

impl Overlays<'_, '_> {
    pub fn connection(&mut self, ctx: &egui::Context) {
        let transport = &*self.transport;
        let phase = self.status.phase;
        let demo = matches!(*self.role, N2SessionRole::Bookkeeper);
        let failed = phase == N2SessionPhase::Joining
            && transport.last_error.is_some()
            && transport.connected_edges == 0;
        let (name, color) = match phase {
            _ if demo => ("GPU demo", ACCENT),
            _ if failed => ("Connection failed", Color32::LIGHT_RED),
            N2SessionPhase::Disconnected => ("Disconnected", Color32::LIGHT_RED),
            N2SessionPhase::Joining => ("Connecting", Color32::GOLD),
            N2SessionPhase::Snapshot => ("Syncing", Color32::GOLD),
            N2SessionPhase::Live => ("Connected", ACCENT),
        };
        let state = &mut *self.connection;
        let address = state.address.get_or_insert_with(|| match &*self.role {
            N2SessionRole::Join {
                parent: N2ParentEndpoint::Tcp { address },
            } => address.clone(),
            N2SessionRole::Join {
                parent: N2ParentEndpoint::WebSocket { url },
            } => url.clone(),
            _ => "127.0.0.1:51000".into(),
        });
        pill(ctx, "session", Align2::LEFT_TOP, [16., 16.], |ui| {
            let busy = transport.pending_oob_fetches > 0 || transport.pending_oob_records > 0;
            let indicator = if busy {
                let pulse = ctx.input(|i| 0.7 + 0.3 * (i.time * 5.).sin() as f32);
                ctx.request_repaint();
                icon(fa::DOWNLOAD).color(ACCENT.gamma_multiply(pulse))
            } else {
                icon(fa::NODE).size(9.).color(color)
            };
            let button = ui.add(
                egui::Button::new((indicator, theme::heading(name), icon(fa::DOWN).size(10.)))
                    .frame(false),
            );
            popup(&button, RectAlign::BOTTOM_START, |ui| {
                theme::section(ui, fa::PLUG, "Connection");
                if demo {
                    ui.label("Local GPU demo");
                } else if transport.connected_edges > 0 {
                    ui.monospace(address.split('?').next().unwrap_or_default());
                    if ui.button((icon(fa::CLOSE), "Disconnect")).clicked() {
                        self.commands.queue(|world: &mut World| -> Result {
                            bevy_noodles2::peer_transport::disconnect_parent(world)?;
                            Ok(())
                        });
                    }
                }
                if demo || phase == N2SessionPhase::Disconnected || failed {
                    ui.label("TCP address or WebSocket URL");
                    let edit = ui.add(
                        egui::TextEdit::singleline(address)
                            .desired_width(f32::INFINITY)
                            .font(egui::TextStyle::Monospace),
                    );
                    let retry = failed || phase == N2SessionPhase::Disconnected;
                    if ui
                        .button((
                            icon(if retry { fa::RETRY } else { fa::PLUG }),
                            if retry { "Reconnect" } else { "Connect" },
                        ))
                        .clicked()
                        || (edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                    {
                        let target = address.trim();
                        match launcher::endpoint(target)
                            .and_then(|_| launcher::launch(target).map_err(|err| err.to_string()))
                        {
                            Ok(()) => {
                                self.exit.write(AppExit::Success);
                            }
                            Err(err) => state.error = Some(err),
                        }
                    }
                }
                if let Some(message) = state.error.as_ref().or(transport.last_error.as_ref()) {
                    ui.colored_label(Color32::LIGHT_RED, message);
                }
                ui.separator();
                theme::section(ui, fa::DOWNLOAD, "Asset transfers");
                ui.label(format!(
                    "{} pending downloads · {} waiting records",
                    transport.pending_oob_fetches, transport.pending_oob_records
                ));
                ui.monospace(format!(
                    "{:.2} MiB received",
                    transport.fetched_oob_bytes as f64 / 1048576.
                ));
                if transport.oob_reconnecting_edges > 0 {
                    ui.label("Reconnecting asset channel…");
                }
            });
        });
    }

    pub fn dock(
        &mut self,
        ctx: &egui::Context,
        view: &mut View,
        hidden: &mut bool,
        roster: &N2SessionRoster,
        msaa: &mut Msaa,
        counts: (usize, usize),
    ) {
        let compact = ctx.viewport_rect().width() < 840.;
        pill(ctx, "dock", Align2::CENTER_BOTTOM, [0., -16.], |ui| {
            if action(ui, fa::EXPAND, "Fit scene", compact).clicked() {
                view.fit = true;
            }
            let scene = action(ui, fa::COMPASS, "View", compact);
            popup(&scene, RectAlign::TOP, |ui| {
                theme::section(ui, fa::COMPASS, "Camera");
                ui.horizontal(|ui| {
                    if ui.button("Reset view").clicked() {
                        view.reset = true;
                    }
                    if ui
                        .add_enabled(
                            view.selected.is_some(),
                            egui::Button::new("Frame selection"),
                        )
                        .clicked()
                    {
                        view.focus = true;
                    }
                });
                ui.separator();
                egui::Grid::new("navigation")
                    .spacing([16., 5.])
                    .show(ui, |ui| {
                        for (action, input) in [
                            ("Orbit", "Right drag"),
                            ("Pan", "Middle drag"),
                            ("Zoom", "Scroll"),
                            ("Frame mesh", "F"),
                            ("Fly", "Right + WASD / QE"),
                        ] {
                            ui.label(action);
                            ui.monospace(input);
                            ui.end_row();
                        }
                    });
                ui.separator();
                let fps = self
                    .stats
                    .get(&FrameTimeDiagnosticsPlugin::FPS)
                    .and_then(|d| d.smoothed())
                    .unwrap_or_default();
                theme::section(ui, fa::GAUGE, "Scene statistics");
                ui.monospace(format!(
                    "{fps:.0} FPS   {} entities\n{} instances",
                    counts.0, counts.1
                ));
            });
            ui.separator();
            let peers = action(ui, fa::USERS, "Peers", compact);
            popup(&peers, RectAlign::TOP, |ui| {
                theme::section(ui, fa::USERS, "Session peers");
                if self.status.phase != N2SessionPhase::Live
                    || matches!(*self.role, N2SessionRole::Bookkeeper)
                {
                    ui.weak("No remote connection.");
                    return;
                }
                let mut peers: Vec<_> = roster.records().filter(|p| p.connected).collect();
                peers.sort_by_key(|p| p.node);
                for peer in peers {
                    ui.horizontal(|ui| {
                        ui.monospace(format!("#{}", peer.node));
                        ui.label(&peer.name);
                        if Some(peer.node) == self.status.local_node {
                            ui.colored_label(ACCENT, "You");
                        }
                    });
                }
            });
            let render = action(ui, fa::DISPLAY, "Rendering", compact);
            popup(&render, RectAlign::TOP, |ui| {
                theme::section(ui, fa::DISPLAY, "Rendering");
                let mut light = self.background.0 != crate::viewer::BACKGROUND;
                if ui.checkbox(&mut light, "Light background").changed() {
                    self.background.0 = if light {
                        Color::srgb(0.8, 0.82, 0.85)
                    } else {
                        crate::viewer::BACKGROUND
                    };
                }
                let mut aa = *msaa != Msaa::Off;
                if ui.checkbox(&mut aa, "4× MSAA").changed() {
                    *msaa = if aa { Msaa::Sample4 } else { Msaa::Off };
                }
                ui.separator();
                theme::section(ui, fa::SLIDERS, "Viewer lighting");
                let mut settings = self.lighting.clone();
                ui.add(
                    egui::Slider::new(&mut settings.key, 0.0..=3.)
                        .text("Key")
                        .suffix("×"),
                );
                ui.add(
                    egui::Slider::new(&mut settings.fill, 0.0..=3.)
                        .text("Fill")
                        .suffix("×"),
                );
                ui.add(
                    egui::Slider::new(&mut settings.azimuth, -180.0..=180.)
                        .text("Direction")
                        .suffix("°"),
                );
                ui.checkbox(&mut settings.warm, "Warm key light");
                ui.separator();
                self.workshop.controls(ui, &mut settings.ibl);
                if ui.button((icon(fa::RETRY), "Reset lighting")).clicked() {
                    settings = default();
                }
                self.lighting.set_if_neq(settings);
            });
            ui.separator();
            let toggle = action(
                ui,
                fa::LAYERS,
                if *hidden { "Show panel" } else { "Hide panel" },
                compact,
            );
            if toggle.clicked() {
                *hidden = !*hidden;
            }
        });
    }
}

#[test]
fn lighting_changes_only_the_viewer_rig_and_resets() {
    let mut app = App::new();
    app.init_resource::<Lighting>()
        .add_systems(Update, apply_lighting);
    let position = Vec3::new(3., 5., 4.);
    let key = app
        .world_mut()
        .spawn((
            StudioLight {
                key: true,
                position,
                illuminance: 12000.,
            },
            DirectionalLight::default(),
        ))
        .id();
    let other = app
        .world_mut()
        .spawn(DirectionalLight {
            illuminance: 800.,
            ..default()
        })
        .id();
    app.insert_resource(Lighting {
        key: 0.5,
        azimuth: 90.,
        warm: true,
        ..default()
    });
    app.update();
    let light = app.world().get::<DirectionalLight>(key).unwrap();
    assert_eq!(light.illuminance, 6000.);
    assert_ne!(light.color, Color::WHITE);
    assert_eq!(
        app.world()
            .get::<DirectionalLight>(other)
            .unwrap()
            .illuminance,
        800.
    );
    assert!(
        app.world()
            .get::<Transform>(key)
            .unwrap()
            .translation
            .abs_diff_eq(Vec3::new(4., 5., -3.), 1e-5)
    );
    app.insert_resource(Lighting::default());
    app.update();
    let light = app.world().get::<DirectionalLight>(key).unwrap();
    assert_eq!(light.illuminance, 12000.);
    assert_eq!(light.color, Color::WHITE);
    assert_eq!(
        app.world().get::<Transform>(key).unwrap().translation,
        position
    );
}
