use crate::theme::{self, fa, icon};
use bevy::{
    prelude::*,
    tasks::{IoTaskPool, Task, block_on, poll_once},
};
use bevy_egui::{EguiContexts, egui};
use bevy_noodles2::prelude::*;
use std::{fs, path::PathBuf, process::Command, time::Duration};

pub fn endpoint(input: &str) -> Result<N2ParentEndpoint, String> {
    if input.starts_with("ws://") {
        let url = url::Url::parse(input).map_err(|err| err.to_string())?;
        if !url.username().is_empty() || url.password().is_some() || url.fragment().is_some() {
            return Err("Omit credentials and fragments from the URL".into());
        }
        return Ok(N2ParentEndpoint::WebSocket { url: url.into() });
    }
    if let Some((host, port)) = input.rsplit_once(':')
        && !host.is_empty()
        && !host.contains(['/', ' '])
        && (!host.contains(':') || host.starts_with('[') && host.ends_with(']'))
        && port.parse::<u16>().is_ok_and(|p| p > 0)
    {
        return Ok(N2ParentEndpoint::Tcp {
            address: input.into(),
        });
    }
    Err("Use host:port or ws://host:port/main".into())
}

fn history_path() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(|home| PathBuf::from(home).join(".orzo-recent"))
}

#[derive(Resource)]
pub struct Launcher {
    address: String,
    recent: Vec<String>,
    scan: Option<Task<std::io::Result<Vec<N2DiscoveredPeer>>>>,
    peers: Vec<N2DiscoveredPeer>,
    message: String,
}

impl Default for Launcher {
    fn default() -> Self {
        let recent = history_path()
            .and_then(|path| fs::read_to_string(path).ok())
            .unwrap_or_default()
            .lines()
            .filter(|s| endpoint(s).is_ok())
            .take(6)
            .map(String::from)
            .collect();
        Self {
            address: "127.0.0.1:51000".into(),
            recent,
            scan: None,
            peers: vec![],
            message: String::new(),
        }
    }
}

pub fn launch(target: &str) -> std::io::Result<()> {
    let mut child = Command::new(std::env::current_exe()?).arg(target).spawn()?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

pub fn panel(mut contexts: EguiContexts, mut state: ResMut<Launcher>) -> Result {
    let state = &mut *state;
    if let Some(task) = &mut state.scan
        && let Some(result) = block_on(poll_once(task))
    {
        state.scan = None;
        match result {
            Ok(peers) => {
                state.message = format!("Found {} LAN sessions", peers.len());
                state.peers = peers;
            }
            Err(err) => state.message = err.to_string(),
        }
    }
    let mut open = None;
    egui::Window::new("Orzo")
        .title_bar(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, [0., 0.])
        .show(contexts.ctx_mut()?, |ui| {
            ui.set_width(420.);
            ui.add_space(12.);
            ui.horizontal(|ui| {
                ui.label(icon(fa::CUBES).size(30.).color(super::ACCENT));
                ui.heading(theme::heading("Orzo").size(34.));
            });
            ui.weak("NOODLES2 desktop viewer");
            ui.add_space(18.);
            ui.label(theme::heading("TCP address or WebSocket URL"));
            ui.horizontal(|ui| {
                let edit = ui.add(
                    egui::TextEdit::singleline(&mut state.address)
                        .desired_width(322.)
                        .font(egui::TextStyle::Monospace),
                );
                if ui
                    .add(
                        egui::Button::new((
                            icon(fa::PLUG).color(egui::Color32::BLACK),
                            theme::heading("Connect").color(egui::Color32::BLACK),
                        ))
                        .fill(super::ACCENT),
                    )
                    .clicked()
                    || (edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                {
                    open = Some(state.address.trim().to_owned());
                }
            });
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(
                        state.scan.is_none(),
                        egui::Button::new((icon(fa::NETWORK), "Find on LAN")),
                    )
                    .clicked()
                {
                    state.message = "Searching…".into();
                    state.scan = Some(
                        IoTaskPool::get()
                            .spawn(async { discover_tcp_peers(Duration::from_secs(2)) }),
                    );
                }
                if ui.button((icon(fa::CUBES), "Open GPU demo")).clicked() {
                    open = Some("--demo".into());
                }
            });
            if !state.message.is_empty() {
                ui.small(&state.message);
            }
            if !state.peers.is_empty() || !state.recent.is_empty() {
                ui.add_space(8.);
                ui.separator();
            }
            egui::ScrollArea::vertical()
                .max_height(240.)
                .show(ui, |ui| {
                    for peer in &state.peers {
                        for addr in &peer.addresses {
                            if ui
                                .button(format!("{}   {addr}", peer.display_name))
                                .clicked()
                            {
                                open = Some(addr.to_string());
                            }
                        }
                    }
                    if !state.recent.is_empty() {
                        theme::section(ui, fa::HISTORY, "Recent");
                    }
                    for addr in &state.recent {
                        if ui
                            .selectable_label(false, egui::RichText::new(addr).monospace())
                            .clicked()
                        {
                            open = Some(addr.clone());
                        }
                    }
                });
            ui.add_space(10.);
        });
    if let Some(target) = open {
        if target != "--demo"
            && let Err(err) = endpoint(&target)
        {
            state.message = err;
        } else if let Err(err) = launch(&target) {
            state.message = err.to_string();
        } else if target != "--demo" && !target.contains('?') {
            state.message.clear();
            state.recent.retain(|item| item != &target);
            state.recent.insert(0, target);
            state.recent.truncate(6);
            if let Some(path) = history_path()
                && let Err(err) = fs::write(path, state.recent.join("\n"))
            {
                state.message = format!("Could not save history: {err}");
            }
        }
    }
    Ok(())
}

#[test]
fn addresses() {
    for addr in ["localhost:51000", "[::1]:42", "ws://example.org:53000/main"] {
        assert!(endpoint(addr).is_ok());
    }
    for addr in [
        "host",
        "host:0",
        "host:80000",
        "ws://",
        "ws://user:pass@host/",
        "http://host:80",
    ] {
        assert!(endpoint(addr).is_err());
    }
}
