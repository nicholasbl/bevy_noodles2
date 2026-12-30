use super::{Demo, View};
use crate::ACCENT;
use crate::theme::{self, fa, icon};
use bevy::prelude::*;
use bevy_egui::{EguiContexts, egui};
use bevy_noodles2::prelude::*;
use std::collections::HashMap;

#[derive(Default)]
pub(super) struct Panels {
    search: String,
    parameters: bool,
    hide_details: bool,
}

struct Row {
    entity: Entity,
    parent: Option<Entity>,
    label: String,
    glyph: char,
}

fn tree(ui: &mut egui::Ui, rows: &[Row], query: &str, view: &mut View) {
    let query = query.to_lowercase();
    let mut children = HashMap::<_, Vec<_>>::new();
    for row in rows {
        children.entry(row.parent).or_default().push(row);
    }
    let mut stack = Vec::new();
    if query.is_empty() {
        for row in rows.iter().rev() {
            if row.parent.is_none() {
                stack.push((row, 0));
            }
        }
    } else {
        stack.extend(
            rows.iter()
                .rev()
                .filter(|r| r.label.to_lowercase().contains(&query))
                .map(|r| (r, 0)),
        );
    }
    while let Some((row, depth)) = stack.pop() {
        let id = ui.make_persistent_id(row.entity);
        let mut expanded = ui.data(|d| d.get_temp::<bool>(id)).unwrap_or(true);
        let branch = children.get(&Some(row.entity)).filter(|_| query.is_empty());
        ui.horizontal(|ui| {
            ui.add_space(12. * depth.min(12) as f32);
            if branch.is_some() {
                if ui
                    .small_button(icon(if expanded { fa::DOWN } else { fa::RIGHT }).size(10.))
                    .on_hover_text(if expanded { "Collapse" } else { "Expand" })
                    .clicked()
                {
                    expanded = !expanded;
                    ui.data_mut(|d| d.insert_temp(id, expanded));
                }
            } else {
                ui.add_space(18.);
            }
            if ui
                .selectable_label(
                    view.selected == Some(row.entity),
                    (
                        icon(row.glyph).size(if row.glyph == fa::NODE { 7. } else { 13. }),
                        &row.label,
                    ),
                )
                .clicked()
            {
                view.selected = Some(row.entity);
            }
        });
        if expanded && let Some(list) = branch {
            stack.extend(list.iter().rev().map(|row| (*row, depth + 1)));
        }
    }
}

