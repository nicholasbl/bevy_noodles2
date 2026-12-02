#![cfg(feature = "wasm")]

mod support;

use bevy::{ecs::system::RunSystemOnce, prelude::*};
use bevy_noodles2::{code::CODE_ASSET_TYPE, generated as wire, prelude::*};
use support::{app, drive_pair_until, drive_three_until, free_address};
use wire::{CodeCommand, ContentMessage, JawWrite};

const SLOT: u64 = 0xfedc_ba98_7654_3210;

fn command_batch(commands: Vec<CodeCommand>) -> Vec<u8> {
    let mut bytes = Vec::new();
    wire::CodeCommandList(commands)
        .jaw_write(&mut bytes)
        .unwrap();
    bytes
}

fn component(kind: u16) -> wire::ComponentTypeID {
    wire::ComponentTypeID {
        extension: wire::ExtensionID {
            id: wire::EXTENSION_CORE,
        },
        identifier: kind,
    }
}

fn modify(kind: u16, value: impl JawWrite) -> CodeCommand {
    let mut bytes = Vec::new();
    wire::EntityID { id: SLOT }.jaw_write(&mut bytes).unwrap();
    value.jaw_write(&mut bytes).unwrap();
    CodeCommand::Content(ContentMessage::ModifyComponents(
        wire::ContentModifyComponents {
            component: component(kind),
            count: 1,
            content: wire::Content(bytes),
        },
    ))
}

