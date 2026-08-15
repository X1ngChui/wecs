//! The Schedule Bridge: loads mod packages into a `bevy_app::App`, turns
//! registered mod systems into bevy systems, and drives the wasm runtimes.
//!
//! Two entry points:
//! - [`install_mods_from_dir`] / [`install_mods`] install into an app you own
//!   (e.g. one with `DefaultPlugins` for a graphical game shell);
//! - [`ModHost`] wraps a bare `App` for headless use (demo/bench/tests).
//!
//! Sandboxing (M3): epoch-based time budgets, memory caps, capability-derived
//! asset scopes, per-mod quarantine on trap/violation, transactional reload.

use std::alloc::Layout;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bevy_app::{App, First, Last, Startup, Update};
use bevy_ecs::change_detection::Tick;
use bevy_ecs::component::{ComponentCloneBehavior, ComponentDescriptor, StorageType};
use bevy_ecs::prelude::{Resource, SystemSet};
use bevy_ecs::query::QueryState;
use bevy_ecs::schedule::{IntoScheduleConfigs, Schedule, ScheduleLabel, Schedules};
use bevy_ecs::world::World;
use wasmtime::component::{Component, HasSelf, Linker};
use wasmtime::{Config, Engine, Store};
use wecs_manifest::{resolve_load_order, FilesystemCapability, ModManifest};

use crate::assets::AssetRouter;
use crate::error::HostError;
use crate::events::{advance_events, DynEventQueues};
use crate::registry::{ModSchedule, SystemSpec, ENGINE_OWNER};
use crate::savegame::{RestoreReport, SaveFile};
use crate::snapshot;
use crate::state::{with_world, HostState};
use crate::wit::WecsMod;
use crate::{apply, Registry};

/// Version of the `wecs:host` WIT world this host implements; checked against
/// each manifest's `[engine] api` requirement.
pub fn engine_api() -> semver::Version {
    semver::Version::new(0, 5, 0)
}

/// Host-driven fixed-timestep schedule, run from [`frame_tick`] so it works
/// under any app runner (bevy_time is not a dependency here).
#[derive(ScheduleLabel, Debug, Clone, PartialEq, Eq, Hash)]
pub struct ModFixedUpdate;

/// Dynamically created system set, one per mod system, so `before`/`after`
/// constraints between mod systems translate to bevy set ordering.
#[derive(SystemSet, Debug, Clone, PartialEq, Eq, Hash)]
pub struct ModSet(pub String);

/// The `First`-schedule system that advances the frame counter and runs the
/// fixed-timestep schedule. Set [`FrameClock::dt`] before it (`.before(WecsTick)`).
#[derive(SystemSet, Debug, Clone, PartialEq, Eq, Hash)]
pub struct WecsTick;

/// Frame globals delivered to every mod system (snapshot aux section).
/// The app owner writes `dt` each frame; the host writes `frame`.
#[derive(Resource, Debug, Clone, Copy)]
pub struct FrameClock {
    pub dt: f32,
    pub frame: u64,
}

/// Shared registry handle; lets an engine shell look up mod/builtin component
/// ids for native systems.
#[derive(Resource, Clone)]
pub struct SharedRegistry(pub Arc<Mutex<Registry>>);

/// Freezes the mod simulation while true: no mod system runs, the frame
/// counter and fixed-timestep accumulator stand still, and pending events
/// are not advanced (so nothing is lost across the freeze). Engine shells
/// set this while a modal UI — e.g. the loadout menu — is open.
#[derive(Resource, Debug, Clone, Copy, Default)]
pub struct SimPaused(pub bool);

/// Per-system host-side run state, including precomputed column metadata so
/// the per-frame path does no registry lookups or descriptor rebuilding.
pub(crate) struct SystemRunState {
    pub(crate) query: Option<QueryState<bevy_ecs::world::EntityRef<'static>, ()>>,
    /// World change tick when this system last ran (for `changed` filters).
    pub(crate) last_run: Tick,
    /// One cursor per subscribed event type (parallel to `spec.events_read`).
    pub(crate) event_cursors: Vec<u64>,
    /// Snapshot column descriptors (parallel to `spec.terms`).
    pub(crate) cols: Vec<wecs_protocol::ColumnDesc>,
    /// bevy component id + size per term (parallel to `spec.terms`).
    pub(crate) comp_ids: Vec<(bevy_ecs::component::ComponentId, usize)>,
    /// bevy component ids watched by `changed` filters.
    pub(crate) changed_ids: Vec<bevy_ecs::component::ComponentId>,
    /// Cached lookups for declared singleton components.
    pub(crate) singletons: Vec<crate::snapshot::SingletonState>,
    /// Row count of the previous run (capacity hint for the next snapshot).
    pub(crate) last_rows: usize,
    pub(crate) stats: SystemStats,
}

