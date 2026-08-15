//! Per-invocation system context: read the snapshot, stage mutations.
//! All accessors are typed; component/event ids resolve through the
//! registration type-map.

use wecs_protocol::{read_f32, read_u32, read_u64, MutationBuilder, ProtocolError, SnapshotView};

use crate::{comp_id, encoded, event_id, ComponentData, EventData};

/// One writable column: its index in the snapshot and its slot in the staged
/// write-back row.
#[derive(Clone, Copy)]
struct WritableCol {
    snap_idx: usize,
    staged_idx: usize,
}

/// One global (singleton) component delivered in the aux block.
#[derive(Clone, Copy)]
struct SingletonSlot {
    comp: u32,
    entity: u64,
    offset: usize,
    size: usize,
}

/// One reusable staging slot per writable column: `used` marks it staged for
/// the current row; the buffer keeps its capacity across rows, so steady-state
/// row writes allocate nothing.
#[derive(Default)]
struct StagedCell {
    buf: Vec<u8>,
    used: bool,
}

/// Everything a system handler can do during one invocation.
pub struct SystemCtx<'a> {
    snap: SnapshotView<'a>,
    globals: Vec<SingletonSlot>,
    out: MutationBuilder,
    writable: Vec<WritableCol>,
    staged: Vec<StagedCell>,
}

impl<'a> SystemCtx<'a> {
    pub(crate) fn parse(input: &'a [u8]) -> Result<Self, ProtocolError> {
        let snap = SnapshotView::parse(input)?;
        let mut writable = Vec::new();
        let mut writable_pairs = Vec::new();
        for (i, col) in snap.cols().iter().enumerate() {
            if col.writable {
                writable.push(WritableCol { snap_idx: i, staged_idx: writable_pairs.len() });
                writable_pairs.push((col.comp, col.size));
            }
        }
        let staged = (0..writable.len()).map(|_| StagedCell::default()).collect();
        let out = MutationBuilder::new(&writable_pairs);

        // aux = dt:f32 frame:u64 nglobals:u32 { comp:u32 entity:u64 size:u32 bytes }*
        let mut globals = Vec::new();
        let aux = snap.aux;
        if aux.len() >= 16 {
            let n = read_u32(&aux[12..]) as usize;
            let mut off = 16usize;
            for _ in 0..n {
                if off + 16 > aux.len() {
                    break;
                }
                let comp = read_u32(&aux[off..]);
                let entity = read_u64(&aux[off + 4..]);
                let size = read_u32(&aux[off + 12..]) as usize;
                off += 16;
                if off + size > aux.len() {
                    break;
                }
                globals.push(SingletonSlot { comp, entity, offset: off, size });
                off += size;
            }
        }

        Ok(Self { snap, globals, out, writable, staged })
    }

    pub(crate) fn empty_output() -> Vec<u8> {
        MutationBuilder::new(&[]).finish()
    }

    pub(crate) fn finish(self) -> Vec<u8> {
        self.out.finish()
    }

    /// Frame delta time in seconds.
    pub fn dt(&self) -> f32 {
        read_f32(self.snap.aux)
    }

    /// Monotonic frame counter.
    pub fn frame(&self) -> u64 {
        read_u64(&self.snap.aux[4..])
    }

    /// Number of entities in this snapshot.
    pub fn len(&self) -> usize {
        self.snap.count() as usize
    }

    pub fn is_empty(&self) -> bool {
        self.snap.count() == 0
    }

