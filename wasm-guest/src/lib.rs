#![no_std]

mod abi;

use abi::{EntityId, EventId, INVALID, Reader, Status};

#[derive(Clone, Copy)]
struct Toggle {
    target: EntityId,
    parameter: EntityId,
    event: EventId,
    local_entity: EntityId,
}

// The host serializes callbacks and gives each instance its own memory.
static mut TOGGLE: Option<Toggle> = None;

#[unsafe(no_mangle)]
pub extern "C" fn noodles_init(length: u32) -> Status {
    init(length).map_or_else(|status| status, |()| 0)
}

fn init(length: u32) -> Result<(), Status> {
    let mut scratch = [0; 1024];
    let (target, parameter, event) = bindings(abi::input(length, &mut scratch)?)?;
    let hidden = abi::read_toggle(parameter)?;
    let local_entity = abi::reserve_entity()?;
    abi::create_entity(local_entity)?;
    if hidden {
        abi::set_hidden(local_entity, target, true)?;
    }
    // Only callbacks access this state, and they cannot reenter the guest.
    unsafe {
        TOGGLE = Some(Toggle {
            target,
            parameter,
            event,
            local_entity,
        })
    };
    Ok(())
}

fn bindings(mut input: Reader<'_>) -> Result<(EntityId, EntityId, EventId), Status> {
    let _declaration = input.entity()?;
    let mut target = None;
    let mut parameter = None;
    for _ in 0..input.count()? {
        let length = input.byte()?;
        let name = input.take(usize::from(length))?;
        match input.byte()? {
            0 => {
                let entity = input.entity()?;
                match name {
                    b"target" => target = Some(entity),
                    b"toggle" => parameter = Some(entity),
                    _ => {}
                }
            }
            1 => {
                input.take(12)?;
            } // AssetTypeID followed by AssetID.
            _ => return Err(INVALID),
        }
    }
    if input.count()? != 1 {
        return Err(INVALID);
    }
    let event = input.event()?;
    input.finish()?;
    Ok((target.ok_or(INVALID)?, parameter.ok_or(INVALID)?, event))
}

#[unsafe(no_mangle)]
pub extern "C" fn noodles_on_event(length: u32) -> Status {
    on_event(length).map_or_else(|status| status, |()| 0)
}

fn on_event(length: u32) -> Result<(), Status> {
    // Copy instance state into this callback's stack.
    let toggle = unsafe { TOGGLE }.ok_or(INVALID)?;
    let mut scratch = [0; 64];
    let mut input = abi::input(length, &mut scratch)?;
    if input.byte()? != 1 || input.event()? != toggle.event {
        return Ok(());
    }
    // A Local parameter-change event carries one Any::Bool.
    if input.byte()? != 1 || input.byte()? != 1 || input.byte()? > 1 {
        return Err(INVALID);
    }
    input.finish()?;
    let hidden = abi::read_toggle(toggle.parameter)?;
    abi::set_hidden(toggle.local_entity, toggle.target, hidden)
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    core::arch::wasm32::unreachable()
}