/// Accumulated phase timings for one mod system.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemStats {
    pub runs: u64,
    pub snapshot_ns: u64,
    pub call_ns: u64,
    pub apply_ns: u64,
}

impl SystemStats {
    pub fn total_avg_us(&self) -> f64 {
        if self.runs == 0 {
            return 0.0;
        }
        (self.snapshot_ns + self.call_ns + self.apply_ns) as f64 / self.runs as f64 / 1e3
    }
}

#[derive(Resource)]
struct ModSystems(Vec<SystemRunState>);

/// One wasm runtime per loaded mod, stored as a non-send world resource and
/// taken out for the duration of each mod system run.
struct ModRuntime {
    store: Store<HostState>,
    bindings: WecsMod,
    /// `Some(reason)` once the mod has been quarantined; its systems are
    /// skipped from then on. Cleared by a successful hot reload.
    quarantined: Option<String>,
    /// User-controlled switch (mod loadout UI). Disabled mods stay loaded and
    /// registered but none of their systems run; see [`set_mod_enabled`].
    enabled: bool,
}

struct ModRuntimes(Vec<ModRuntime>);

/// A component the engine itself defines and mods may `import-component`.
#[derive(Debug, Clone)]
pub struct BuiltinComponent {
    /// Full name, conventionally `engine::<Name>`.
    pub name: String,
    pub size: u32,
}

impl BuiltinComponent {
    pub fn new(name: impl Into<String>, size: u32) -> Self {
        Self { name: name.into(), size }
    }
}

/// Configuration for loading mods.
#[derive(Debug, Clone, Default)]
pub struct ModHostConfig {
    /// Opaque per-mod blobs passed to `init`, keyed by mod id.
    pub init_blobs: HashMap<String, Vec<u8>>,
    /// Fixed timestep in seconds for `fixed-update` systems (default 1/60).
    pub fixed_dt: Option<f32>,
    /// Wall-clock budget for a single guest call before it is trapped
    /// (default 200 ms). Granularity is a quarter of the budget.
    pub call_budget_ms: Option<u64>,
    /// Wasm linear-memory cap per mod (default 256 MiB).
    pub memory_cap_mb: Option<usize>,
    /// Engine-defined components registered before any mod loads.
    pub builtins: Vec<BuiltinComponent>,
}

/// Epoch ticks granted per guest call; the watchdog ticks every
/// `budget / EPOCH_TICKS_PER_CALL`, so a call traps within budget..2*budget.
const EPOCH_TICKS_PER_CALL: u64 = 4;

/// Everything needed to (re)instantiate mods, kept in the world so reload and
/// save/restore work on an app the host does not own.
struct ModLoader {
    engine: Engine,
    linker: Linker<HostState>,
    registry: Arc<Mutex<Registry>>,
    assets: Arc<AssetRouter>,
    manifests: Vec<ModManifest>,
    init_blobs: HashMap<String, Vec<u8>>,
    memory_cap_bytes: usize,
    fixed_dt: f32,
    fixed_acc: f32,
    has_fixed: bool,
    watchdog_stop: Arc<AtomicBool>,
    watchdog: Option<std::thread::JoinHandle<()>>,
}

impl Drop for ModLoader {
    fn drop(&mut self) {
        self.watchdog_stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.watchdog.take() {
            let _ = handle.join();
        }
    }
}

impl ModLoader {
    /// Create a store + instance for one mod and run its `init`.
    fn instantiate_mod(&self, index: usize, world: &mut World) -> Result<ModRuntime, HostError> {
        let manifest = &self.manifests[index];
        let component = Component::from_file(&self.engine, &manifest.wasm)
            .map_err(HostError::wasm(manifest.wasm.to_string_lossy().into_owned()))?;

        // Capability -> asset scope: own assets + direct dependencies.
        let asset_scope: HashSet<String> = match manifest.capabilities.filesystem {
            FilesystemCapability::None => HashSet::new(),
            FilesystemCapability::OwnAssets => std::iter::once(manifest.id.clone())
                .chain(manifest.dependencies.keys().cloned())
                .collect(),
        };

        let mut store = Store::new(
            &self.engine,
            HostState::new(
                index,
                manifest.id.clone(),
                self.registry.clone(),
                self.assets.clone(),
                asset_scope,
                self.memory_cap_bytes,
                EPOCH_TICKS_PER_CALL,
            ),
        );
        store.limiter(|s| s.limits_mut());
        // Generous budget for load-time work (guest setup, asset parsing,
        // spawning): 100x the per-call budget.
        store.set_epoch_deadline(EPOCH_TICKS_PER_CALL * 100);

        let bindings = WecsMod::instantiate(&mut store, &component, &self.linker)
            .map_err(HostError::wasm(format!("instantiate {}", manifest.id)))?;

        let blob = self.init_blobs.get(&manifest.id).cloned().unwrap_or_default();
        with_world(&mut store, world, |store| bindings.call_init(&mut *store, &blob))
            .map_err(HostError::wasm(format!("init {}", manifest.id)))?;

        Ok(ModRuntime { store, bindings, quarantined: None, enabled: true })
    }
}