    /// Events of the subscribed type delivered to this run.
    pub fn events<E: EventData>(&self) -> impl Iterator<Item = E> + '_ {
        let id = event_id::<E>();
        let block = self.snap.events.iter().find(|b| b.event == id).copied();
        (0..block.map_or(0, |b| b.count as usize))
            .map(move |i| E::decode(block.expect("checked above").payload(i)))
    }

    /// Read the declared global (singleton) instance of `C`. `None` if no
    /// entity currently carries it.
    pub fn global<C: ComponentData>(&self) -> Option<C> {
        let id = comp_id::<C>();
        let slot = self.globals.iter().find(|s| s.comp == id)?;
        Some(C::decode(&self.snap.aux[slot.offset..slot.offset + slot.size]))
    }

    /// Entity currently carrying the global instance of `C`.
    pub fn global_entity<C: ComponentData>(&self) -> Option<u64> {
        let id = comp_id::<C>();
        self.globals.iter().find(|s| s.comp == id).map(|s| s.entity)
    }

    /// Write the global instance of `C` back to its entity. No-op if the
    /// singleton was not present this tick.
    pub fn set_global<C: ComponentData>(&mut self, value: C) {
        if let Some(entity) = self.global_entity::<C>() {
            self.out.insert(entity, comp_id::<C>(), &encoded(&value));
        }
    }

    /// Read-modify-write helper for a global component.
    pub fn update_global<C: ComponentData>(&mut self, f: impl FnOnce(&mut C)) {
        if let Some(mut v) = self.global::<C>() {
            f(&mut v);
            self.set_global(v);
        }
    }

    /// Emit an event (visible to subscribed systems this frame and the next).
    pub fn emit<E: EventData>(&mut self, event: E) {
        let mut bytes = Vec::new();
        event.encode(&mut bytes);
        self.out.emit(event_id::<E>(), &bytes);
    }

    /// Stage a component insert on an entity (applied after this system runs).
    pub fn insert<C: ComponentData>(&mut self, entity: u64, value: C) {
        self.out.insert(entity, comp_id::<C>(), &encoded(&value));
    }

    /// Stage a component removal.
    pub fn remove<C: ComponentData>(&mut self, entity: u64) {
        self.out.remove(entity, comp_id::<C>());
    }

    /// Stage an entity despawn.
    pub fn despawn(&mut self, entity: u64) {
        self.out.despawn(entity);
    }

    /// Iterate the matched entities. Mutations staged through [`Row`] are
    /// written back only for rows that actually changed.
    pub fn for_each(&mut self, mut f: impl FnMut(&mut Row<'_, 'a>)) {
        let count = self.snap.count() as usize;
        for i in 0..count {
            for s in &mut self.staged {
                s.used = false;
            }
            let mut row = Row {
                index: i,
                entity: self.snap.entity(i),
                snap: &self.snap,
                out: &mut self.out,
                writable: &self.writable,
                staged: &mut self.staged,
                modified: false,
                despawned: false,
            };
            f(&mut row);
            row.commit();
        }
    }
}

/// One matched entity during [`SystemCtx::for_each`].
pub struct Row<'r, 'a> {
    index: usize,
    entity: u64,
    snap: &'r SnapshotView<'a>,
    out: &'r mut MutationBuilder,
    writable: &'r [WritableCol],
    staged: &'r mut Vec<StagedCell>,
    modified: bool,
    despawned: bool,
}

impl Row<'_, '_> {
    /// Entity id (bits).
    pub fn entity(&self) -> u64 {
        self.entity
    }

    /// Read component `C`. Panics if `C` was not declared in the system query
    /// (a programming error in the mod).
    pub fn get<C: ComponentData>(&self) -> C {
        let id = comp_id::<C>();
        let idx = self
            .snap
            .col_index(id)
            .unwrap_or_else(|| panic!("component `{}` not in this system's query", C::NAME));
        // Reads-after-writes observe the staged value.
        if let Some(w) = self.writable.iter().find(|w| w.snap_idx == idx)
            && self.staged[w.staged_idx].used
        {
            return C::decode(&self.staged[w.staged_idx].buf);
        }
        C::decode(self.snap.cell(self.index, idx))
    }

    /// Stage a new value for writable component `C`. Panics if the system did
    /// not declare write access to `C`.
    pub fn set<C: ComponentData>(&mut self, value: C) {
        let id = comp_id::<C>();
        let idx = self
            .snap
            .col_index(id)
            .unwrap_or_else(|| panic!("component `{}` not in this system's query", C::NAME));
        let w = self
            .writable
            .iter()
            .find(|w| w.snap_idx == idx)
            .unwrap_or_else(|| panic!("component `{}` is not writable here", C::NAME));
        let cell = &mut self.staged[w.staged_idx];
        cell.buf.clear();
        value.encode(&mut cell.buf);
        cell.used = true;
        self.modified = true;
    }

    /// Despawn this entity (suppresses any staged write-back for it).
    pub fn despawn(&mut self) {
        self.despawned = true;
    }

    /// Emit an event from within row iteration.
    pub fn emit<E: EventData>(&mut self, event: E) {
        let mut bytes = Vec::new();
        event.encode(&mut bytes);
        self.out.emit(event_id::<E>(), &bytes);
    }

    fn commit(self) {
        if self.despawned {
            self.out.despawn(self.entity);
            return;
        }
        if !self.modified {
            return;
        }
        self.out.begin_row(self.entity);
        for w in self.writable {
            let cell = &self.staged[w.staged_idx];
            if cell.used {
                self.out.push_col(&cell.buf);
            } else {
                self.out.push_col(self.snap.cell(self.index, w.snap_idx));
            }
        }
    }
}
