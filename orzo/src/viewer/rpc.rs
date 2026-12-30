use crate::theme::{self, fa};
use bevy::prelude::*;
use bevy_egui::egui;
use bevy_noodles2::{
    generated::{self as w, Any, AnyTypeIDValue as Kind},
    prelude::*,
};
use std::collections::HashMap;

fn json(value: serde_json::Value) -> Option<Any> {
    use serde_json::Value::*;
    Some(match value {
        Null => Any::Void,
        Bool(b) => Any::Bool(b),
        Number(n) => {
            if let Some(i) = n.as_i64() {
                Any::I64(i)
            } else if n.is_f64() {
                Any::F64(n.as_f64()?)
            } else {
                return None;
            }
        }
        String(s) => Any::String(w::AnyString(s.into_bytes())),
        Array(a) => Any::Array(w::AnyArray(a.into_iter().map(json).collect::<Option<_>>()?)),
        Object(o) => Any::Map(w::AnyMap(
            o.into_iter()
                .map(|(k, v)| {
                    Some(w::AnyKeyPair {
                        key: w::AnyKey::String(w::AnyString(k.into_bytes())),
                        value: json(v)?,
                    })
                })
                .collect::<Option<_>>()?,
        )),
    })
}

fn argument(kind: Kind, input: &str) -> Option<Any> {
    let text = input.trim();
    let fields = || text.split([',', ' ']).filter(|s| !s.is_empty());
    let numbers = || {
        fields()
            .map(|s| s.parse::<f32>().ok().filter(|v| v.is_finite()))
            .collect::<Option<Vec<_>>>()
    };
    Some(match kind {
        Kind::Void => Any::Void,
        Kind::Bool => Any::Bool(text.parse().ok()?),
        Kind::String => Any::String(w::AnyString(input.as_bytes().to_vec())),
        Kind::U8 => Any::U8(text.parse().ok()?),
        Kind::I64 => Any::I64(text.parse().ok()?),
        Kind::F64 => Any::F64(text.parse::<f64>().ok().filter(|v| v.is_finite())?),
        Kind::EntityID => Any::EntityID(w::EntityID {
            id: text.parse().ok()?,
        }),
        Kind::Bytes => Any::Bytes(w::AnyBytes(
            fields().map(|s| s.parse().ok()).collect::<Option<_>>()?,
        )),
        Kind::Vec3 => {
            let [x, y, z] = numbers()?.try_into().ok()?;
            Any::Vec3(w::Vec3 { x, y, z })
        }
        Kind::Vec4 | Kind::UnitQuaternion => {
            let [x, y, z, w] = numbers()?.try_into().ok()?;
            if kind == Kind::Vec4 {
                Any::Vec4(w::Vec4 { x, y, z, w })
            } else if Quat::from_xyzw(x, y, z, w).is_normalized() {
                Any::UnitQuaternion(w::UnitQuaternion { x, y, z, w })
            } else {
                return None;
            }
        }
        Kind::Map | Kind::Array => match (kind, json(serde_json::from_str(text).ok()?)?) {
            (Kind::Map, a @ Any::Map(_)) | (Kind::Array, a @ Any::Array(_)) => a,
            _ => return None,
        },
        Kind::UUID => {
            let hex = text.replace('-', "");
            if hex.len() != 32 || !hex.is_ascii() {
                return None;
            }
            let n = |i: usize| u32::from_str_radix(&hex[i..i + 8], 16).ok();
            Any::UUID(w::UUID {
                a: n(0)?,
                b: n(8)?,
                c: n(16)?,
                d: n(24)?,
            })
        }
        Kind::ComponentTypeID | Kind::AssetTypeID | Kind::AnAsset => {
            let mut parts = fields();
            let extension = w::ExtensionID {
                id: parts.next()?.parse().ok()?,
            };
            let identifier = parts.next()?.parse().ok()?;
            let asset_type = w::AssetTypeID {
                extension,
                identifier,
            };
            let value = match kind {
                Kind::ComponentTypeID => Any::ComponentTypeID(w::ComponentTypeID {
                    extension,
                    identifier,
                }),
                Kind::AssetTypeID => Any::AssetTypeID(asset_type),
                _ => Any::AnAsset(w::AnAsset {
                    asset_type,
                    asset_id: w::AssetID {
                        id: parts.next()?.parse().ok()?,
                    },
                }),
            };
            if parts.next().is_some() {
                return None;
            }
            value
        }
    })
}