// ---------------- installation ----------------

/// Scan `dir` for mod packages (subdirectories containing `mod.toml`), resolve
/// dependencies, and install them into `app`.
pub fn install_mods_from_dir(
    app: &mut App,
    dir: impl AsRef<Path>,
    config: ModHostConfig,
) -> Result<(), HostError> {
    let dir = dir.as_ref();
    let mut manifests = Vec::new();
    let entries = std::fs::read_dir(dir).map_err(|source| {
        HostError::Manifest(wecs_manifest::ManifestError::Io { path: dir.to_path_buf(), source })
    })?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() && path.join("mod.toml").is_file() {
            manifests.push(ModManifest::load(&path)?);
        }
    }
    if manifests.is_empty() {
        return Err(HostError::NoMods(dir.to_path_buf()));
    }
    install_mods(app, manifests, config)
}

/// Install an explicit set of mod packages into `app` (dependency-resolved
/// here). The app gains the mod systems, the wasm runtimes and the host's
/// per-frame driver system.
pub fn install_mods(
    app: &mut App,
    manifests: Vec<ModManifest>,
    config: ModHostConfig,
) -> Result<(), HostError> {
    let order = resolve_load_order(&manifests, &engine_api())?;
    let manifests: Vec<ModManifest> = order.into_iter().map(|i| manifests[i].clone()).collect();

    app.insert_resource(DynEventQueues::default());
    app.insert_resource(FrameClock { dt: 0.0, frame: 0 });
    app.init_resource::<SimPaused>();
    app.add_systems(
        Last,
        advance_events.run_if(|p: bevy_ecs::system::Res<SimPaused>| !p.0),
    );
    app.add_systems(First, frame_tick.in_set(WecsTick));

    let registry = Arc::new(Mutex::new(Registry::new(
        manifests.iter().map(|m| m.id.clone()).collect(),
    )));
    let assets = Arc::new(AssetRouter::new(
        manifests.iter().map(|m| (m.id.clone(), m.assets.clone())),
    ));

    // --- engine-defined components, visible to every mod via import ---
    {
        let mut reg = registry.lock().expect("registry mutex poisoned");
        for builtin in &config.builtins {
            let layout = Layout::from_size_align(builtin.size as usize, 1)
                .map_err(|_| HostError::UnknownComponent(builtin.size))?;
            // SAFETY: raw byte storage matching the declared layout, no drop.
            let descriptor = unsafe {
                ComponentDescriptor::new_with_layout(
                    builtin.name.clone(),
                    StorageType::Table,
                    layout,
                    None,
                    true,
                    ComponentCloneBehavior::Default,
                    None,
                )
            };
            let id = app.world_mut().register_component_with_descriptor(descriptor);
            reg.add_component(builtin.name.clone(), id, builtin.size, ENGINE_OWNER)?;
        }
    }

    // --- wasmtime setup (engine + linker shared by all mods) ---
    let mut engine_config = Config::new();
    engine_config.wasm_component_model(true);
    engine_config.epoch_interruption(true);
    let engine = Engine::new(&engine_config).map_err(HostError::wasm("engine"))?;
    let mut linker = Linker::<HostState>::new(&engine);
    wasmtime_wasi::p2::add_to_linker_sync(&mut linker).map_err(HostError::wasm("wasi linker"))?;
    WecsMod::add_to_linker::<_, HasSelf<_>>(&mut linker, |s| s)
        .map_err(HostError::wasm("wecs linker"))?;

    // --- watchdog: ticks the epoch so runaway guest calls trap ---
    let budget = Duration::from_millis(config.call_budget_ms.unwrap_or(200));
    let tick_period = (budget / EPOCH_TICKS_PER_CALL as u32).max(Duration::from_millis(1));
    let watchdog_stop = Arc::new(AtomicBool::new(false));
    let watchdog = {
        let engine = engine.clone();
        let stop = Arc::clone(&watchdog_stop);
        std::thread::Builder::new()
            .name("wecs-epoch".into())
            .spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    std::thread::sleep(tick_period);
                    engine.increment_epoch();
                }
            })
            .expect("failed to spawn watchdog thread")
    };

    let loader = ModLoader {
        engine,
        linker,
        registry: registry.clone(),
        assets,
        manifests,
        init_blobs: config.init_blobs,
        memory_cap_bytes: config.memory_cap_mb.unwrap_or(256) * 1024 * 1024,
        fixed_dt: config.fixed_dt.unwrap_or(1.0 / 60.0),
        fixed_acc: 0.0,
        has_fixed: false,
        watchdog_stop,
        watchdog: Some(watchdog),
    };

    // --- instantiate + init each mod in dependency order ---
    let mut runtimes = Vec::with_capacity(loader.manifests.len());
    for index in 0..loader.manifests.len() {
        runtimes.push(loader.instantiate_mod(index, app.world_mut())?);
    }
    {
        let mut reg = registry.lock().expect("registry mutex poisoned");
        reg.end_load();
        reg.validate_ordering()?;
    }

    let mut loader = loader;
    loader.has_fixed = wire_systems(app, &registry)?;
    app.insert_resource(SharedRegistry(registry));
    app.world_mut().insert_non_send(ModRuntimes(runtimes));
    app.world_mut().insert_non_send(loader);
    Ok(())
}

