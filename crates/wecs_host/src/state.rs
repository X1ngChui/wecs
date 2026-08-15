//! Per-mod wasm store data: WASI context, mod identity, handles to the shared
//! registry / asset router, and a scoped pointer to the bevy `World`.

use std::alloc::Layout;
use std::ptr::NonNull;
use std::sync::{Arc, Mutex};

use bevy_ecs::component::{ComponentCloneBehavior, ComponentDescriptor, StorageType};
use bevy_ecs::entity::Entity;
use bevy_ecs::ptr::OwningPtr;
use bevy_ecs::world::World;
use wasmtime::Store;

use wecs_protocol::BLOB_SIZE;

use crate::assets::AssetRouter;
use crate::error::HostError;
use crate::events::DynEventQueues;
use crate::registry::{GuestComponentId, Registry};
use crate::wit::wecs::host::ecs as wit_ecs;

/// A world pointer that asserts `Send`.
///
/// SAFETY: the pointer is installed and dereferenced only on the thread
/// driving the wasm store, for the duration of a single guest call; it never
/// actually crosses threads. The wrapper exists because wasmtime's linker
/// requires store data to be `Send`.
struct WorldPtr(NonNull<World>);
unsafe impl Send for WorldPtr {}

pub(crate) struct HostState {
    wasi: wasmtime_wasi::WasiCtx,
    table: wasmtime_wasi::ResourceTable,
    /// This mod's index in load order (stamped on everything it registers).
    mod_index: usize,
    /// This mod's id (namespace prefix).
    mod_id: String,
    registry: Arc<Mutex<Registry>>,
    assets: Arc<AssetRouter>,
    /// Mod ids this mod may read assets from (capability-derived).
    asset_scope: std::collections::HashSet<String>,
    /// Wasm memory/table growth limits, wired via `Store::limiter`.
    limits: wasmtime::StoreLimits,
    /// Epoch ticks granted per guest call (see the watchdog in `bridge`).
    pub(crate) call_deadline_ticks: u64,
    /// Only `Some` while a guest call is in flight (see [`with_world`]).
    world: Option<WorldPtr>,
}

impl HostState {
    pub(crate) fn new(
        mod_index: usize,
        mod_id: String,
        registry: Arc<Mutex<Registry>>,
        assets: Arc<AssetRouter>,
        asset_scope: std::collections::HashSet<String>,
        memory_cap_bytes: usize,
        call_deadline_ticks: u64,
    ) -> Self {
        Self {
            // Mods get stdout/stderr so `println!` works for debugging; no
            // other WASI capability is granted by default.
            wasi: wasmtime_wasi::WasiCtxBuilder::new()
                .inherit_stdout()
                .inherit_stderr()
                .build(),
            table: wasmtime_wasi::ResourceTable::new(),
            mod_index,
            mod_id,
            registry,
            assets,
            asset_scope,
            limits: wasmtime::StoreLimitsBuilder::new()
                .memory_size(memory_cap_bytes)
                .build(),
            call_deadline_ticks,
            world: None,
        }
    }

    pub(crate) fn limits_mut(&mut self) -> &mut wasmtime::StoreLimits {
        &mut self.limits
    }

    /// The world, if a guest call is currently in flight.
    fn world_mut(&mut self) -> wasmtime::Result<&mut World> {
        // SAFETY: the pointer is installed by `with_world` for exactly the
        // duration of one guest call, during which the host does not touch the
        // `World` through any other path; execution is single-threaded.
        self.world
            .as_mut()
            .map(|p| unsafe { p.0.as_mut() })
            .ok_or_else(|| wasmtime::Error::msg("host import called outside a guest call"))
    }

    fn registry(&self) -> Arc<Mutex<Registry>> {
        Arc::clone(&self.registry)
    }
}

impl wasmtime_wasi::WasiView for HostState {
    fn ctx(&mut self) -> wasmtime_wasi::WasiCtxView<'_> {
        wasmtime_wasi::WasiCtxView { ctx: &mut self.wasi, table: &mut self.table }
    }
}

/// Run `f` (which performs guest calls on `store`) with the world pointer
/// installed in the store's data.
///
/// Traps surface as `Err` from the guest call, so the pointer is always
/// cleared on the way out; a host panic unwinds past this, but then the store
/// is dropped with the process/frame anyway.
pub(crate) fn with_world<R>(
    store: &mut Store<HostState>,
    world: &mut World,
    f: impl FnOnce(&mut Store<HostState>) -> R,
) -> R {
    store.data_mut().world = Some(WorldPtr(NonNull::from(&mut *world)));
    let r = f(store);
    store.data_mut().world = None;
    r
}