fn fixture(target: u64, registry: u64, toggle: u64) -> Vec<u8> {
    let state_type = u32::from(wire::CORE_COMP_PARAM_STATE) << 16;
    let create = command_batch(vec![
        CodeCommand::Content(ContentMessage::CreateEntities(
            wire::ContentCreateEntities {
                list: wire::EntityList(vec![wire::EntityID { id: SLOT }]),
            },
        )),
        modify(
            wire::CORE_COMP_NAME,
            wire::NameComponent(b"local guest".to_vec()),
        ),
    ]);
    let hide = || {
        modify(
            wire::CORE_COMP_VISIBILITY_OVERRIDE,
            wire::VisibilityOverrideComponent {
                target: wire::EntityID { id: target },
            },
        )
    };
    let hidden = command_batch(vec![hide()]);
    let visible = command_batch(vec![CodeCommand::Content(
        ContentMessage::DeleteComponents(wire::ContentDeleteComponents {
            component: component(wire::CORE_COMP_VISIBILITY_OVERRIDE),
            list: wire::EntityList(vec![wire::EntityID { id: SLOT }]),
        }),
    )]);
    let fail = command_batch(vec![
        hide(),
        CodeCommand::EmitLocalEvent(wire::LocalEvent {
            event_type: wire::EventTypeID {
                registry: wire::EntityID { id: registry },
                definition_identifier: 2,
            },
            args: wire::EventArgumentList(Vec::new()),
        }),
    ]);

    let mut data = String::new();
    let mut calls = Vec::new();
    for (index, bytes) in [create, hidden, visible, fail].into_iter().enumerate() {
        let start = 1024 + index * 256;
        let encoded: String = bytes.iter().map(|b| format!("\\{b:02x}")).collect();
        data.push_str(&format!(r#"(data (i32.const {start}) "{encoded}")"#));
        let mut call = String::new();
        for (offset, window) in bytes.windows(8).enumerate() {
            if window == SLOT.to_le_bytes() {
                call.push_str(&format!(
                    "(i64.store (i32.const {}) (global.get $id))",
                    start + offset
                ));
            }
        }
        call.push_str(&format!(
            "(call $submit (i32.const {start}) (i32.const {}))",
            bytes.len()
        ));
        calls.push(call);
    }
    wat::parse_str(format!(
        r#"
        (module
          (import "noodles_v1" "alloc_local_entity" (func $allocate (param i32) (result i32)))
          (import "noodles_v1" "read_input" (func $read (param i32 i32) (result i32)))
          (import "noodles_v1" "read_component" (func $component (param i64 i32 i32 i32) (result i32)))
          (import "noodles_v1" "submit" (func $submit (param i32 i32) (result i32)))
          (memory (export "memory") 1)
          (global $id (mut i64) (i64.const 0))
          {data}
          (func (export "noodles_init") (param i32) (result i32)
            (if (call $allocate (i32.const 512)) (then unreachable))
            (global.set $id (i64.load (i32.const 512)))
            {create})
          (func (export "noodles_on_event") (param $len i32) (result i32)
            (drop (call $read (i32.const 0) (local.get $len)))
            (if (i32.eq (i32.load16_u (i32.const 9)) (i32.const 1))
              (then (drop {fail}) unreachable))
            (if (i32.ne (call $component (i64.const {toggle}) (i32.const {state_type}) (i32.const 600) (i32.const 2)) (i32.const 2))
              (then unreachable))
            (if (i32.ne (i32.load8_u (i32.const 601)) (i32.load8_u (i32.sub (local.get $len) (i32.const 1))))
              (then unreachable))
            (if (result i32) (i32.load8_u (i32.const 601))
              (then {hidden})
              (else {visible})))
        )"#,
        create = calls[0],
        hidden = calls[1],
        visible = calls[2],
        fail = calls[3]
    ))
    .unwrap()
}

#[derive(Resource, Default)]
struct LeakedEvents(usize);

fn id(app: &App, entity: Entity) -> u64 {
    app.world()
        .resource::<N2Entities>()
        .get_live(entity)
        .unwrap()
        .to_bits()
}

fn resolve(app: &App, id: u64) -> Option<Entity> {
    app.world().resource::<N2Entities>().resolve(id)
}

fn local_event(registry: u64, definition_identifier: u16) -> wire::EventTypeID {
    wire::EventTypeID {
        registry: wire::EntityID { id: registry },
        definition_identifier,
    }
}

#[test]
fn wasm_toggle_is_peer_local_and_a_trap_permanently_seals_it() {
    verify_peer_local_toggle(fixture, true);
}

#[test]
#[ignore = "build wasm-guest for wasm32v1-none in release mode first"]
fn rust_guest_toggles_visibility() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("wasm-guest/target/wasm32v1-none/release/noodles_toggle_guest.wasm");
    let wasm = std::fs::read(&path).unwrap_or_else(|error| {
        panic!(
            "could not read {}: {error}. Build the release guest first",
            path.display()
        )
    });
    verify_peer_local_toggle(|_, _, _| wasm, false);
}

fn verify_peer_local_toggle(
    build_guest: impl FnOnce(u64, u64, u64) -> Vec<u8>,
    exercise_trap: bool,
) {
    let root_addr = free_address();
    let relay_addr = free_address();
    let mut root = app(
        N2SessionRole::Bookkeeper,
        N2TransportPlugin::default().with_tcp(root_addr.clone(), "127.0.0.1:0"),
    );
    root.world_mut().resource_mut::<N2CodeSettings>().enabled = false;
    let registry = root
        .world_mut()
        .spawn(N2EventRegistry::new([
            N2EventDefinition::local(0, "toggle"),
            N2EventDefinition::local(1, "trap"),
            N2EventDefinition::local(2, "discarded"),
        ]))
        .id();
    let target = root
        .world_mut()
        .spawn((N2Publish, Visibility::Visible))
        .id();
    root.update();
    let target_id = id(&root, target);
    let registry_id = id(&root, registry);
    let toggle = root
        .world_mut()
        .spawn((
            N2Parameter::peer_local_toggle("Hide", local_event(registry_id, 0)),
            N2ParamDefinition::Wire(wire::ParamDefinitionComponent::Toggle(
                wire::ToggleDefinition,
            )),
            N2ParamState(wire::ParamStateComponent::Toggle(wire::ToggleState {
                value: false,
            })),
        ))
        .id();
    root.update();
    let toggle_id = id(&root, toggle);
    let wasm = build_guest(target_id, registry_id, toggle_id);
    let buffer_bytes = [b"prefix".as_slice(), &wasm, b"suffix"].concat();
    let buffer = root
        .world_mut()
        .run_system_once(move |mut publisher: N2BufferPublisher| {
            publisher
                .provision(
                    N2Buffer::new(buffer_bytes.clone(), BufferClass::Generic)
                        .with_delivery(BufferDelivery::OutOfBand),
                )
                .unwrap()
        })
        .unwrap();
    let code = root
        .world_mut()
        .resource_scope(|world, mut core: Mut<CoreAssets>| {
            core.code
                .provision(
                    &mut world.resource_mut::<Assets<N2CodeAsset>>(),
                    N2CodeAsset::new(buffer, 6, &wasm),
                )
                .unwrap()
        });
    let mut subscriptions = vec![local_event(registry_id, 0)];
    if exercise_trap {
        subscriptions.push(local_event(registry_id, 1));
    }
    let declaration = root
        .world_mut()
        .spawn(N2CodeInstance(wire::CodeInstanceComponent {
            code: wire::CodeAssetID {
                id: wire::AssetID { id: code.raw() },
            },
            bindings: wire::CodeBindingList(vec![
                wire::CodeBinding {
                    name: wire::CodeBindingName(b"target".to_vec()),
                    target: wire::CodeBindingTarget::Entity(wire::EntityID { id: target_id }),
                },
                wire::CodeBinding {
                    name: wire::CodeBindingName(b"toggle".to_vec()),
                    target: wire::CodeBindingTarget::Entity(wire::EntityID { id: toggle_id }),
                },
            ]),
            subscriptions: wire::CodeSubscriptionList(subscriptions),
        }))
        .id();
    root.update();
    let declaration_id = id(&root, declaration);

    let mut viewer = app(
        N2SessionRole::Join {
            parent: N2ParentEndpoint::Tcp { address: root_addr },
        },
        N2TransportPlugin::default().with_tcp(relay_addr.clone(), "127.0.0.1:0"),
    );
    drive_pair_until(&mut root, &mut viewer, |_, viewer| {
        resolve(viewer, declaration_id).is_some_and(|entity| {
            N2CodeStatus::for_entity(viewer.world(), entity) == N2CodeStatus::Running
        })
    });
    let viewer_declaration = resolve(&viewer, declaration_id).unwrap();
    let mut other = app(
        N2SessionRole::Join {
            parent: N2ParentEndpoint::Tcp {
                address: relay_addr,
            },
        },
        N2TransportPlugin::default(),
    );
    other.world_mut().resource_mut::<N2CodeSettings>().enabled = false;
    drive_three_until(&mut root, &mut viewer, &mut other, |_, _, other| {
        other.world().resource::<N2SessionStatus>().phase == N2SessionPhase::Live
    });
    let other_declaration = resolve(&other, declaration_id).unwrap();
    assert!(
        other
            .world()
            .get::<N2CodeInstance>(other_declaration)
            .is_some()
    );
    assert!(
        replicated_asset_handle::<N2CodeAsset>(other.world(), CODE_ASSET_TYPE, code.raw())
            .is_some()
    );
    assert_eq!(
        N2CodeStatus::for_entity(other.world(), other_declaration),
        N2CodeStatus::Inactive
    );

    let viewer_target = resolve(&viewer, target_id).unwrap();
    let other_target = resolve(&other, target_id).unwrap();
    // MinimalPlugins omits Bevy's propagation system. Give both replicas a visible baseline.
    viewer
        .world_mut()
        .entity_mut(viewer_target)
        .insert(InheritedVisibility::VISIBLE);
    other
        .world_mut()
        .entity_mut(other_target)
        .insert(InheritedVisibility::VISIBLE);
    let visible = |app: &App, entity| {
        app.world()
            .get::<InheritedVisibility>(entity)
            .unwrap()
            .get()
    };
    let viewer_toggle = resolve(&viewer, toggle_id).unwrap();
    set_peer_local_toggle(viewer.world_mut(), viewer_toggle, true).unwrap();
    viewer.update();
    other.update();
    assert!(!visible(&viewer, viewer_target));
    assert!(visible(&other, other_target));
    assert_eq!(
        *viewer.world().get::<Visibility>(viewer_target).unwrap(),
        Visibility::Visible
    );
    let other_toggle = resolve(&other, toggle_id).unwrap();
    assert_eq!(
        other
            .world()
            .get::<N2EffectiveParamState>(other_toggle)
            .unwrap()
            .0,
        wire::ParamStateComponent::Toggle(wire::ToggleState { value: false })
    );

    set_peer_local_toggle(viewer.world_mut(), viewer_toggle, false).unwrap();
    viewer.update();
    assert!(visible(&viewer, viewer_target));
    set_peer_local_toggle(viewer.world_mut(), viewer_toggle, true).unwrap();
    viewer.update();
    assert!(!visible(&viewer, viewer_target));

    viewer.world_mut().resource_mut::<N2CodeSettings>().enabled = false;
    viewer.update();
    assert!(visible(&viewer, viewer_target));
    viewer.world_mut().resource_mut::<N2CodeSettings>().enabled = true;
    drive_three_until(&mut root, &mut viewer, &mut other, |_, viewer, _| {
        N2CodeStatus::for_entity(viewer.world(), viewer_declaration) == N2CodeStatus::Running
    });
    if !exercise_trap {
        // The template reads the effective toggle during initialization.
        assert!(!visible(&viewer, viewer_target));
        assert!(visible(&other, other_target));
        return;
    }
    viewer.init_resource::<LeakedEvents>();
    let viewer_registry = resolve(&viewer, registry_id).unwrap();
    viewer.world_mut().entity_mut(viewer_registry).observe(
        |event: On<N2LocalEvent>, mut leaked: ResMut<LeakedEvents>| {
            if event.definition == 2 {
                leaked.0 += 1;
            }
        },
    );
    emit_local(viewer.world_mut(), local_event(registry_id, 1), Vec::new()).unwrap();
    viewer.update();
    assert_eq!(
        N2CodeStatus::for_entity(viewer.world(), viewer_declaration),
        N2CodeStatus::Sealed
    );
    assert!(visible(&viewer, viewer_target));
    viewer.world_mut().resource_mut::<N2CodeSettings>().enabled = false;
    viewer.update();
    viewer.world_mut().resource_mut::<N2CodeSettings>().enabled = true;
    viewer.update();
    assert_eq!(
        N2CodeStatus::for_entity(viewer.world(), viewer_declaration),
        N2CodeStatus::Sealed
    );
    assert_eq!(viewer.world().resource::<LeakedEvents>().0, 0);
}