/// Build per-system run state and insert exclusive systems + ordering sets
/// into the bevy schedules. Returns whether any fixed-update system exists.
fn wire_systems(app: &mut App, registry: &Arc<Mutex<Registry>>) -> Result<bool, HostError> {
    let reg = registry.lock().expect("registry mutex poisoned");
    let mut has_fixed = false;

    let current_tick = app.world_mut().change_tick();
    let mut states = Vec::with_capacity(reg.systems.len());
    for spec in &reg.systems {
        has_fixed |= spec.schedule == ModSchedule::FixedUpdate;
        let cols = spec
            .terms
            .iter()
            .map(|t| {
                reg.component(t.comp).map(|def| wecs_protocol::ColumnDesc {
                    comp: t.comp.0,
                    size: def.size,
                    writable: t.writable,
                })
            })
            .collect::<Result<_, _>>()?;
        let comp_ids = spec
            .terms
            .iter()
            .map(|t| reg.component(t.comp).map(|def| (def.id, def.size as usize)))
            .collect::<Result<_, _>>()?;
        let changed_ids = spec
            .changed
            .iter()
            .map(|c| reg.component(*c).map(|def| def.id))
            .collect::<Result<_, _>>()?;
        // Event cursors start at "now": no replay of pre-(re)load events.
        let event_cursors = {
            let queues = app.world().resource::<DynEventQueues>();
            spec.events_read.iter().map(|&ev| queues.end(ev)).collect()
        };
        states.push(SystemRunState {
            query: snapshot::build_query(app.world_mut(), &reg, spec)?,
            singletons: snapshot::build_singletons(app.world_mut(), &reg, spec)?,
            last_run: current_tick,
            event_cursors,
            cols,
            comp_ids,
            changed_ids,
            last_rows: 0,
            stats: SystemStats::default(),
        });
    }

    for (index, spec) in reg.systems.iter().enumerate() {
        match spec.schedule {
            ModSchedule::Startup => add_system(app, Startup, index, spec),
            ModSchedule::Update => add_system(app, Update, index, spec),
            ModSchedule::FixedUpdate => add_system(app, ModFixedUpdate, index, spec),
        }
    }
    app.insert_resource(ModSystems(states));
    Ok(has_fixed)
}

fn add_system(app: &mut App, label: impl ScheduleLabel + Clone, index: usize, spec: &SystemSpec) {
    let name = spec.name.clone();
    let runner = move |world: &mut World| {
        if let Err(e) = drive_mod_system(world, index) {
            // Internal host errors only; guest failures quarantine instead.
            eprintln!("[wecs] internal error driving `{name}`: {e}");
        }
    };
    app.add_systems(label.clone(), runner.in_set(ModSet(spec.name.clone())));
    for after in &spec.after {
        app.configure_sets(label.clone(), ModSet(spec.name.clone()).after(ModSet(after.clone())));
    }
    for before in &spec.before {
        app.configure_sets(
            label.clone(),
            ModSet(spec.name.clone()).before(ModSet(before.clone())),
        );
    }
}

/// `First`-schedule driver: advances the frame counter and runs the
/// fixed-timestep schedule as many times as `FrameClock::dt` allows.
pub fn frame_tick(world: &mut World) {
    if world.get_resource::<SimPaused>().is_some_and(|p| p.0) {
        return;
    }
    let Some(loader) = world.remove_non_send::<ModLoader>() else { return };
    let mut loader = loader;

    let clock = *world.resource::<FrameClock>();
    let frame = clock.frame + 1;
    world.resource_mut::<FrameClock>().frame = frame;

    if loader.has_fixed {
        loader.fixed_acc += clock.dt;
        // Cap catch-up so a long stall cannot spiral into a freeze.
        let max_steps = 8;
        let mut steps = 0;
        while loader.fixed_acc >= loader.fixed_dt && steps < max_steps {
            loader.fixed_acc -= loader.fixed_dt;
            steps += 1;
            world.insert_resource(FrameClock { dt: loader.fixed_dt, frame });
            world.run_schedule(ModFixedUpdate);
        }
        if steps == max_steps {
            loader.fixed_acc = 0.0;
        }
        world.insert_resource(FrameClock { dt: clock.dt, frame });
    }

    world.insert_non_send(loader);
}

