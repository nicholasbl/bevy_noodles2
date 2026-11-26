mod support;

use bevy::{ecs::system::RunSystemOnce, prelude::*};
use bevy_noodles2::{generated as wire, prelude::*};
use support::{app, drive_pair_until, drive_three_until, free_address};

#[derive(Resource, Default)]
struct Results(Vec<N2RpcResult>);

#[derive(Resource, Default)]
struct Calls(Vec<Entity>);

#[derive(Resource, Default)]
struct Cancelled(usize);

fn endpoint() -> N2RpcEndpoint {
    N2RpcEndpoint(wire::RPCEndpointComponent {
        name: wire::RPCName(b"test".to_vec()),
        arguments: wire::RPCArgumentHintList(vec![]),
        terminal_result: wire::RPCResultHint {
            description: wire::DescriptionText(vec![]),
            semantic_tags: wire::SemanticTagList(vec![]),
            result_type: wire::AnyTypeID::Void,
        },
        stream_result: wire::RPCStreamResultHint::Absent,
    })
}

fn call(app: &mut App, endpoint: N2Entity, args: Vec<wire::Any>) -> Entity {
    app.world_mut()
        .run_system_once(move |mut commands: Commands| {
            commands.n2_call(
                endpoint,
                args.clone(),
                |event: On<N2RpcCallEvent>, mut results: ResMut<Results>| {
                    results.0.push(event.result.clone());
                },
            )
        })
        .unwrap()
}

#[test]
fn routed_calls_stream_complete_cancel_and_fail_when_a_peer_disconnects() {
    let root_main = free_address();
    let relay_main = free_address();
    let mut root = app(
        N2SessionRole::Bookkeeper,
        N2TransportPlugin::default().with_tcp(root_main.clone(), free_address()),
    );
    root.init_resource::<Results>();
    let root_endpoint = root
        .world_mut()
        .spawn(endpoint())
        .observe(|event: On<N2RpcInvoke>, mut commands: Commands| {
            commands.trigger(N2RpcRespond {
                entity: event.invocation,
                result: N2RpcResult::Stream(wire::Any::U8(7)),
            });
            commands.trigger(N2RpcRespond {
                entity: event.invocation,
                result: N2RpcResult::Complete(wire::Any::U8(8)),
            });
            commands.trigger(N2RpcRespond {
                entity: event.invocation,
                result: N2RpcResult::Complete(wire::Any::U8(9)),
            });
        })
        .id();
    let unhandled = root.world_mut().spawn(endpoint()).id();
    root.update();
    let ids = root.world().resource::<N2Entities>();
    let root_id = ids.get_live(root_endpoint).unwrap();
    let unhandled_id = ids.get_live(unhandled).unwrap();
    let local = call(&mut root, root_id, vec![]);
    root.update();
    assert!(!root.world().entities().contains(local));
    assert_eq!(
        root.world_mut()
            .resource_mut::<Results>()
            .0
            .drain(..)
            .count(),
        2
    );
    let mut relay = app(
        N2SessionRole::Join {
            parent: N2ParentEndpoint::Tcp { address: root_main },
        },
        N2TransportPlugin::default().with_tcp(relay_main.clone(), free_address()),
    );
    drive_pair_until(&mut root, &mut relay, |_, relay| {
        relay.world().resource::<N2SessionStatus>().phase == N2SessionPhase::Live
    });
    let mut leaf = app(
        N2SessionRole::Join {
            parent: N2ParentEndpoint::Tcp {
                address: relay_main,
            },
        },
        N2TransportPlugin::default(),
    );
    leaf.init_resource::<Results>()
        .init_resource::<Calls>()
        .init_resource::<Cancelled>();
    drive_three_until(&mut root, &mut relay, &mut leaf, |_, _, leaf| {
        leaf.world().resource::<N2SessionStatus>().phase == N2SessionPhase::Live
    });
    assert!(leaf.world().resource::<N2Entities>().is_live(root_id));

    let outgoing = call(&mut leaf, root_id, vec![]);
    drive_three_until(&mut root, &mut relay, &mut leaf, |_, _, leaf| {
        leaf.world().resource::<Results>().0.len() >= 2
    });
    assert_eq!(
        leaf.world().resource::<Results>().0,
        [
            N2RpcResult::Stream(wire::Any::U8(7)),
            N2RpcResult::Complete(wire::Any::U8(8))
        ]
    );
    assert!(!leaf.world().entities().contains(outgoing));

    call(&mut leaf, unhandled_id, vec![]);
    drive_three_until(&mut root, &mut relay, &mut leaf, |_, _, leaf| {
        leaf.world().resource::<Results>().0.len() == 3
    });
    assert!(
        matches!(&leaf.world().resource::<Results>().0[2], N2RpcResult::Error(error) if error.code == wire::RPC_ERROR_TARGET_UNAVAILABLE)
    );

    let leaf_endpoint = leaf
        .world_mut()
        .spawn(endpoint())
        .observe(
            |event: On<N2RpcInvoke>, mut calls: ResMut<Calls>, mut commands: Commands| {
                calls.0.push(event.invocation);
                commands.entity(event.invocation).observe(
                    |_: On<N2RpcCancelled>, mut cancelled: ResMut<Cancelled>| {
                        cancelled.0 += 1;
                    },
                );
            },
        )
        .id();
    leaf.update();
    let leaf_id = leaf
        .world()
        .resource::<N2Entities>()
        .get_live(leaf_endpoint)
        .unwrap();
    drive_three_until(&mut root, &mut relay, &mut leaf, |root, _, _| {
        root.world().resource::<N2Entities>().is_live(leaf_id)
    });
    let cancelled = call(&mut root, leaf_id, vec![]);
    drive_three_until(&mut root, &mut relay, &mut leaf, |_, _, leaf| {
        leaf.world().resource::<Calls>().0.len() == 1
    });
    root.world_mut().despawn(cancelled);
    drive_three_until(&mut root, &mut relay, &mut leaf, |_, _, leaf| {
        leaf.world().resource::<Cancelled>().0 == 1
    });
    let pending = call(&mut root, leaf_id, vec![]);
    drive_three_until(&mut root, &mut relay, &mut leaf, |_, _, leaf| {
        leaf.world().resource::<Calls>().0.len() == 2
    });
    drop(leaf);
    drive_pair_until(&mut root, &mut relay, |root, _| {
        !root.world().entities().contains(pending)
    });
    assert!(
        matches!(&root.world().resource::<Results>().0[..], [N2RpcResult::Error(error)] if error.code == wire::RPC_ERROR_OUTCOME_UNKNOWN)
    );
}
