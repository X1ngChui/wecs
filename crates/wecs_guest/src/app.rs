//! Registration-time API: [`ModApp`], the system builder, and spawn helpers.
//! Everything is keyed by type — the derive macros carry names and layouts.

use crate::wit_ecs;
use crate::{
    bind_component, bind_event, comp_id, encoded, event_id, wire_size, ComponentData, EventData,
    Handler, SystemCtx,
};

/// Which host schedule a system runs in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Schedule {
    /// Runs exactly once, before the first frame.
    Startup,
    /// Runs every frame.
    Update,
    /// Runs on the host's fixed timestep.
    FixedUpdate,
}

impl From<Schedule> for wit_ecs::Schedule {
    fn from(s: Schedule) -> Self {
        match s {
            Schedule::Startup => Self::Startup,
            Schedule::Update => Self::Update,
            Schedule::FixedUpdate => Self::FixedUpdate,
        }
    }
}

/// Registration facade passed to the mod's setup function.
pub struct ModApp {
    config: Vec<u8>,
    handlers: Vec<(String, Handler)>,
    migrator: Option<crate::Migrator>,
}

impl ModApp {
    pub(crate) fn new(config: Vec<u8>) -> Self {
        Self { config, handlers: Vec::new(), migrator: None }
    }

    pub(crate) fn into_parts(self) -> (Vec<(String, Handler)>, Option<crate::Migrator>) {
        (self.handlers, self.migrator)
    }

    /// Host-provided opaque configuration blob.
    pub fn config(&self) -> &[u8] {
        &self.config
    }

    /// Register component type `C`: defines it when `C` is this mod's own
    /// type, or resolves the named definition when `C` carries
    /// `#[component(import = "...")]`. Types must be registered in setup
    /// before systems use them.
    pub fn component<C: ComponentData>(&mut self) -> &mut Self {
        let id = if C::IMPORTED {
            wit_ecs::import_component(C::NAME, wire_size::<C>())
        } else {
            wit_ecs::register_component(C::NAME, wire_size::<C>())
        };
        bind_component::<C>(id);
        self
    }

    /// Soft import for optional integrations: `true` when the other mod is
    /// installed and `C` resolved (register dependent systems conditionally).
    pub fn try_component<C: ComponentData>(&mut self) -> bool {
        match wit_ecs::try_import_component(C::NAME, wire_size::<C>()) {
            Some(id) => {
                bind_component::<C>(id);
                true
            }
            None => false,
        }
    }

    /// Register event type `E` (define or import per its derive attributes).
    pub fn event<E: EventData>(&mut self) -> &mut Self {
        let size = core::mem::size_of::<E>() as u32;
        let id = if E::IMPORTED {
            wit_ecs::import_event(E::NAME, size)
        } else {
            wit_ecs::register_event(E::NAME, size)
        };
        bind_event::<E>(id);
        self
    }

    /// Install the savegame migration hook: called with `(full component
    /// name, old bytes)` when a save's payload no longer matches the current
    /// registration; return the re-encoded bytes or `None` to drop the
    /// component from that entity.
    pub fn on_migrate(&mut self, f: impl Fn(&str, &[u8]) -> Option<Vec<u8>> + 'static) {
        self.migrator = Some(Box::new(f));
    }

    /// Start declaring a system. Finish with [`SystemBuilder::run`].
    pub fn add_system(&mut self, name: &str, schedule: Schedule) -> SystemBuilder<'_> {
        SystemBuilder {
            app: self,
            name: name.to_owned(),
            schedule,
            query: Vec::new(),
            filters: Vec::new(),
            before: Vec::new(),
            after: Vec::new(),
            events_read: Vec::new(),
            singletons: Vec::new(),
        }
    }
}

/// Builder for a system declaration (query access, ordering, event
/// subscriptions, globals).
#[must_use = "call .run(...) to register the system"]
pub struct SystemBuilder<'a> {
    app: &'a mut ModApp,
    name: String,
    schedule: Schedule,
    query: Vec<wit_ecs::Term>,
    filters: Vec<wit_ecs::Filter>,
    before: Vec<String>,
    after: Vec<String>,
    events_read: Vec<u32>,
    singletons: Vec<wit_ecs::Term>,
}