// ---------------- app-level operations ----------------

/// Manifests of the loaded mods, in load order.
pub fn mod_manifests(world: &World) -> Vec<ModManifest> {
    world
        .get_non_send::<ModLoader>()
        .map(|l| l.manifests.clone())
        .unwrap_or_default()
}

/// Per-mod status for UIs: `(id, enabled, quarantine reason)`.
pub fn mod_states(world: &World) -> Vec<(String, bool, Option<String>)> {
    let (Some(loader), Some(runtimes)) =
        (world.get_non_send::<ModLoader>(), world.get_non_send::<ModRuntimes>())
    else {
        return Vec::new();
    };
    loader
        .manifests
        .iter()
        .zip(&runtimes.0)
        .map(|(m, rt)| (m.id.clone(), rt.enabled, rt.quarantined.clone()))
        .collect()
}

/// Enable or disable a loaded mod at runtime.
///
/// Disabling stops all of the mod's systems and despawns every entity carrying
/// at least one component the mod owns (which is why mods should stamp an
/// ownership marker on everything they spawn). Enabling re-runs the mod's
/// `Startup` systems, so it can rebuild its world state from scratch — the
/// same path a fresh session takes.
pub fn set_mod_enabled(world: &mut World, mod_id: &str, enabled: bool) -> Result<(), HostError> {
    let index = {
        let loader = world.get_non_send::<ModLoader>().ok_or(HostError::RuntimeMissing)?;
        loader
            .manifests
            .iter()
            .position(|m| m.id == mod_id)
            .ok_or_else(|| HostError::UnknownSystem(mod_id.to_owned()))?
    };

    let was_enabled = {
        let mut runtimes =
            world.remove_non_send::<ModRuntimes>().ok_or(HostError::RuntimeMissing)?;
        let was = runtimes.0[index].enabled;
        runtimes.0[index].enabled = enabled;
        world.insert_non_send(ModRuntimes(runtimes.0));
        was
    };
    if was_enabled == enabled {
        return Ok(());
    }

    let registry = world.resource::<SharedRegistry>().clone().0;
    if !enabled {
        // Despawn everything the mod owns.
        let owned: Vec<bevy_ecs::component::ComponentId> = {
            let reg = registry.lock().expect("registry mutex poisoned");
            reg.components
                .iter()
                .filter(|c| c.owner == index)
                .map(|c| c.id)
                .collect()
        };
        let mut doomed: std::collections::BTreeSet<bevy_ecs::entity::Entity> = Default::default();
        for id in owned {
            let mut qb = bevy_ecs::prelude::QueryBuilder::<bevy_ecs::entity::Entity>::new(world);
            qb.with_id(id);
            let mut qs = qb.build();
            doomed.extend(qs.iter(world));
        }
        for e in doomed {
            world.despawn(e);
        }
    } else {
        // Re-run the mod's Startup systems so it can respawn its state.
        let startup: Vec<usize> = {
            let reg = registry.lock().expect("registry mutex poisoned");
            reg.systems
                .iter()
                .enumerate()
                .filter(|(_, s)| s.owner == index && s.schedule == ModSchedule::Startup)
                .map(|(i, _)| i)
                .collect()
        };
        for i in startup {
            drive_mod_system(world, i)?;
        }
    }
    Ok(())
}

/// Quarantined mods as `(mod id, reason)`.
pub fn quarantined_mods(world: &World) -> Vec<(String, String)> {
    let (Some(loader), Some(runtimes)) =
        (world.get_non_send::<ModLoader>(), world.get_non_send::<ModRuntimes>())
    else {
        return Vec::new();
    };
    loader
        .manifests
        .iter()
        .zip(&runtimes.0)
        .filter_map(|(m, rt)| rt.quarantined.as_ref().map(|r| (m.id.clone(), r.clone())))
        .collect()
}

/// Per-system accumulated phase timings, as `(full name, stats)`.
pub fn mod_stats(world: &World) -> Vec<(String, SystemStats)> {
    let Some(shared) = world.get_resource::<SharedRegistry>() else { return Vec::new() };
    let names: Vec<String> = {
        let reg = shared.0.lock().expect("registry mutex poisoned");
        reg.systems.iter().map(|s| s.name.clone()).collect()
    };
    let systems = world.resource::<ModSystems>();
    names.into_iter().zip(systems.0.iter().map(|s| s.stats)).collect()
}

