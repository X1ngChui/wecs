//! Registries for everything mods declare at init time: components, events
//! and systems — shared across all loaded mods so names form one global,
//! `<mod-id>::`-prefixed namespace.

use std::collections::HashMap;

use bevy_ecs::component::ComponentId;

use crate::error::HostError;
use crate::wit::wecs::host::ecs as wit_ecs;

/// Owner index used for components the engine itself defines (builtins).
pub const ENGINE_OWNER: usize = usize::MAX;

/// Index into [`Registry::components`], handed to guests as a `u32`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct GuestComponentId(pub u32);

/// Index into [`Registry::events`], handed to guests as a `u32`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct GuestEventId(pub u32);

#[derive(Debug, Clone)]
pub struct ComponentDef {
    /// Full name, `<mod-id>::<name>`.
    pub name: String,
    pub id: ComponentId,
    /// Fixed byte size, or [`wecs_protocol::BLOB_SIZE`] for variable-length
    /// (serialized) components stored as byte blobs.
    pub size: u32,
    /// Index of the defining mod.
    pub owner: usize,
}

impl ComponentDef {
    /// Variable-length component (serialized bytes, host stores a `Vec<u8>`).
    pub fn is_blob(&self) -> bool {
        self.size == wecs_protocol::BLOB_SIZE
    }
}

#[derive(Debug, Clone)]
pub struct EventDef {
    pub name: String,
    pub size: u32,
    pub owner: usize,
}

/// One fetched column of a system's query.
#[derive(Debug, Clone, Copy)]
pub struct QueryTerm {
    pub comp: GuestComponentId,
    pub writable: bool,
}

/// Which host schedule a system runs in (mirrors the WIT `schedule` enum).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModSchedule {
    Startup,
    Update,
    FixedUpdate,
}

impl From<wit_ecs::Schedule> for ModSchedule {
    fn from(s: wit_ecs::Schedule) -> Self {
        match s {
            wit_ecs::Schedule::Startup => Self::Startup,
            wit_ecs::Schedule::Update => Self::Update,
            wit_ecs::Schedule::FixedUpdate => Self::FixedUpdate,
        }
    }
}

/// A mod system's full declaration, converted from WIT and validated.
#[derive(Debug, Clone)]
pub struct SystemSpec {
    /// Full name, `<mod-id>::<name>`.
    pub name: String,
    /// Name as the owning mod knows it (used when calling `run-system`).
    pub local_name: String,
    /// Index of the owning mod (selects the wasm runtime to invoke).
    pub owner: usize,
    pub schedule: ModSchedule,
    pub terms: Vec<QueryTerm>,
    pub with: Vec<GuestComponentId>,
    pub without: Vec<GuestComponentId>,
    pub changed: Vec<GuestComponentId>,
    /// Fully-qualified ordering constraints.
    pub before: Vec<String>,
    pub after: Vec<String>,
    pub events_read: Vec<GuestEventId>,
    /// Global components delivered alongside the query snapshot.
    pub singletons: Vec<QueryTerm>,
}

/// Everything registered by all loaded mods; shared behind `Arc<Mutex<..>>`
/// between the host driver and every mod's import implementation.
#[derive(Debug, Default, Clone)]
pub struct Registry {
    /// Mod ids in load order (indexes = `owner` fields).
    pub mod_ids: Vec<String>,
    pub components: Vec<ComponentDef>,
    pub events: Vec<EventDef>,
    pub systems: Vec<SystemSpec>,
    comp_by_name: HashMap<String, u32>,
    event_by_name: HashMap<String, u32>,
    /// Set once every mod's `init` has returned; registration is rejected
    /// afterwards.
    pub sealed: bool,
    /// True while a hot reload is re-running `init`s: re-registering an
    /// existing component/event (same size) returns the existing id instead of
    /// erroring, so world state survives the reload.
    reloading: bool,
}

impl Registry {
    pub fn new(mod_ids: Vec<String>) -> Self {
        Self { mod_ids, ..Self::default() }
    }

    pub fn component(&self, id: GuestComponentId) -> Result<&ComponentDef, HostError> {
        self.components.get(id.0 as usize).ok_or(HostError::UnknownComponent(id.0))
    }

    pub fn event(&self, id: GuestEventId) -> Result<&EventDef, HostError> {
        self.events.get(id.0 as usize).ok_or(HostError::UnknownEvent(id.0))
    }

    pub fn component_by_name(&self, full_name: &str) -> Option<GuestComponentId> {
        self.comp_by_name.get(full_name).map(|&i| GuestComponentId(i))
    }

    pub fn event_by_name(&self, full_name: &str) -> Option<GuestEventId> {
        self.event_by_name.get(full_name).map(|&i| GuestEventId(i))
    }

    /// Enter reload mode: systems are re-registered from scratch, existing
    /// component/event definitions are kept and matched by name.
    pub(crate) fn begin_reload(&mut self) {
        self.sealed = false;
        self.reloading = true;
        self.systems.clear();
    }

    /// Finish (re)loading: seal registration again.
    pub(crate) fn end_load(&mut self) {
        self.sealed = true;
        self.reloading = false;
    }

