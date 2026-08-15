//! Validates and applies a guest mutation buffer to the world.

use std::ptr::NonNull;

use bevy_ecs::change_detection::DetectChangesMut;
use bevy_ecs::component::ComponentId;
use bevy_ecs::entity::Entity;
use bevy_ecs::ptr::OwningPtr;
use bevy_ecs::world::World;

use wecs_protocol::{MutationView, BLOB_SIZE};

use crate::error::HostError;
use crate::events::DynEventQueues;
use crate::registry::{GuestComponentId, GuestEventId, Registry, SystemSpec};

/// Apply one system's mutation buffer. Everything in the buffer is untrusted:
/// ids, sizes and write access are validated before any world mutation.
pub(crate) fn apply(
    world: &mut World,
    registry: &Registry,
    spec: &SystemSpec,
    buf: &[u8],
) -> Result<(), HostError> {
    let m = MutationView::parse(buf)?;

    // --- validate write-back columns against the system's declared access ---
    let mut cols: Vec<(ComponentId, u32)> = Vec::with_capacity(m.cols().len());
    for desc in m.cols() {
        let gid = GuestComponentId(desc.comp);
        let def = registry.component(gid)?;
        if def.size != desc.size {
            return Err(HostError::SizeMismatch {
                comp: desc.comp,
                expected: def.size,
                got: desc.size,
            });
        }
        let declared = spec.terms.iter().any(|t| t.comp == gid && t.writable);
        if !declared {
            return Err(HostError::WriteDenied { system: spec.name.clone(), comp: desc.comp });
        }
        cols.push((def.id, def.size));
    }

    // --- write-back rows ---
    for i in 0..m.count() as usize {
        let Some(entity) = Entity::try_from_bits(m.entity(i)) else { continue };
        let Ok(mut ent) = world.get_entity_mut(entity) else { continue };
        for (ci, (id, size)) in cols.iter().enumerate() {
            let src = m.cell(i, ci);
            if let Ok(mut dst) = ent.get_mut_by_id(*id) {
                if *size == BLOB_SIZE {
                    // SAFETY: blob components are stored as `Vec<u8>`.
                    let vec = unsafe { &mut *(dst.as_mut().as_ptr() as *mut Vec<u8>) };
                    vec.clear();
                    vec.extend_from_slice(src);
                } else {
                    // SAFETY: exactly `size` bytes of POD storage (validated).
                    unsafe {
                        std::ptr::copy_nonoverlapping(
                            src.as_ptr(),
                            dst.as_mut().as_ptr(),
                            *size as usize,
                        );
                    }
                }
                dst.set_changed();
            }
        }
    }

    // A system may insert/remove a component only if it owns it or declared
    // write access to it (query term or singleton). Spawning new entities is
    // unrestricted; mutating existing ones is not.
    let may_write = |comp: GuestComponentId| -> Result<(), HostError> {
        let def = registry.component(comp)?;
        let declared = spec.terms.iter().chain(&spec.singletons).any(|t| t.comp == comp && t.writable);
        if def.owner == spec.owner || declared {
            Ok(())
        } else {
            Err(HostError::WriteDenied { system: spec.name.clone(), comp: comp.0 })
        }
    };

    // --- inserts ---
    for ins in &m.inserts {
        may_write(GuestComponentId(ins.comp))?;
        let def = registry.component(GuestComponentId(ins.comp))?;
        if !def.is_blob() && ins.bytes.len() != def.size as usize {
            return Err(HostError::SizeMismatch {
                comp: ins.comp,
                expected: def.size,
                got: ins.bytes.len() as u32,
            });
        }
        let Some(entity) = Entity::try_from_bits(ins.entity) else { continue };
        let Ok(mut ent) = world.get_entity_mut(entity) else { continue };
        if def.is_blob() {
            OwningPtr::make(ins.bytes.to_vec(), |ptr| {
                // SAFETY: ptr owns a valid `Vec<u8>` matching the blob
                // descriptor's layout and drop fn (replaces + drops any
                // previous value).
                unsafe { ent.insert_by_id(def.id, ptr) };
            });
        } else {
            let mut tmp = ins.bytes.to_vec();
            // SAFETY: exactly `def.size` bytes, align 1, POD, no drop.
            unsafe {
                let ptr = OwningPtr::new(NonNull::new_unchecked(tmp.as_mut_ptr()));
                ent.insert_by_id(def.id, ptr);
            }
        }
    }

    // --- removes ---
    for &(bits, comp) in &m.removes {
        may_write(GuestComponentId(comp))?;
        let def = registry.component(GuestComponentId(comp))?;
        let Some(entity) = Entity::try_from_bits(bits) else { continue };
        let Ok(mut ent) = world.get_entity_mut(entity) else { continue };
        ent.remove_by_id(def.id);
    }

    // --- despawns ---
    for &bits in &m.despawns {
        if let Some(e) = Entity::try_from_bits(bits) {
            world.despawn(e);
        }
    }

    // --- emitted events ---
    if !m.emits.is_empty() {
        let mut queues = world.resource_mut::<DynEventQueues>();
        for emit in &m.emits {
            let gid = GuestEventId(emit.event);
            let def = registry.event(gid)?;
            if emit.bytes.len() != def.size as usize {
                return Err(HostError::SizeMismatch {
                    comp: emit.event,
                    expected: def.size,
                    got: emit.bytes.len() as u32,
                });
            }
            queues.emit(gid, emit.bytes);
        }
    }

    Ok(())
}