/// Hot reload: re-instantiate every mod from its (possibly rebuilt) component
/// file, replay registration, and rewire schedules. World state — including
/// all mod components — survives; quarantines are cleared.
///
/// Transactional: if any mod fails to compile/instantiate/init, the old
/// runtimes, registry and schedule wiring stay in place and the session keeps
/// running on the previous code.
pub fn reload_mods(app: &mut App) -> Result<Duration, HostError> {
    let start = Instant::now();
    let loader = app.world_mut().remove_non_send::<ModLoader>().ok_or(HostError::RuntimeMissing)?;
    let registry = loader.registry.clone();

    let backup = registry.lock().expect("registry mutex poisoned").clone();
    // Keep the old instances alive until the new generation is complete.
    let old_runtimes = app.world_mut().remove_non_send::<ModRuntimes>();
    registry.lock().expect("registry mutex poisoned").begin_reload();

    let built: Result<Vec<ModRuntime>, HostError> = (0..loader.manifests.len())
        .map(|index| loader.instantiate_mod(index, app.world_mut()))
        .collect::<Result<Vec<_>, _>>()
        .and_then(|runtimes| {
            let mut reg = registry.lock().expect("registry mutex poisoned");
            reg.end_load();
            reg.validate_ordering()?;
            Ok(runtimes)
        });

    match built {
        Ok(runtimes) => {
            drop(old_runtimes);
            {
                let world = app.world_mut();
                let mut schedules = world.resource_mut::<Schedules>();
                // Startup already ran (and will not run again); replaced only
                // to drop stale closures. Update/fixed get rebuilt.
                schedules.insert(Schedule::new(Startup));
                schedules.insert(Schedule::new(Update));
                schedules.insert(Schedule::new(ModFixedUpdate));
            }
            let mut loader = loader;
            loader.has_fixed = wire_systems(app, &registry)?;
            app.world_mut().insert_non_send(ModRuntimes(runtimes));
            app.world_mut().insert_non_send(loader);
            Ok(start.elapsed())
        }
        Err(e) => {
            // Roll back: old registry content, old instances, untouched
            // schedules and run states. (Components/event queues created by
            // the failed init remain in the world as inert orphans.)
            *registry.lock().expect("registry mutex poisoned") = backup;
            if let Some(old) = old_runtimes {
                app.world_mut().insert_non_send(old);
            }
            app.world_mut().insert_non_send(loader);
            Err(e)
        }
    }
}

/// Snapshot every dynamic component in the world into a savegame.
pub fn save_world(world: &mut World) -> SaveFile {
    let shared = world.resource::<SharedRegistry>().clone();
    let reg = shared.0.lock().expect("registry mutex poisoned");
    let components: Vec<(String, u32)> =
        reg.components.iter().map(|c| (c.name.clone(), c.size)).collect();

    let mut per_entity: std::collections::BTreeMap<
        bevy_ecs::entity::Entity,
        Vec<(u32, Vec<u8>)>,
    > = Default::default();
    for (idx, def) in reg.components.iter().enumerate() {
        let mut qb = bevy_ecs::prelude::QueryBuilder::<bevy_ecs::entity::Entity>::new(world);
        qb.with_id(def.id);
        let mut qs = qb.build();
        let entities: Vec<_> = qs.iter(world).collect();
        for e in entities {
            let ptr = world.entity(e).get_by_id(def.id).expect("query guarantees");
            // SAFETY: POD components are raw bytes of the registered size;
            // blob components are a `Vec<u8>` of serialized bytes.
            let bytes = unsafe {
                if def.is_blob() {
                    (*(ptr.as_ptr() as *const Vec<u8>)).clone()
                } else {
                    std::slice::from_raw_parts(ptr.as_ptr(), def.size as usize).to_vec()
                }
            };
            per_entity.entry(e).or_default().push((idx as u32, bytes));
        }
    }

    SaveFile {
        components,
        entities: per_entity.into_iter().map(|(e, comps)| (e.to_bits(), comps)).collect(),
    }
}

