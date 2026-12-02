use super::{BUFFER_TAG, Buffer, GuestData, LocalEntity, MAX_LOCAL_CONTENT};
use crate::generated::{self as wire, Any, JawRead, JawWrite};
use bevy::ecs::error::Result;

pub(super) const INVALID: i32 = -1;
pub(super) const DENIED: i32 = -3;
pub(super) const LIMIT: i32 = -6;

pub(super) fn take<'a>(bytes: &mut &'a [u8], len: usize) -> Result<&'a [u8]> {
    let (head, tail) = bytes
        .split_at_checked(len)
        .ok_or("truncated guest command")?;
    *bytes = tail;
    Ok(head)
}

fn sized_bytes<'a>(bytes: &mut &'a [u8]) -> Result<&'a [u8]> {
    let len = u32::jaw_read(bytes)? as usize;
    take(bytes, len)
}

fn bounded_count(bytes: &mut &[u8], minimum_size: usize) -> Result<usize> {
    let count = u32::jaw_read(bytes)? as usize;
    if count > MAX_LOCAL_CONTENT || count > bytes.len() / minimum_size {
        return Err("guest command count exceeds its payload or limit".into());
    }
    Ok(count)
}

fn any(bytes: &mut &[u8], depth: u8) -> Result<Any> {
    if depth > 16 {
        return Err("guest event argument nesting exceeds the limit".into());
    }
    Ok(match bytes.first().ok_or("missing guest event argument")? {
        5 | 8 => {
            let tag = u8::jaw_read(bytes)?;
            let raw = sized_bytes(bytes)?.to_vec();
            if tag == 5 {
                Any::String(wire::AnyString(raw))
            } else {
                Any::Bytes(wire::AnyBytes(raw))
            }
        }
        6 => {
            take(bytes, 1)?;
            let count = bounded_count(bytes, 1)?;
            let values = (0..count)
                .map(|_| any(bytes, depth + 1))
                .collect::<Result<_>>()?;
            Any::Array(wire::AnyArray(values))
        }
        7 => {
            take(bytes, 1)?;
            Any::Map(any_map(bytes, depth)?)
        }
        _ => Any::jaw_read(bytes)?,
    })
}

fn any_map(bytes: &mut &[u8], depth: u8) -> Result<wire::AnyMap> {
    let count = bounded_count(bytes, 2)?;
    let values = (0..count)
        .map(|_| {
            let key = if bytes.first() == Some(&0) {
                take(bytes, 1)?;
                wire::AnyKey::String(wire::AnyString(sized_bytes(bytes)?.to_vec()))
            } else {
                wire::AnyKey::jaw_read(bytes)?
            };
            Ok(wire::AnyKeyPair {
                key,
                value: any(bytes, depth + 1)?,
            })
        })
        .collect::<Result<_>>()?;
    Ok(wire::AnyMap(values))
}

pub(super) fn apply(state: &mut GuestData, mut bytes: &[u8]) -> Result<()> {
    let count = bounded_count(&mut bytes, 1)?;
    for _ in 0..count {
        match u8::jaw_read(&mut bytes)? {
            0 => apply_content(state, &mut bytes)?,
            tag @ (1 | 2) => {
                if state.events.len() >= MAX_LOCAL_CONTENT {
                    return Err("guest event limit exceeded".into());
                }
                let event_type = wire::EventTypeID::jaw_read(&mut bytes)?;
                let count = u8::jaw_read(&mut bytes)?;
                let args = wire::EventArgumentList(
                    (0..count)
                        .map(|_| any(&mut bytes, 0))
                        .collect::<Result<_>>()?,
                );
                let scope = if tag == 1 {
                    wire::EventScopeValue::Local
                } else {
                    wire::EventScopeValue::Broadcast
                };
                if state
                    .event_scopes
                    .get(&(event_type.registry.id, event_type.definition_identifier))
                    != Some(&scope)
                    || (tag == 2 && !crate::event::shared_arguments(&args.0))
                {
                    return Err("guest event denied".into());
                }
                state.events.push(if tag == 1 {
                    wire::CodeEventInput::Local(wire::LocalEvent { event_type, args })
                } else {
                    wire::CodeEventInput::Broadcast(wire::EventMessage {
                        source: wire::NodeID { id: state.node },
                        event_type,
                        args,
                    })
                });
            }
            _ => return Err("unknown guest command".into()),
        }
    }
    if !bytes.is_empty() {
        return Err("trailing bytes in guest commands".into());
    }
    Ok(())
}