#[derive(Resource, Default)]
pub(super) struct Calls {
    inputs: HashMap<Entity, Vec<String>>,
    pending: Option<Entity>,
    pub message: String,
}

fn summary(value: &Any) -> String {
    match value {
        Any::String(s) => String::from_utf8_lossy(&s.0).chars().take(512).collect(),
        Any::Array(a) => format!("{} items", a.0.len()),
        Any::Map(m) => format!("{} entries", m.0.len()),
        Any::Bytes(b) => format!("{} bytes", b.0.len()),
        _ => format!("{value:?}"),
    }
}

impl Calls {
    pub fn invoke(&mut self, commands: &mut Commands, id: N2Entity, args: Vec<Any>) {
        if self.pending.is_some() {
            return;
        }
        self.message = "Waiting for RPC…".into();
        self.pending = Some(commands.n2_call(
            id,
            args,
            |event: On<N2RpcCallEvent>, mut calls: ResMut<Calls>| {
                if calls.pending != Some(event.entity) {
                    return;
                }
                calls.message = match &event.result {
                    N2RpcResult::Stream(v) => format!("Stream · {}", summary(v)),
                    N2RpcResult::Complete(v) => format!("Completed · {}", summary(v)),
                    N2RpcResult::Error(e) => format!(
                        "RPC error {} · {}",
                        e.code,
                        String::from_utf8_lossy(&e.message.0)
                    ),
                };
                if !matches!(event.result, N2RpcResult::Stream(_)) {
                    calls.pending = None;
                }
            },
        ));
    }

    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        commands: &mut Commands,
        ids: &N2Entities,
        endpoints: &Query<(Entity, &N2RpcEndpoint, Option<&Name>)>,
    ) {
        self.inputs.retain(|e, _| endpoints.contains(*e));
        if !endpoints.is_empty() {
            ui.separator();
            theme::section(ui, fa::BOLT, "Remote actions");
        }
        for (entity, endpoint, name) in endpoints {
            let Some(id) = ids.get_live(entity) else {
                continue;
            };
            ui.push_id(entity, |ui| {
                let endpoint = &endpoint.0;
                ui.small(
                    name.map_or_else(|| format!("Entity {}", id.to_bits()), |n| n.to_string()),
                );
                let fields = self.inputs.entry(entity).or_default();
                fields.resize_with(endpoint.arguments.0.len(), String::new);
                let mut args = Vec::new();
                for (hint, input) in endpoint.arguments.0.iter().zip(fields) {
                    let Ok(kind) = hint.arg_type.value() else {
                        ui.label("Unknown argument type");
                        continue;
                    };
                    ui.label(format!(
                        "{} · {kind:?}",
                        String::from_utf8_lossy(&hint.name.0)
                    ))
                    .on_hover_text(String::from_utf8_lossy(&hint.description.0));
                    if kind == Kind::Bool {
                        let mut on = input == "true";
                        ui.checkbox(&mut on, "Enabled");
                        *input = on.to_string();
                    } else if kind != Kind::Void {
                        ui.text_edit_singleline(input);
                    }
                    if let Some(value) = argument(kind, input) {
                        args.push(value);
                    } else {
                        ui.colored_label(egui::Color32::LIGHT_RED, "Invalid argument");
                    }
                }
                let valid = args.len() == endpoint.arguments.0.len() && self.pending.is_none();
                if ui
                    .add_enabled(
                        valid,
                        egui::Button::new(String::from_utf8_lossy(&endpoint.name.0).into_owned()),
                    )
                    .clicked()
                {
                    self.invoke(commands, id, args);
                }
            });
        }
        if !self.message.is_empty() {
            ui.label(&self.message);
        }
        if let Some(call) = self.pending
            && ui.button("Cancel call").clicked()
        {
            commands.entity(call).try_despawn();
            self.pending = None;
            self.message = "Cancelled".into();
        }
    }
}
#[test]
fn typed_arguments() {
    assert_eq!(argument(Kind::I64, "-42"), Some(Any::I64(-42)));
    assert!(argument(Kind::Vec3, "1, 2, 3").is_some());
    assert!(argument(Kind::Map, r#"{"key":[true,42]}"#).is_some());
    for (kind, text) in [
        (Kind::Array, "{}"),
        (Kind::U8, "256"),
        (Kind::UnitQuaternion, "0 0 0 0"),
        (Kind::F64, "NaN"),
    ] {
        assert!(argument(kind, text).is_none());
    }
}