/// Replace all dynamic-component entities in the world with the contents of
/// `save`. Size mismatches invoke the owning mod's `migrate-component` hook;
/// unknown components are skipped. Entity ids are NOT preserved.
pub fn restore_world(world: &mut World, save: &SaveFile) -> Result<RestoreReport, HostError> {
    enum Slot {
        Direct(bevy_ecs::component::ComponentId, u32),
        Migrate {
            comp: bevy_ecs::component::ComponentId,
            size: u32,
            owner: usize,
            name: String,
        },
        Unknown,
    }

    let shared = world.resource::<SharedRegistry>().clone();
    let slots: Vec<Slot> = {
        let reg = shared.0.lock().expect("registry mutex poisoned");
        save.components
            .iter()
            .map(|(name, saved_size)| match reg.component_by_name(name) {
                None => {
                    eprintln!("[wecs] restore: `{name}` no longer registered; skipping");
                    Slot::Unknown
                }
                Some(id) => {
                    let def = reg.component(id).expect("id from lookup");
                    if def.size == *saved_size {
                        Slot::Direct(def.id, def.size)
                    } else {
                        Slot::Migrate {
                            comp: def.id,
                            size: def.size,
                            owner: def.owner,
                            name: name.clone(),
                        }
                    }
                }
            })
            .collect()
    };

    let mut runtimes = world.remove_non_send::<ModRuntimes>().ok_or(HostError::RuntimeMissing)?;
    let mut report = RestoreReport::default();

    // Despawn everything currently carrying any registered component.
    {
        let reg = shared.0.lock().expect("registry mutex poisoned");
        let mut doomed: std::collections::BTreeSet<bevy_ecs::entity::Entity> = Default::default();
        for def in &reg.components {
            let mut qb = bevy_ecs::prelude::QueryBuilder::<bevy_ecs::entity::Entity>::new(world);
            qb.with_id(def.id);
            let mut qs = qb.build();
            doomed.extend(qs.iter(world));
        }
        for e in doomed {
            world.despawn(e);
        }
    }

    // Respawn from the save.
    for (_old_bits, comps) in &save.entities {
        let mut staged: Vec<(bevy_ecs::component::ComponentId, u32, Vec<u8>)> = Vec::new();
        for (idx, bytes) in comps {
            match slots.get(*idx as usize) {
                None | Some(Slot::Unknown) => report.unknown += 1,
                Some(Slot::Direct(id, size)) => {
                    if *size == wecs_protocol::BLOB_SIZE || bytes.len() == *size as usize {
                        staged.push((*id, *size, bytes.clone()));
                    } else {
                        eprintln!("[wecs] restore: corrupt payload; dropping component");
                        report.dropped += 1;
                    }
                }
                Some(Slot::Migrate { comp, size, owner, name }) => {
                    let migrated = match runtimes.0.get_mut(*owner) {
                        // Engine builtins have no migration hook.
                        None => None,
                        Some(rt) if rt.quarantined.is_some() => None,
                        Some(rt) => {
                            rt.store.set_epoch_deadline(rt.store.data().call_deadline_ticks);
                            rt.bindings
                                .call_migrate_component(
                                    &mut rt.store,
                                    name,
                                    bytes.len() as u32,
                                    bytes,
                                )
                                .ok()
                                .flatten()
                        }
                    };
                    match migrated {
                        Some(new_bytes)
                            if *size == wecs_protocol::BLOB_SIZE
                                || new_bytes.len() == *size as usize =>
                        {
                            staged.push((*comp, *size, new_bytes));
                            report.migrated += 1;
                        }
                        _ => report.dropped += 1,
                    }
                }
            }
        }
        if staged.is_empty() {
            continue;
        }
        let mut e = world.spawn_empty();
        for (id, size, mut bytes) in staged {
            if size == wecs_protocol::BLOB_SIZE {
                bevy_ecs::ptr::OwningPtr::make(bytes, |ptr| {
                    // SAFETY: ptr owns a valid `Vec<u8>` matching the blob
                    // descriptor's layout and drop fn.
                    unsafe { e.insert_by_id(id, ptr) };
                });
            } else {
                // SAFETY: exactly the registered size (validated), align 1,
                // POD, no drop.
                unsafe {
                    let ptr = bevy_ecs::ptr::OwningPtr::new(std::ptr::NonNull::new_unchecked(
                        bytes.as_mut_ptr(),
                    ));
                    e.insert_by_id(id, ptr);
                }
            }
        }
        report.entities += 1;
    }

    world.insert_non_send(ModRuntimes(runtimes.0));
    Ok(report)
}

// ---------------- headless wrapper ----------------

/// Owns a bare `App` with mods installed; used by the headless demo, bench and
/// tests. Graphical shells call [`install_mods_from_dir`] on their own app.
pub struct ModHost {
    app: App,
}

impl ModHost {
    pub fn load_dir(dir: impl AsRef<Path>, config: ModHostConfig) -> Result<Self, HostError> {
        let mut app = App::new();
        install_mods_from_dir(&mut app, dir, config)?;
        Ok(Self { app })
    }

    pub fn load_packages(
        manifests: Vec<ModManifest>,
        config: ModHostConfig,
    ) -> Result<Self, HostError> {
        let mut app = App::new();
        install_mods(&mut app, manifests, config)?;
        Ok(Self { app })
    }

