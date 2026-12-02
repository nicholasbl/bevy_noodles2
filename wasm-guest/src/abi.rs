//! Minimal NOODLES2 ABI v1 helpers for this example.

pub type EntityId = u64;
pub type Status = i32;
pub const INVALID: Status = -1;
pub const LIMIT: Status = -6;

// Core is extension 0. Type IDs put the component identifier in the high word.
const PARAM_STATE: u32 = 29 << 16;
const TOGGLE_STATE: u8 = 2;
const VISIBILITY_OVERRIDE: u32 = 59 << 16;
const CONTENT: u8 = 0;
const CREATE_ENTITIES: u8 = 0;
const MODIFY_COMPONENTS: u8 = 2;
const DELETE_COMPONENTS: u8 = 3;

#[link(wasm_import_module = "noodles_v1")]
unsafe extern "C" {
    fn read_input(dst: *mut u8, capacity: u32) -> Status;
    fn read_component(entity: EntityId, kind: u32, dst: *mut u8, capacity: u32) -> Status;
    fn alloc_local_entity(out_id: *mut EntityId) -> Status;
    fn submit(commands: *const u8, length: u32) -> Status;
}

pub fn input(length: u32, scratch: &mut [u8]) -> Result<Reader<'_>, Status> {
    let bytes = scratch.get_mut(..length as usize).ok_or(LIMIT)?;
    // The host fills this buffer synchronously during the callback.
    let copied = unsafe { read_input(bytes.as_mut_ptr(), length) };
    if copied != length as i32 {
        return Err(if copied < 0 { copied } else { INVALID });
    }
    Ok(Reader(bytes))
}

pub fn reserve_entity() -> Result<EntityId, Status> {
    let mut entity = 0;
    // The host writes a little-endian ID into this eight-byte slot.
    let status = unsafe { alloc_local_entity(&mut entity) };
    if status == 0 { Ok(entity) } else { Err(status) }
}

pub fn read_toggle(entity: EntityId) -> Result<bool, Status> {
    let mut bytes = [0; 2];
    // ParamState::Toggle is one discriminant byte followed by a boolean.
    let copied = unsafe { read_component(entity, PARAM_STATE, bytes.as_mut_ptr(), 2) };
    match (copied, bytes) {
        (2, [TOGGLE_STATE, 0]) => Ok(false),
        (2, [TOGGLE_STATE, 1]) => Ok(true),
        (status, _) if status < 0 => Err(status),
        _ => Err(INVALID),
    }
}

pub fn create_entity(entity: EntityId) -> Result<(), Status> {
    let mut command = Command::new(CREATE_ENTITIES);
    command.push(1_u32.to_le_bytes());
    command.push(entity.to_le_bytes());
    command.submit()
}

pub fn set_hidden(entity: EntityId, target: EntityId, hidden: bool) -> Result<(), Status> {
    let mut command = Command::new(if hidden {
        MODIFY_COMPONENTS
    } else {
        DELETE_COMPONENTS
    });
    command.push(VISIBILITY_OVERRIDE.to_le_bytes());
    command.push(1_u32.to_le_bytes());
    if hidden {
        command.push(16_u32.to_le_bytes()); // EntityID followed by the target EntityID.
    }
    command.push(entity.to_le_bytes());
    if hidden {
        command.push(target.to_le_bytes());
    }
    command.submit()
}

struct Command {
    bytes: [u8; 34],
    len: usize,
}

impl Command {
    fn new(content_tag: u8) -> Self {
        let mut command = Self {
            bytes: [0; 34],
            len: 0,
        };
        command.push(1_u32.to_le_bytes()); // One CodeCommand in the list.
        command.push([CONTENT, content_tag]);
        command
    }

    fn push<const N: usize>(&mut self, bytes: [u8; N]) {
        self.bytes[self.len..self.len + N].copy_from_slice(&bytes);
        self.len += N;
    }

    fn submit(&self) -> Result<(), Status> {
        // The host copies the packet before returning.
        let status = unsafe { submit(self.bytes.as_ptr(), self.len as u32) };
        if status == 0 { Ok(()) } else { Err(status) }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct EventId {
    registry: EntityId,
    definition: u16,
}

pub struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    pub fn take(&mut self, length: usize) -> Result<&'a [u8], Status> {
        let (head, tail) = self.0.split_at_checked(length).ok_or(INVALID)?;
        self.0 = tail;
        Ok(head)
    }

    pub fn byte(&mut self) -> Result<u8, Status> {
        Ok(self.take(1)?[0])
    }

    pub fn count(&mut self) -> Result<u16, Status> {
        Ok(u16::from_le_bytes(
            self.take(2)?.try_into().map_err(|_| INVALID)?,
        ))
    }

    pub fn entity(&mut self) -> Result<EntityId, Status> {
        Ok(EntityId::from_le_bytes(
            self.take(8)?.try_into().map_err(|_| INVALID)?,
        ))
    }

    pub fn event(&mut self) -> Result<EventId, Status> {
        Ok(EventId {
            registry: self.entity()?,
            definition: self.count()?,
        })
    }

    pub fn finish(self) -> Result<(), Status> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(INVALID)
        }
    }
}