impl SystemBuilder<'_> {
    /// Fetch `C` read-only in this system's query.
    pub fn reads<C: ComponentData>(mut self) -> Self {
        self.query.push(wit_ecs::Term { comp: comp_id::<C>(), access: wit_ecs::Access::Read });
        self
    }

    /// Fetch `C` with write access.
    pub fn writes<C: ComponentData>(mut self) -> Self {
        self.query.push(wit_ecs::Term { comp: comp_id::<C>(), access: wit_ecs::Access::Write });
        self
    }

    /// Require `C` on matched entities without fetching it.
    pub fn with<C: ComponentData>(mut self) -> Self {
        self.filters.push(wit_ecs::Filter::Require(comp_id::<C>()));
        self
    }

    /// Exclude entities that have `C`.
    pub fn without<C: ComponentData>(mut self) -> Self {
        self.filters.push(wit_ecs::Filter::Exclude(comp_id::<C>()));
        self
    }

    /// Only include entities whose `C` changed since this system last ran.
    pub fn changed<C: ComponentData>(mut self) -> Self {
        self.filters.push(wit_ecs::Filter::Changed(comp_id::<C>()));
        self
    }

    /// Order this system before the named system (same schedule).
    pub fn before(mut self, other: &str) -> Self {
        self.before.push(other.to_owned());
        self
    }

    /// Order this system after the named system (same schedule).
    pub fn after(mut self, other: &str) -> Self {
        self.after.push(other.to_owned());
        self
    }

    /// Read the global (singleton) instance of `C`; access via
    /// [`SystemCtx::global`].
    pub fn reads_global<C: ComponentData>(mut self) -> Self {
        self.singletons.push(wit_ecs::Term { comp: comp_id::<C>(), access: wit_ecs::Access::Read });
        self
    }

    /// Read and write the global instance of `C`; write via
    /// [`SystemCtx::set_global`].
    pub fn writes_global<C: ComponentData>(mut self) -> Self {
        self.singletons
            .push(wit_ecs::Term { comp: comp_id::<C>(), access: wit_ecs::Access::Write });
        self
    }

    /// Subscribe to event type `E`; delivered via [`SystemCtx::events`].
    pub fn reads_events<E: EventData>(mut self) -> Self {
        self.events_read.push(event_id::<E>());
        self
    }

    /// Register the system with the host and install its handler.
    pub fn run(self, handler: impl Fn(&mut SystemCtx) + 'static) {
        let desc = wit_ecs::SystemDesc {
            name: self.name.clone(),
            schedule: self.schedule.into(),
            query: self.query,
            filters: self.filters,
            run_before: self.before,
            run_after: self.after,
            events_read: self.events_read,
            singletons: self.singletons,
        };
        wit_ecs::register_system(&desc);
        self.app.handlers.push((self.name, Box::new(handler)));
    }

    /// Sugar for pure per-row systems: `run(|ctx| ctx.for_each(f))`.
    pub fn run_each(self, f: impl Fn(&mut crate::Row) + 'static) {
        self.run(move |ctx| ctx.for_each(|row| f(row)));
    }
}

/// Single-entity spawn builder (goes through the host import immediately).
#[must_use = "call .spawn() to actually create the entity"]
#[derive(Default)]
pub struct Spawner {
    columns: Vec<wit_ecs::SpawnColumn>,
}

impl Spawner {
    pub fn new() -> Self {
        Self::default()
    }

    /// Attach a component value (its type carries everything else).
    pub fn with<C: ComponentData>(mut self, value: C) -> Self {
        // Spawn columns hold `count` entries; serialized entries are
        // length-prefixed (count is 1 here, same wire shape as BatchSpawn).
        let mut data = Vec::new();
        if C::POD_SIZE.is_some() {
            value.encode(&mut data);
        } else {
            let bytes = encoded(&value);
            data.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
            data.extend_from_slice(&bytes);
        }
        self.columns.push(wit_ecs::SpawnColumn { comp: comp_id::<C>(), data });
        self
    }

    /// Spawn the entity; returns its id (entity bits).
    pub fn spawn(self) -> u64 {
        let ids = wit_ecs::spawn_batch(1, &self.columns);
        ids[0]
    }
}

/// Batched spawn of `count` identical-shape entities (one host call total).
#[must_use = "call .spawn() to actually create the entities"]
pub struct BatchSpawn {
    count: u32,
    columns: Vec<wit_ecs::SpawnColumn>,
}

impl BatchSpawn {
    pub fn new(count: u32) -> Self {
        Self { count, columns: Vec::new() }
    }

    /// Provide one column of data; `values.len()` must equal `count`.
    /// POD columns pack raw bytes; serialized columns pack length-prefixed
    /// entries (the host understands both).
    pub fn column<C: ComponentData>(mut self, values: &[C]) -> Self {
        assert_eq!(values.len(), self.count as usize, "column length must match count");
        let mut data = Vec::new();
        for v in values {
            if C::POD_SIZE.is_some() {
                v.encode(&mut data);
            } else {
                let bytes = encoded(v);
                data.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
                data.extend_from_slice(&bytes);
            }
        }
        self.columns.push(wit_ecs::SpawnColumn { comp: comp_id::<C>(), data });
        self
    }

    pub fn spawn(self) -> Vec<u64> {
        wit_ecs::spawn_batch(self.count, &self.columns)
    }
}
