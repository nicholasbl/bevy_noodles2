use super::{manipulate::Manipulation, rpc::Calls};
use bevy::{ecs::system::SystemParam, prelude::*};
use bevy_egui::egui;
use bevy_noodles2::{
    generated::{
        self as w, MaybeParamValue as M, ParamDefinitionComponent as Def,
        ParamStateComponent as State, ParamValue as V,
    },
    prelude::*,
};
use std::collections::{HashMap, HashSet};

type ParameterRow = (
    Entity,
    &'static N2Parameter,
    &'static N2ParamDefinition,
    &'static N2ParamState,
    Option<&'static N2EffectiveParamState>,
    Has<N2Global>,
    Has<N2ParameterRoot>,
);
#[derive(SystemParam)]
pub(super) struct Controls<'w, 's> {
    commands: Commands<'w, 's>,
    calls: ResMut<'w, Calls>,
    events: N2EventWriter<'w, 's>,
    endpoints: Query<'w, 's, (Entity, &'static N2RpcEndpoint, Option<&'static Name>)>,
    params: Query<'w, 's, ParameterRow>,
    pending: Local<'s, HashMap<Entity, Pending>>,
    time: Res<'w, Time<Real>>,
    pub manipulation: Manipulation<'w, 's>,
}

struct Pending {
    proposal: Entity,
    base: State,
    definition: N2ParamDefinition,
    desired: State,
    until: f64,
}

impl Controls<'_, '_> {
    pub fn clear(&mut self) {
        for (_, p) in self.pending.drain() {
            self.commands.entity(p.proposal).try_despawn();
        }
    }
    pub fn show(&mut self, ui: &mut egui::Ui, ids: &N2Entities, selected: Option<Entity>) {
        let mut stack: Vec<_> = self
            .params
            .iter()
            .filter(|(e, _, _, _, _, global, root)| *root && (*global || Some(*e) == selected))
            .map(|(e, ..)| (e, false))
            .collect();
        stack.sort_by_key(|(e, _)| ids.get_live(*e));
        if stack.is_empty() && self.endpoints.is_empty() {
            ui.weak("No parameters or remote actions here. Select an object in Inspector to see its controls.");
        }
        let mut visited = HashSet::new();
        let mut active = HashSet::new();
        while let Some((entity, inherited)) = stack.pop() {
            if !visited.insert(entity) {
                continue;
            }
            let Ok((_, param, definition, base, effective, ..)) = self.params.get(entity) else {
                continue;
            };
            let Some(id) = ids.get_live(entity) else {
                continue;
            };
            let scope = param.0.value_scope.value().ok();
            let local = scope == Some(w::ParameterValueScopeValue::PeerLocal);
            let disabled =
                inherited || param.0.disabled || scope.is_none() || (local && effective.is_none());
            let state = effective.map_or(&base.0, |s| &s.0);
            let children = match (definition, state) {
                (N2ParamDefinition::Container { children, .. }, State::Container(_)) => {
                    children.clone()
                }
                (N2ParamDefinition::Wire(Def::Modes(m)), State::Modes(s)) => m
                    .list
                    .0
                    .iter()
                    .find(|v| v.id == s.active_id)
                    .into_iter()
                    .flat_map(|v| &v.list.0)
                    .filter_map(|c| ids.resolve(c.id))
                    .collect(),
                (N2ParamDefinition::Wire(Def::List(_)), State::List(s)) => {
                    s.list.0.iter().filter_map(|c| ids.resolve(c.id)).collect()
                }
                _ => vec![],
            };
            for child in children.into_iter().rev() {
                if ids
                    .get_live(child)
                    .is_some_and(|c| c.allocator() == id.allocator())
                {
                    stack.push((child, disabled));
                }
            }
            let label = String::from_utf8_lossy(&param.0.label.0);
            let N2ParamDefinition::Wire(def) = definition else {
                ui.strong(label);
                continue;
            };
            let now = self.time.elapsed_secs_f64();
            if let Some(p) = self.pending.get(&entity)
                && (p.base != *state
                    || p.definition != *definition
                    || p.until <= now
                    || disabled
                    || local)
            {
                self.commands.entity(p.proposal).try_despawn();
                self.pending.remove(&entity);
            }
            active.insert(entity);
            let mut action = None;
            ui.push_id(entity, |ui| {
                ui.add_enabled_ui(!disabled, |ui| {
                    if let (Def::Button(button), State::Button(_)) = (def, state) {
                        if ui.button(label.as_ref()).clicked() {
                            action = Some(button.action.clone());
                        }
                        return;
                    }
                    ui.label(label);
                    let mut desired = self
                        .pending
                        .get(&entity)
                        .map_or(state, |p| &p.desired)
                        .clone();
                    if widget(ui, def, &mut desired) {
                        if local {
                            if let State::Toggle(toggle) = desired {
                                self.commands.queue(move |world: &mut World| {
                                    if let Err(err) =
                                        set_peer_local_toggle(world, entity, toggle.value)
                                    {
                                        world.resource_mut::<Calls>().message = err.to_string();
                                    }
                                });
                            }
                        } else if let Some(p) = self.pending.get_mut(&entity) {
                            p.desired = desired.clone();
                            p.until = now + 5.;
                            self.commands
                                .entity(p.proposal)
                                .insert(N2ParameterValueProposal(desired));
                        } else {
                            let proposal = self
                                .commands
                                .spawn((
                                    N2ProposalTarget(entity),
                                    N2ParameterValueProposal(desired.clone()),
                                ))
                                .id();
                            self.pending.insert(
                                entity,
                                Pending {
                                    proposal,
                                    base: state.clone(),
                                    definition: definition.clone(),
                                    desired,
                                    until: now + 5.,
                                },
                            );
                        }
                    }
                    if local {
                        ui.small("This viewer only");
                    }
                    if self.pending.contains_key(&entity)
                        && ui.small_button("Pending · Withdraw").clicked()
                    {
                        self.commands
                            .entity(self.pending.remove(&entity).unwrap().proposal)
                            .try_despawn();
                    }
                })
            });
            if let Some(action) = action {
                self.action(ids, &action);
            }
        }
        self.pending.retain(|e, p| {
            if active.contains(e) {
                true
            } else {
                self.commands.entity(p.proposal).try_despawn();
                false
            }
        });
        self.calls
            .show(ui, &mut self.commands, ids, &self.endpoints);
    }