fn apply_content(state: &mut GuestData, bytes: &mut &[u8]) -> Result<()> {
    match u8::jaw_read(bytes)? {
        tag @ (0 | 1) => {
            let count = bounded_count(bytes, 8)?;
            for _ in 0..count {
                let id = u64::jaw_read(bytes)?;
                if tag == 0 && state.staged.entity_reservations.remove(&id) {
                    state.staged.entities.insert(id, LocalEntity::default());
                } else if tag != 1 || state.staged.entities.remove(&id).is_none() {
                    return Err(
                        "guest entity operation lacks an owned reservation or entity".into(),
                    );
                }
            }
        }
        tag @ (2 | 3) => {
            let kind = wire::ComponentTypeID::jaw_read(bytes)?;
            if kind.extension.id != wire::EXTENSION_CORE {
                return Err("guest component type is unsupported".into());
            }
            let kind = kind.identifier;
            if !matches!(
                kind,
                wire::CORE_COMP_VISIBILITY_OVERRIDE
                    | wire::CORE_COMP_NAME
                    | wire::CORE_COMP_ANY_STATE
            ) {
                return Err("guest component type is unsupported".into());
            }
            let count = bounded_count(bytes, 8)?;
            let mut content = if tag == 2 {
                sized_bytes(bytes)?
            } else {
                take(bytes, count * 8)?
            };
            for _ in 0..count {
                let id = u64::jaw_read(&mut content)?;
                let before = content;
                if tag == 2 {
                    match kind {
                        wire::CORE_COMP_VISIBILITY_OVERRIDE => {
                            let target = wire::VisibilityOverrideComponent::jaw_read(&mut content)?
                                .target
                                .id;
                            if !state.bound_entities.contains(&target)
                                && !state.staged.entities.contains_key(&target)
                            {
                                return Err(
                                    "guest visibility override target is outside its bindings"
                                        .into(),
                                );
                            }
                        }
                        wire::CORE_COMP_NAME => {
                            let len = u16::jaw_read(&mut content)? as usize;
                            std::str::from_utf8(take(&mut content, len)?)?;
                        }
                        wire::CORE_COMP_ANY_STATE => {
                            let len = u16::jaw_read(&mut content)? as usize;
                            if std::str::from_utf8(take(&mut content, len)?)?.is_empty() {
                                return Err("empty guest AnyState schema".into());
                            }
                            any_map(&mut content, 0)?;
                        }
                        _ => unreachable!(),
                    }
                }
                let entity = state
                    .staged
                    .entities
                    .get_mut(&id)
                    .ok_or("guest does not own the component target")?;
                if tag == 2 {
                    entity
                        .components
                        .insert(kind, before[..before.len() - content.len()].to_vec());
                } else {
                    entity.components.remove(&kind);
                }
            }
            if !content.is_empty() {
                return Err("trailing bytes in guest component records".into());
            }
        }
        tag @ (4 | 5) => {
            let asset = wire::AnAsset::jaw_read(bytes)?;
            if asset.asset_type.extension.id != wire::EXTENSION_CORE
                || asset.asset_type.identifier != BUFFER_TAG
            {
                return Err("guest asset type is unsupported".into());
            }
            let id = asset.asset_id.id;
            if tag == 4 {
                let payload = sized_bytes(bytes)?;
                let mut view = payload;
                wire::BufferAssetFlags::jaw_read(&mut view)?;
                if u8::jaw_read(&mut view)? != 0 {
                    return Err("guest buffers must use inline content".into());
                }
                let content = sized_bytes(&mut view)?;
                if !view.is_empty()
                    || (!state.staged.buffers.contains_key(&id)
                        && !state.staged.buffer_reservations.remove(&id))
                {
                    return Err("invalid or unreserved guest buffer".into());
                }
                state.staged.buffers.insert(
                    id,
                    Buffer {
                        payload: bytes::Bytes::copy_from_slice(payload),
                        bytes: bytes::Bytes::copy_from_slice(content),
                    },
                );
            } else if state.staged.buffers.remove(&id).is_none() {
                return Err("guest does not own the buffer".into());
            }
        }
        _ => return Err("unknown guest content operation".into()),
    }
    if state.staged.byte_len() > super::MAX_PRIVATE_BYTES {
        return Err("guest private content exceeds the byte limit".into());
    }
    Ok(())
}

pub(super) fn encode(value: &impl JawWrite) -> Result<Vec<u8>> {
    Ok(crate::peer::encode_limited(
        value,
        super::MAX_PRIVATE_BYTES,
    )?)
}