fn err(e: HostError) -> wasmtime::Error {
    wasmtime::Error::msg(e.to_string())
}

impl wit_ecs::Host for HostState {
    fn register_component(&mut self, name: String, size: u32) -> wasmtime::Result<u32> {
        let full_name = format!("{}::{name}", self.mod_id);
        let registry = self.registry();
        let mut reg = registry.lock().expect("registry mutex poisoned");
        if reg.sealed {
            return Err(err(HostError::RegistrationSealed("register-component")));
        }
        // Hot reload: the bevy-side component already exists; hand back its id
        // so world state survives.
        if let Some(existing) = reg.existing_component(&full_name, size).map_err(err)? {
            return Ok(existing);
        }
        // Two storage shapes:
        // - POD: raw bytes of the declared size, align 1, no drop;
        // - blob (`size == BLOB_SIZE`): a real `Vec<u8>` holding serialized
        //   bytes, with a drop fn so the allocation is freed on despawn.
        let descriptor = if size == BLOB_SIZE {
            /// SAFETY contract of `ComponentDescriptor`: called with a pointer
            /// to a valid `Vec<u8>` that is being dropped in place.
            unsafe fn drop_blob(ptr: bevy_ecs::ptr::OwningPtr<'_>) {
                unsafe { ptr.drop_as::<Vec<u8>>() }
            }
            // SAFETY: layout/drop match the stored `Vec<u8>`.
            unsafe {
                ComponentDescriptor::new_with_layout(
                    full_name.clone(),
                    StorageType::Table,
                    Layout::new::<Vec<u8>>(),
                    Some(drop_blob),
                    true,
                    ComponentCloneBehavior::Default,
                    None,
                )
            }
        } else {
            let layout = Layout::from_size_align(size as usize, 1)
                .map_err(|e| wasmtime::Error::msg(format!("bad component layout: {e}")))?;
            // SAFETY: layout matches the actual storage; no drop needed.
            unsafe {
                ComponentDescriptor::new_with_layout(
                    full_name.clone(),
                    StorageType::Table,
                    layout,
                    None,
                    true,
                    ComponentCloneBehavior::Default,
                    None,
                )
            }
        };
        let mod_index = self.mod_index;
        let id = self.world_mut()?.register_component_with_descriptor(descriptor);
        reg.add_component(full_name, id, size, mod_index).map_err(err)
    }

    fn import_component(&mut self, full_name: String, size: u32) -> wasmtime::Result<u32> {
        let registry = self.registry();
        let reg = registry.lock().expect("registry mutex poisoned");
        let id = reg
            .component_by_name(&full_name)
            .ok_or_else(|| err(HostError::NameNotFound(full_name.clone())))?;
        let def = reg.component(id).map_err(err)?;
        if def.size != size {
            return Err(err(HostError::SizeMismatch {
                comp: id.0,
                expected: def.size,
                got: size,
            }));
        }
        Ok(id.0)
    }

    fn try_import_component(
        &mut self,
        full_name: String,
        size: u32,
    ) -> wasmtime::Result<Option<u32>> {
        let registry = self.registry();
        let reg = registry.lock().expect("registry mutex poisoned");
        let Some(id) = reg.component_by_name(&full_name) else {
            return Ok(None);
        };
        let def = reg.component(id).map_err(err)?;
        if def.size != size {
            return Err(err(HostError::SizeMismatch {
                comp: id.0,
                expected: def.size,
                got: size,
            }));
        }
        Ok(Some(id.0))
    }

    fn register_event(&mut self, name: String, size: u32) -> wasmtime::Result<u32> {
        let full_name = format!("{}::{name}", self.mod_id);
        let registry = self.registry();
        let mut reg = registry.lock().expect("registry mutex poisoned");
        if reg.sealed {
            return Err(err(HostError::RegistrationSealed("register-event")));
        }
        if size == 0 {
            return Err(wasmtime::Error::msg("zero-sized events are not supported"));
        }
        // Hot reload: keep the existing queue and id.
        if let Some(existing) = reg.existing_event(&full_name, size).map_err(err)? {
            return Ok(existing);
        }
        let mod_index = self.mod_index;
        self.world_mut()?.resource_mut::<DynEventQueues>().add_type(size);
        reg.add_event(full_name, size, mod_index).map_err(err)
    }

    fn import_event(&mut self, full_name: String, size: u32) -> wasmtime::Result<u32> {
        let registry = self.registry();
        let reg = registry.lock().expect("registry mutex poisoned");
        let id = reg
            .event_by_name(&full_name)
            .ok_or_else(|| err(HostError::NameNotFound(full_name.clone())))?;
        let def = reg.event(id).map_err(err)?;
        if def.size != size {
            return Err(err(HostError::SizeMismatch {
                comp: id.0,
                expected: def.size,
                got: size,
            }));
        }
        Ok(id.0)
    }