    /// During a reload, re-registration of a matching existing definition
    /// returns its id; a size change is an error (requires a full restart).
    pub(crate) fn existing_component(
        &self,
        full_name: &str,
        size: u32,
    ) -> Result<Option<u32>, HostError> {
        match self.comp_by_name.get(full_name) {
            None => Ok(None),
            Some(&idx) => {
                let def = &self.components[idx as usize];
                if !self.reloading {
                    Err(HostError::DuplicateName(full_name.to_owned()))
                } else if def.size != size {
                    Err(HostError::SizeMismatch { comp: idx, expected: def.size, got: size })
                } else {
                    Ok(Some(idx))
                }
            }
        }
    }

    pub(crate) fn existing_event(
        &self,
        full_name: &str,
        size: u32,
    ) -> Result<Option<u32>, HostError> {
        match self.event_by_name.get(full_name) {
            None => Ok(None),
            Some(&idx) => {
                let def = &self.events[idx as usize];
                if !self.reloading {
                    Err(HostError::DuplicateName(full_name.to_owned()))
                } else if def.size != size {
                    Err(HostError::SizeMismatch { comp: idx, expected: def.size, got: size })
                } else {
                    Ok(Some(idx))
                }
            }
        }
    }

    /// Record a freshly defined component (bevy id already created).
    pub(crate) fn add_component(
        &mut self,
        full_name: String,
        id: ComponentId,
        size: u32,
        owner: usize,
    ) -> Result<u32, HostError> {
        if self.comp_by_name.contains_key(&full_name) {
            return Err(HostError::DuplicateName(full_name));
        }
        let idx = self.components.len() as u32;
        self.comp_by_name.insert(full_name.clone(), idx);
        self.components.push(ComponentDef { name: full_name, id, size, owner });
        Ok(idx)
    }

    pub(crate) fn add_event(
        &mut self,
        full_name: String,
        size: u32,
        owner: usize,
    ) -> Result<u32, HostError> {
        if self.event_by_name.contains_key(&full_name) {
            return Err(HostError::DuplicateName(full_name));
        }
        let idx = self.events.len() as u32;
        self.event_by_name.insert(full_name.clone(), idx);
        self.events.push(EventDef { name: full_name, size, owner });
        Ok(idx)
    }

    /// Convert a WIT system declaration, namespacing its name and resolving
    /// ordering references (`"x"` -> `"<own-mod>::x"`, `"a::b"` kept as-is).
    pub(crate) fn convert_system(
        &self,
        owner: usize,
        desc: wit_ecs::SystemDesc,
    ) -> Result<SystemSpec, HostError> {
        let mod_id = &self.mod_ids[owner];
        let qualify = |name: &str| {
            if name.contains("::") { name.to_owned() } else { format!("{mod_id}::{name}") }
        };

        let mut spec = SystemSpec {
            name: format!("{mod_id}::{}", desc.name),
            local_name: desc.name,
            owner,
            schedule: desc.schedule.into(),
            terms: Vec::with_capacity(desc.query.len()),
            with: Vec::new(),
            without: Vec::new(),
            changed: Vec::new(),
            before: desc.run_before.iter().map(|s| qualify(s)).collect(),
            after: desc.run_after.iter().map(|s| qualify(s)).collect(),
            events_read: Vec::new(),
            singletons: Vec::with_capacity(desc.singletons.len()),
        };
        for term in desc.query {
            let comp = GuestComponentId(term.comp);
            self.component(comp)?;
            spec.terms.push(QueryTerm {
                comp,
                writable: matches!(term.access, wit_ecs::Access::Write),
            });
        }
        for filter in desc.filters {
            match filter {
                wit_ecs::Filter::Require(c) => {
                    let c = GuestComponentId(c);
                    self.component(c)?;
                    spec.with.push(c);
                }
                wit_ecs::Filter::Exclude(c) => {
                    let c = GuestComponentId(c);
                    self.component(c)?;
                    spec.without.push(c);
                }
                wit_ecs::Filter::Changed(c) => {
                    let c = GuestComponentId(c);
                    self.component(c)?;
                    spec.changed.push(c);
                }
            }
        }
        for ev in desc.events_read {
            let ev = GuestEventId(ev);
            self.event(ev)?;
            spec.events_read.push(ev);
        }
        for term in desc.singletons {
            let comp = GuestComponentId(term.comp);
            self.component(comp)?;
            spec.singletons.push(QueryTerm {
                comp,
                writable: matches!(term.access, wit_ecs::Access::Write),
            });
        }
        Ok(spec)
    }

    /// Post-seal validation: every `before`/`after` reference must name a
    /// registered system (catches typos and missing dependencies early).
    pub(crate) fn validate_ordering(&self) -> Result<(), HostError> {
        let names: std::collections::HashSet<&str> =
            self.systems.iter().map(|s| s.name.as_str()).collect();
        for spec in &self.systems {
            for r in spec.before.iter().chain(&spec.after) {
                if !names.contains(r.as_str()) {
                    return Err(HostError::UnknownSystem(format!(
                        "`{r}` (referenced by `{}`)",
                        spec.name
                    )));
                }
            }
        }
        Ok(())
    }
}