#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub(super) fn draw(
    mut contexts: EguiContexts,
    mut view: ResMut<View>,
    mut panels: Local<Panels>,
    mut controls: super::controls::Controls,
    mut camera: Single<(Entity, &Camera, &mut Msaa), With<Camera3d>>,
    window: Single<&Window>,
    mut overlays: super::overlays::Overlays,
    ids: Res<N2Entities>,
    roster: Res<N2SessionRoster>,
    status: Res<N2SessionStatus>,

    scene: Query<(
        Entity,
        Option<&Name>,
        Option<&ChildOf>,
        Option<&Transform>,
        Option<&InstanceList>,
        Has<Mesh3d>,
        Has<Demo>,
    )>,
) -> Result {
    let ctx = contexts.ctx_mut()?;
    let mut root = egui::Ui::new(
        ctx.clone(),
        "Orzo".into(),
        egui::UiBuilder::new()
            .layer_id(egui::LayerId::background())
            .max_rect(ctx.viewport_rect()),
    );
    let mut instances = 0;
    let mut rows = Vec::new();
    for (entity, name, parent, _, batch, mesh, demo) in &scene {
        let id = ids.get_live(entity);
        if !demo && id.is_none() {
            continue;
        }
        instances += batch.map_or(0, |list| list.len());
        let label = name.map(|n| n.as_str().to_owned()).unwrap_or_else(|| {
            let kind = if batch.is_some() {
                "Batch"
            } else if mesh {
                "Mesh"
            } else {
                "Entity"
            };
            id.map_or_else(|| kind.to_owned(), |id| format!("{kind}  {}", id.to_bits()))
        });
        rows.push(Row {
            entity,
            parent: parent
                .map(ChildOf::parent)
                .filter(|p| ids.get_live(*p).is_some()),
            label,
            glyph: if batch.is_some() {
                fa::CUBES
            } else if mesh {
                fa::CUBE
            } else {
                fa::NODE
            },
        });
    }
    rows.sort_unstable_by_key(|row| (ids.get_live(row.entity), row.entity));
    if view
        .selected
        .is_some_and(|entity| !rows.iter().any(|r| r.entity == entity))
    {
        view.selected = None;
    }
    let (camera_entity, cam, msaa) = &mut *camera;
    overlays.connection(ctx);
    overlays.dock(
        ctx,
        &mut view,
        &mut panels.hide_details,
        &roster,
        msaa,
        (rows.len(), instances),
    );
    let live = status.phase == N2SessionPhase::Live;
    if !panels.hide_details {
        let screen = ctx.viewport_rect();
        let height = (screen.height() - 115.).clamp(120., 620.);
        let width = (screen.width() - 64.).clamp(200., 318.);
        egui::Window::new("Scene tools")
            .title_bar(false)
            .pivot(egui::Align2::RIGHT_TOP)
            .default_pos(screen.right_top() + egui::vec2(-16., 16.))
            .default_size([width, height])
            .min_width(width.min(282.))
            .max_width((screen.width() - 64.).max(200.))
            .max_height((screen.height() - 95.).max(120.))
            .resizable([true, false])
            .frame(
                egui::Frame::window(&ctx.global_style())
                    .inner_margin(13)
                    .corner_radius(14),
            )
            .show(ctx, |ui| {
                ui.set_max_height(height);
                ui.horizontal_wrapped(|ui| {
                    ui.label(icon(fa::MOVE).size(11.).weak())
                        .on_hover_text("Drag the panel to move it");
                    ui.selectable_value(
                        &mut panels.parameters,
                        false,
                        (icon(fa::LAYERS), "Inspector"),
                    );
                    ui.selectable_value(
                        &mut panels.parameters,
                        true,
                        (icon(fa::GEARS), "Parameters"),
                    );
                });
                ui.separator();
                if panels.parameters {
                    if let Some(row) = rows.iter().find(|r| Some(r.entity) == view.selected) {
                        ui.colored_label(ACCENT, &row.label);
                    }
                    egui::ScrollArea::vertical()
                        .id_salt("parameters")
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            if live {
                                controls.show(ui, &ids, view.selected);
                            } else {
                                ui.weak("Connect to a session to edit parameters.");
                            }
                        });
                } else {
                    ui.add(
                        egui::TextEdit::singleline(&mut panels.search)
                            .desired_width(f32::INFINITY)
                            .hint_text("Filter objects"),
                    );
                    egui::ScrollArea::both()
                        .id_salt("tree")
                        .max_height(ui.available_height() * 0.45)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            tree(ui, &rows, &panels.search, &mut view);
                        });
                    ui.separator();
                    controls
                        .manipulation
                        .refresh(view.selected.filter(|_| live));
                    egui::ScrollArea::vertical()
                        .id_salt("object")
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            if let Some(row) = rows.iter().find(|r| Some(r.entity) == view.selected)
                            {
                                ui.colored_label(ACCENT, &row.label);
                                ui.monospace(format!("Bevy  {}", row.entity));
                                if let Some(id) = ids.get_live(row.entity) {
                                    ui.monospace(format!(
                                        "N2    {} / {}",
                                        id.allocator(),
                                        id.local()
                                    ));
                                    if let Some(owner) =
                                        N2Ownership.current_owner(id.allocator(), &roster)
                                    {
                                        ui.label(format!("Owner   {owner}"));
                                    }
                                }
                                let (_, _, _, transform, batch, mesh, _) =
                                    scene.get(row.entity).expect("row from current query");
                                if let Some(list) = batch {
                                    ui.label(format!("{} instances", list.len()));
                                } else if mesh {
                                    ui.label("Triangle mesh");
                                }
                                if !controls.manipulation.editor(ui)
                                    && let Some(t) = transform
                                {
                                    transform_panel(ui, t);
                                }
                            } else {
                                ui.weak("Pick a mesh or select a scene item.");
                            }
                        });
                }
            });
    }
    if !live || panels.hide_details || !panels.parameters {
        controls.clear();
    }
    if panels.hide_details || panels.parameters {
        controls.manipulation.refresh(None);
    }
    view.keyboard_busy = ctx.egui_wants_keyboard_input();
    let handle = controls.manipulation.handles(
        &mut root,
        cam,
        *camera_entity,
        window.scale_factor() / ctx.pixels_per_point(),
    );
    view.pointer_busy = handle || ctx.egui_wants_pointer_input();
    Ok(())
}

fn transform_panel(ui: &mut egui::Ui, t: &Transform) {
    ui.separator();
    theme::section(ui, fa::MOVE, "Local transform");
    let (x, y, z) = t.rotation.to_euler(EulerRot::XYZ);
    for (name, v) in [
        ("Position", t.translation),
        (
            "Rotation (degrees)",
            Vec3::new(x, y, z) * 180. / std::f32::consts::PI,
        ),
        ("Scale", t.scale),
    ] {
        ui.small(name);
        ui.monospace(format!("{:.3}   {:.3}   {:.3}", v.x, v.y, v.z));
    }
}
