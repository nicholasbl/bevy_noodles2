use bevy::prelude::*;
use bevy_noodles2::{generated as wire, prelude::*};

use super::interaction_demo::{DemoStatus, is_client, is_host};

const SPHERE: &str = "Red sphere";
pub const RECOLORED: Color = Color::srgb(1.0, 1.0, 0.0);

pub fn install(app: &mut App) {
    app.add_systems(PostStartup, attach_endpoint.run_if(is_host))
        .add_systems(Update, call_on_key.run_if(is_client));
}

fn attach_endpoint(mut commands: Commands, names: Query<(Entity, &Name)>) {
    let Some((entity, _)) = names.iter().find(|(_, name)| name.as_str() == SPHERE) else {
        return;
    };
    commands
        .entity(entity)
        .insert(N2RpcEndpoint(wire::RPCEndpointComponent {
            name: wire::RPCName(b"Recolor".to_vec()),
            arguments: wire::RPCArgumentHintList(vec![]),
            terminal_result: wire::RPCResultHint {
                description: wire::DescriptionText(b"Sphere material updated".to_vec()),
                semantic_tags: wire::SemanticTagList(vec![]),
                result_type: wire::AnyTypeID::Void,
            },
            stream_result: wire::RPCStreamResultHint::Absent,
        }))
        .observe(recolor);
}

fn recolor(
    call: On<N2RpcInvoke>,
    bindings: Query<&MeshMaterial3d<StandardMaterial>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut status: ResMut<DemoStatus>,
    mut commands: Commands,
) {
    let material = bindings
        .get(call.entity)
        .ok()
        .and_then(|binding| materials.get_mut(&binding.0));
    let result = if let Some(mut material) = material {
        material.base_color = if material.base_color == RECOLORED {
            Color::srgb(1.0, 0.0, 0.0)
        } else {
            RECOLORED
        };
        status.0 = format!("Recolored the sphere for node {}", call.source);
        N2RpcResult::Complete(wire::Any::Void)
    } else {
        N2RpcResult::Error(wire::RPCError {
            code: wire::RPC_ERROR_TARGET_UNAVAILABLE,
            message: wire::ErrorString(b"Sphere material unavailable".to_vec()),
        })
    };
    commands.n2_respond(call.invocation, result);
}

fn call_on_key(
    keys: Res<ButtonInput<KeyCode>>,
    entities: Res<N2Entities>,
    endpoints: Query<(Entity, &Name), With<N2RpcEndpoint>>,
    mut commands: Commands,
    mut status: ResMut<DemoStatus>,
) {
    if !keys.just_pressed(KeyCode::KeyR) {
        return;
    }
    let target = endpoints
        .iter()
        .find(|(_, name)| name.as_str() == SPHERE)
        .and_then(|(entity, _)| entities.get_live(entity));
    let Some(target) = target else {
        status.0 = "Waiting for the recolor endpoint".into();
        return;
    };
    status.0 = "Waiting for RPC result".into();
    commands.n2_call(
        target,
        vec![],
        |event: On<N2RpcCallEvent>, mut status: ResMut<DemoStatus>| match &event.result {
            N2RpcResult::Complete(_) => status.0 = "Recolor RPC completed".into(),
            N2RpcResult::Error(error) => {
                status.0 = String::from_utf8_lossy(&error.message.0).into_owned()
            }
            N2RpcResult::Stream(_) => {}
        },
    );
}