    /// Advance one frame with the given delta time.
    pub fn update(&mut self, dt: f32) {
        self.app.world_mut().resource_mut::<FrameClock>().dt = dt;
        self.app.update();
    }

    pub fn app(&self) -> &App {
        &self.app
    }

    pub fn app_mut(&mut self) -> &mut App {
        &mut self.app
    }

    pub fn world(&self) -> &World {
        self.app.world()
    }

    pub fn world_mut(&mut self) -> &mut World {
        self.app.world_mut()
    }

    pub fn manifests(&self) -> Vec<ModManifest> {
        mod_manifests(self.app.world())
    }

    pub fn quarantined(&self) -> Vec<(String, String)> {
        quarantined_mods(self.app.world())
    }

    pub fn stats(&self) -> Vec<(String, SystemStats)> {
        mod_stats(self.app.world())
    }

    pub fn reload(&mut self) -> Result<Duration, HostError> {
        reload_mods(&mut self.app)
    }

    pub fn save(&mut self) -> SaveFile {
        save_world(self.app.world_mut())
    }

    pub fn restore(&mut self, save: &SaveFile) -> Result<RestoreReport, HostError> {
        restore_world(self.app.world_mut(), save)
    }

    /// Read-only access to the shared registry.
    pub fn with_registry<R>(&self, f: impl FnOnce(&Registry) -> R) -> R {
        let shared = self.app.world().resource::<SharedRegistry>();
        let reg = shared.0.lock().expect("registry mutex poisoned");
        f(&reg)
    }
}

/// Run one mod system: snapshot -> guest -> apply.
///
/// Takes the runtimes and system-state resources out of the world for the
/// duration so the world, the wasm stores and the run states are disjoint
/// owners (no aliasing). The registry lock is never held across a guest call
/// (imports take it themselves).
///
/// Any failure attributable to the mod (trap — including epoch timeout and
/// memory-cap aborts — or an invalid mutation buffer) quarantines the mod:
/// the reason is recorded, its systems are skipped from then on, and the rest
/// of the frame proceeds untouched.
fn drive_mod_system(world: &mut World, index: usize) -> Result<(), HostError> {
    if world.get_resource::<SimPaused>().is_some_and(|p| p.0) {
        return Ok(());
    }
    let mut runtimes = world.remove_non_send::<ModRuntimes>().ok_or(HostError::RuntimeMissing)?;
    let mut systems = world.remove_resource::<ModSystems>().ok_or(HostError::RuntimeMissing)?;
    let registry = world.resource::<SharedRegistry>().clone().0;

    let owner = {
        let reg = registry.lock().expect("registry mutex poisoned");
        reg.systems[index].owner
    };

    if !runtimes.0[owner].enabled || runtimes.0[owner].quarantined.is_some() {
        world.insert_resource(systems);
        world.insert_non_send(ModRuntimes(runtimes.0));
        return Ok(());
    }

    let result: Result<(), HostError> = (|| {
        let st = &mut systems.0[index];
        let clock = *world.resource::<FrameClock>();

        let t0 = Instant::now();
        let (input, local_name, full_name) = {
            let reg = registry.lock().expect("registry mutex poisoned");
            let spec = &reg.systems[index];
            let input = snapshot::build(world, &reg, spec, st, &clock)?;
            (input, spec.local_name.clone(), spec.name.clone())
        };
        let t1 = Instant::now();

        let ModRuntime { store, bindings, .. } = &mut runtimes.0[owner];
        store.set_epoch_deadline(store.data().call_deadline_ticks);
        let output = with_world(store, world, |store| {
            bindings.call_run_system(&mut *store, &local_name, &input)
        })
        .map_err(HostError::wasm(full_name))?;
        let t2 = Instant::now();

        {
            let reg = registry.lock().expect("registry mutex poisoned");
            let spec = &reg.systems[index];
            apply::apply(world, &reg, spec, &output)?;
        }
        st.last_run = world.change_tick();
        let t3 = Instant::now();

        st.stats.runs += 1;
        st.stats.snapshot_ns += t1.duration_since(t0).as_nanos() as u64;
        st.stats.call_ns += t2.duration_since(t1).as_nanos() as u64;
        st.stats.apply_ns += t3.duration_since(t2).as_nanos() as u64;
        Ok(())
    })();

    if let Err(e) = &result {
        let mod_id = {
            let reg = registry.lock().expect("registry mutex poisoned");
            reg.mod_ids[owner].clone()
        };
        eprintln!("[wecs] quarantining mod `{mod_id}`: {e}");
        runtimes.0[owner].quarantined = Some(e.to_string());
    }

    world.insert_resource(systems);
    world.insert_non_send(ModRuntimes(runtimes.0));

    // Guest failures are handled via quarantine; only internal errors remain.
    Ok(())
}