    fn register_system(&mut self, desc: wit_ecs::SystemDesc) -> wasmtime::Result<()> {
        let registry = self.registry();
        let mut reg = registry.lock().expect("registry mutex poisoned");
        if reg.sealed {
            return Err(err(HostError::RegistrationSealed("register-system")));
        }
        let spec = reg.convert_system(self.mod_index, desc).map_err(err)?;
        reg.systems.push(spec);
        Ok(())
    }

    fn spawn_batch(
        &mut self,
        count: u32,
        columns: Vec<wit_ecs::SpawnColumn>,
    ) -> wasmtime::Result<Vec<u64>> {
        /// Parsed spawn column: bevy id, blob flag, per-entity byte ranges.
        type SpawnColInfo = (bevy_ecs::component::ComponentId, bool, Vec<(usize, usize)>);
        let registry = self.registry();
        // POD columns are packed `count * size`; blob columns are `count`
        // length-prefixed entries.
        let mut infos: Vec<SpawnColInfo> = Vec::with_capacity(columns.len());
        {
            let reg = registry.lock().expect("registry mutex poisoned");
            for col in &columns {
                let def = reg.component(GuestComponentId(col.comp)).map_err(err)?;
                let bad = || {
                    err(HostError::BadSpawnColumn {
                        comp: col.comp,
                        count,
                        size: def.size,
                        got: col.data.len(),
                    })
                };
                let mut cells = Vec::with_capacity(count as usize);
                if def.is_blob() {
                    let mut off = 0usize;
                    for _ in 0..count {
                        let end = off.checked_add(4).filter(|e| *e <= col.data.len());
                        let Some(end) = end else { return Err(bad()) };
                        let len = u32::from_le_bytes(
                            col.data[off..end].try_into().expect("length checked"),
                        ) as usize;
                        off = end;
                        if off + len > col.data.len() {
                            return Err(bad());
                        }
                        cells.push((off, len));
                        off += len;
                    }
                    if off != col.data.len() {
                        return Err(bad());
                    }
                } else {
                    let sz = def.size as usize;
                    if col.data.len() != count as usize * sz {
                        return Err(bad());
                    }
                    for i in 0..count as usize {
                        cells.push((i * sz, sz));
                    }
                }
                infos.push((def.id, def.is_blob(), cells));
            }
        }

        let world = self.world_mut()?;
        let mut out = Vec::with_capacity(count as usize);
        for i in 0..count as usize {
            let mut e = world.spawn_empty();
            for (ci, col) in columns.iter().enumerate() {
                let (id, is_blob, ref cells) = infos[ci];
                let (off, len) = cells[i];
                let bytes = &col.data[off..off + len];
                if is_blob {
                    // The component IS a Vec<u8>; move a fresh one in.
                    OwningPtr::make(bytes.to_vec(), |ptr| {
                        // SAFETY: ptr owns a valid `Vec<u8>` matching the
                        // blob descriptor's layout and drop fn.
                        unsafe { e.insert_by_id(id, ptr) };
                    });
                } else {
                    let mut tmp = bytes.to_vec();
                    // SAFETY: `tmp` holds exactly the declared byte size
                    // (align 1, POD, no drop).
                    unsafe {
                        let ptr = OwningPtr::new(NonNull::new_unchecked(tmp.as_mut_ptr()));
                        e.insert_by_id(id, ptr);
                    }
                }
            }
            out.push(e.id().to_bits());
        }
        Ok(out)
    }

    fn despawn_batch(&mut self, entities: Vec<u64>) -> wasmtime::Result<()> {
        let world = self.world_mut()?;
        for bits in entities {
            if let Some(e) = Entity::try_from_bits(bits) {
                world.despawn(e);
            }
        }
        Ok(())
    }

    fn read_asset(&mut self, url: String) -> wasmtime::Result<Option<Vec<u8>>> {
        // Capability check: a mod may only read from mods in its declared
        // scope (itself + direct dependencies with `filesystem = "own-assets"`,
        // nothing with `filesystem = "none"`). Violations trap.
        let target = url
            .strip_prefix("mod://")
            .and_then(|r| r.split_once('/'))
            .map(|(id, _)| id)
            .ok_or_else(|| err(HostError::AssetUrl(url.clone())))?;
        if !self.asset_scope.contains(target) {
            return Err(wasmtime::Error::msg(format!(
                "capability violation: mod `{}` may not read assets of `{target}`",
                self.mod_id
            )));
        }
        self.assets.read(&url).map_err(err)
    }
}