    fn action(&mut self, ids: &N2Entities, action: &w::InteractionAction) {
        use w::InteractionAction::*;
        match action {
            RPC(a) => {
                if let Some(e) = ids.resolve(a.target.id)
                    && self.endpoints.contains(e)
                {
                    self.calls.invoke(
                        &mut self.commands,
                        N2Entity::from_bits(a.target.id),
                        a.args.0.clone(),
                    );
                } else {
                    self.calls.message = "Endpoint unavailable".into();
                }
            }
            Event(a) => {
                let ty = a.event_type;
                if let Some(e) = ids.resolve(ty.registry.id) {
                    self.calls.message =
                        match self
                            .events
                            .emit(e, ty.definition_identifier, a.args.0.clone())
                        {
                            Ok(()) => "Event queued".into(),
                            Err(err) => err.to_string(),
                        };
                } else {
                    self.calls.message = "Event registry unavailable".into();
                }
            }
            LocalEvent(a) => {
                let a = a.clone();
                self.commands.queue(move |world: &mut World| {
                    if let Err(err) = emit_local(world, a.event_type, a.args.0) {
                        world.resource_mut::<Calls>().message = err.to_string();
                    }
                });
            }
        }
    }
}

fn choices<'a>(
    ui: &mut egui::Ui,
    id: &mut i32,
    none: bool,
    options: impl Iterator<Item = (i32, &'a [u8])>,
) -> bool {
    let before = *id;
    ui.horizontal_wrapped(|ui| {
        if none {
            ui.selectable_value(id, -1, "None");
        }
        for (key, label) in options {
            ui.selectable_value(id, key, String::from_utf8_lossy(label).into_owned());
        }
    });
    *id != before
}

fn widget(ui: &mut egui::Ui, def: &Def, state: &mut State) -> bool {
    match (def, state) {
        (Def::Toggle(_), State::Toggle(t)) => {
            return ui.checkbox(&mut t.value, "Enabled").changed();
        }
        (Def::Range(d), State::Range(s)) => {
            let limit = |v: &V| match v {
                V::I64(i) => M::I64(*i),
                V::F64(f) => M::F64(*f),
            };
            return numeric(
                ui,
                &mut s.value,
                &limit(&d.min),
                &limit(&d.max),
                &d.step,
                true,
                &String::from_utf8_lossy(&d.unit.0),
            );
        }
        (Def::Number(d), State::Number(s)) if d.is_int == matches!(s.value, V::I64(_)) => {
            return numeric(ui, &mut s.value, &d.min, &d.max, &d.step, false, "");
        }
        (Def::Select(d), State::Select(s)) => {
            return choices(
                ui,
                &mut s.active_id,
                d.none_allowed,
                d.options.0.iter().map(|o| (o.id, o.label.0.as_slice())),
            );
        }
        (Def::Modes(d), State::Modes(s)) => {
            return choices(
                ui,
                &mut s.active_id,
                d.none_allowed,
                d.list.0.iter().map(|o| (o.id, o.label.0.as_slice())),
            );
        }
        (Def::Label(d), State::Label(_)) => {
            ui.small(String::from_utf8_lossy(&d.text.0));
        }
        (Def::Progress(_), State::Progress(s)) => {
            ui.add(egui::ProgressBar::new(s.normalized as f32).show_percentage());
        }
        (Def::DateTime(_), State::DateTime(s)) => {
            ui.monospace(String::from_utf8_lossy(&s.value.0));
        }
        (Def::List(_), State::List(_)) => {}
        _ => {
            ui.small("Unavailable");
        }
    }
    false
}

