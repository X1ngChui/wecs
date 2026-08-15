//! Builds the per-system snapshot buffer (host -> guest).

use bevy_ecs::entity::Entity;
use bevy_ecs::query::QueryState;
use bevy_ecs::world::EntityRef;
use bevy_ecs::world::World;

use wecs_protocol::{SnapshotBuilder, BLOB_SIZE};

use crate::bridge::{FrameClock, SystemRunState};
use crate::error::HostError;
use crate::events::DynEventQueues;
use crate::registry::{Registry, SystemSpec};

/// Frame globals delivered in the snapshot's aux section:
/// ```text
/// dt:f32  frame:u64  nsingletons:u32
/// { comp:u32  entity:u64  size:u32  bytes[size] } * nsingletons
/// ```
fn build_aux(world: &World, st: &mut SystemRunState, clock: &FrameClock) -> Vec<u8> {
    let mut aux = Vec::with_capacity(16);
    aux.extend_from_slice(&clock.dt.to_le_bytes());
    aux.extend_from_slice(&clock.frame.to_le_bytes());

    let count_pos = aux.len();
    aux.extend_from_slice(&0u32.to_le_bytes());
    let mut count = 0u32;

    // A singleton is the first entity carrying the component; the entity id
    // travels with it so the guest's write-back can target it.
    let mut singletons = std::mem::take(&mut st.singletons);
    for s in &mut singletons {
        let Some(entity) = s.query.iter(world).next() else { continue };
        let Ok(ptr) = world.entity(entity).get_by_id(s.comp_id) else { continue };
        // SAFETY: POD components are raw bytes of the registered size; blob
        // components are a `Vec<u8>` of serialized bytes.
        let bytes: &[u8] = unsafe {
            if s.size == BLOB_SIZE {
                (*(ptr.as_ptr() as *const Vec<u8>)).as_slice()
            } else {
                std::slice::from_raw_parts(ptr.as_ptr(), s.size as usize)
            }
        };
        aux.extend_from_slice(&s.guest_comp.to_le_bytes());
        aux.extend_from_slice(&entity.to_bits().to_le_bytes());
        aux.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        aux.extend_from_slice(bytes);
        count += 1;
    }
    st.singletons = singletons;

    aux[count_pos..count_pos + 4].copy_from_slice(&count.to_le_bytes());
    aux
}

/// Build the snapshot for one system run. Also advances the system's event
/// cursors (events are considered delivered once packed).
pub(crate) fn build(
    world: &World,
    registry: &Registry,
    spec: &SystemSpec,
    st: &mut SystemRunState,
    clock: &FrameClock,
) -> Result<Vec<u8>, HostError> {
    let aux = build_aux(world, st, clock);
    let mut b = SnapshotBuilder::new(&aux);

    // --- events ---
    let queues = world.resource::<DynEventQueues>();
    let mut payload = Vec::new();
    for (i, &ev) in spec.events_read.iter().enumerate() {
        payload.clear();
        let def = registry.event(ev)?;
        let count = queues.queue(ev).read_since(st.event_cursors[i], &mut payload);
        st.event_cursors[i] = queues.end(ev);
        b.event_block(ev.0, def.size, count as u32, &payload);
    }

    // --- columns & rows (metadata precomputed at load time) ---
    let mut rows = b.columns(&st.cols);

    let row_size: usize = st
        .comp_ids
        .iter()
        .map(|(_, sz)| if *sz == BLOB_SIZE as usize { 32 } else { *sz })
        .sum();
    rows.reserve_rows(st.last_rows, row_size);

    let this_run = world.read_change_tick();
    let last_run = st.last_run;
    let changed_ids = std::mem::take(&mut st.changed_ids);
    let comp_ids = std::mem::take(&mut st.comp_ids);

    let mut count = 0usize;
    if let Some(query) = st.query.as_mut() {
        for entity_ref in query.iter(world) {
            // `Changed` filters: include the row only if at least one watched
            // component changed since this system last ran.
            if !changed_ids.is_empty() {
                let hit = changed_ids.iter().any(|id| {
                    entity_ref
                        .get_change_ticks_by_id(*id)
                        .is_some_and(|ticks| ticks.is_changed(last_run, this_run))
                });
                if !hit {
                    continue;
                }
            }

            rows.begin_row(entity_ref.id().to_bits());
            for (id, sz) in &comp_ids {
                let ptr = entity_ref
                    .get_by_id(*id)
                    .expect("query with() guarantees component presence");
                // SAFETY: POD components are raw bytes of the declared size;
                // blob components are a `Vec<u8>` of serialized bytes.
                let bytes: &[u8] = unsafe {
                    if *sz == BLOB_SIZE as usize {
                        (*(ptr.as_ptr() as *const Vec<u8>)).as_slice()
                    } else {
                        std::slice::from_raw_parts(ptr.as_ptr(), *sz)
                    }
                };
                rows.push_col(bytes);
            }
            count += 1;
        }
    }
    st.changed_ids = changed_ids;
    st.comp_ids = comp_ids;
    st.last_rows = count;
    Ok(rows.finish())
}

/// Build the cached dynamic query for a system, if it has any terms/filters.
pub(crate) fn build_query(
    world: &mut World,
    registry: &Registry,
    spec: &SystemSpec,
) -> Result<Option<QueryState<EntityRef<'static>, ()>>, HostError> {
    if spec.terms.is_empty() && spec.with.is_empty() {
        return Ok(None);
    }
    let mut required = Vec::new();
    for t in &spec.terms {
        required.push(registry.component(t.comp)?.id);
    }
    for c in &spec.with {
        required.push(registry.component(*c)?.id);
    }
    let mut excluded = Vec::new();
    for c in &spec.without {
        excluded.push(registry.component(*c)?.id);
    }

    let mut qb = bevy_ecs::prelude::QueryBuilder::<EntityRef>::new(world);
    for id in required {
        qb.with_id(id);
    }
    for id in excluded {
        qb.without_id(id);
    }
    Ok(Some(qb.build()))
}

/// Cached lookup state for one declared singleton component.
pub(crate) struct SingletonState {
    pub(crate) guest_comp: u32,
    pub(crate) comp_id: bevy_ecs::component::ComponentId,
    pub(crate) size: u32,
    pub(crate) query: QueryState<Entity, ()>,
}

pub(crate) fn build_singletons(
    world: &mut World,
    registry: &Registry,
    spec: &SystemSpec,
) -> Result<Vec<SingletonState>, HostError> {
    spec.singletons
        .iter()
        .map(|term| {
            let def = registry.component(term.comp)?;
            let mut qb = bevy_ecs::prelude::QueryBuilder::<Entity>::new(world);
            qb.with_id(def.id);
            Ok(SingletonState {
                guest_comp: term.comp.0,
                comp_id: def.id,
                size: def.size,
                query: qb.build(),
            })
        })
        .collect()
}