fn numeric(
    ui: &mut egui::Ui,
    value: &mut V,
    min: &M,
    max: &M,
    step: &M,
    slider: bool,
    unit: &str,
) -> bool {
    // egui's numerical controls use f64. Preserve large integer values exactly.
    if let V::I64(n) = value
        && (n.unsigned_abs() >= 1 << 53
            || [min, max, step]
                .iter()
                .any(|m| matches!(m,M::I64(i) if i.unsigned_abs() >= 1<<53)))
    {
        let bound = |m: &M, default: i64| match m {
            M::Absent => Some(default),
            M::I64(i) => Some(*i),
            _ => None,
        };
        let (Some(lo), Some(hi), Some(stride)) =
            (bound(min, i64::MIN), bound(max, i64::MAX), bound(step, 1))
        else {
            return false;
        };
        let origin = if matches!(min, M::Absent) { 0 } else { lo };
        let mut text = ui
            .data_mut(|d| d.get_temp::<String>(ui.id()))
            .unwrap_or_else(|| n.to_string());
        let response = ui.text_edit_singleline(&mut text);
        if response.changed() {
            ui.data_mut(|d| d.insert_temp(ui.id(), text.clone()));
        }
        if response.lost_focus() {
            ui.data_mut(|d| d.remove::<String>(ui.id()));
            if let Ok(v) = text.parse::<i64>()
                && (lo..=hi).contains(&v)
                && stride > 0
                && v.abs_diff(origin).is_multiple_of(stride as u64)
                && v != *n
            {
                *n = v;
                return true;
            }
        }
        return false;
    }
    let int = matches!(value, V::I64(_));
    let read = |v: &M, default: f64| match v {
        M::Absent => default,
        M::I64(n) if int => *n as f64,
        M::F64(n) if !int => *n,
        _ => f64::NAN,
    };
    let lo = read(min, if int { i64::MIN as f64 } else { f64::MIN });
    let hi = read(max, if int { i64::MAX as f64 } else { f64::MAX });
    let stride = read(step, if int { 1. } else { 0. });
    let mut n = match value {
        V::I64(i) => *i as f64,
        V::F64(f) => *f,
    };
    if !lo.is_finite()
        || !hi.is_finite()
        || !(lo..=hi).contains(&n)
        || !stride.is_finite()
        || (stride <= 0. && !matches!(step, M::Absent))
    {
        ui.small("Invalid limits");
        return false;
    }
    let changed = if slider {
        ui.add(
            egui::Slider::new(&mut n, lo..=hi)
                // A publisher's current value can be off the slider's step grid.
                // Only snap user edits, never the value we were asked to display.
                .clamping(egui::SliderClamping::Edits)
                .suffix(unit)
                .step_by(stride),
        )
        .changed()
    } else {
        ui.add(
            egui::DragValue::new(&mut n)
                .range(lo..=hi)
                .speed(if stride > 0. { stride } else { 0.01 }),
        )
        .changed()
    };
    if !changed || !n.is_finite() {
        return false;
    }
    if stride > 0. {
        let origin = if matches!(min, M::Absent) { 0. } else { lo };
        n = origin + ((n - origin) / stride).round() * stride;
    }
    if !(lo..=hi).contains(&n) {
        return false;
    }
    *value = if int { V::I64(n as i64) } else { V::F64(n) };
    true
}

#[test]
fn displaying_off_step_radius_does_not_propose_an_edit() {
    let ctx = egui::Context::default();
    let mut radius = V::F64(0.5);
    let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
        assert!(!numeric(
            ui,
            &mut radius,
            &M::F64(0.001),
            &M::F64(5.),
            &M::F64(0.01),
            true,
            ""
        ));
    });
    output.textures_delta.clear();
    assert_eq!(radius, V::F64(0.5));
}
