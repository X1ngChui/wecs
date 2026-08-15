//! Guest-side SDK for WECS mods.
//!
//! Data types are declared with derives and registered by type — no name
//! strings or handle plumbing at use sites:
//!
//! ```ignore
//! use wecs_guest::prelude::*;
//!
//! #[derive(Component, Clone, Copy)]
//! #[component(pod)]                       // zero-copy hot path
//! struct Health { current: f32, max: f32 }
//!
//! #[derive(Component, Clone, Default, Serialize, Deserialize)]
//! struct Inventory { items: Vec<String> } // serialized: Vec/Map/String ok
//!
//! #[derive(Event, Clone, Copy)]
//! struct Death { entity: u64 }
//!
//! fn setup(app: &mut ModApp) {
//!     app.component::<Health>();
//!     app.component::<Inventory>();
//!     app.event::<Death>();
//!
//!     app.add_system("regen", Schedule::Update)
//!         .writes::<Health>()
//!         .run(|ctx| {
//!             let dt = ctx.dt();
//!             ctx.for_each(|row| {
//!                 let mut hp: Health = row.get();
//!                 hp.current = (hp.current + dt).min(hp.max);
//!                 row.set(hp);
//!             });
//!         });
//! }
//!
//! wecs_guest::register_mod!(setup);
//! ```
//!
//! POD components (`#[component(pod)]`) cross the host boundary as raw bytes;
//! everything else is serialized with postcard, so components may contain any
//! serde-friendly data. Mirrors of other mods' types use
//! `#[component(pod, import = "mod::Name")]` and register via the same
//! `app.component::<T>()` (or `app.try_component` for soft integrations).

use std::any::TypeId;
use std::cell::RefCell;
use std::collections::HashMap;

mod app;
mod ctx;

pub use app::{BatchSpawn, ModApp, Schedule, Spawner, SystemBuilder};
pub use ctx::{Row, SystemCtx};
pub use wecs_guest_macros::{Component, Event};

pub mod prelude {
    pub use crate::{
        read_asset, read_asset_string, register_mod, BatchSpawn, Component, Event, ModApp, Row,
        Schedule, Spawner, SystemCtx,
    };
    pub use serde::{Deserialize, Serialize};
}

/// Not public API: support machinery for the derive macros.
pub mod __private {
    pub use bytemuck;

    pub fn encode_serde<T: serde::Serialize>(value: &T, out: &mut Vec<u8>) {
        let bytes = postcard::to_stdvec(value).expect("component serialization failed");
        out.extend_from_slice(&bytes);
    }

    pub fn decode_serde<T: for<'de> serde::Deserialize<'de>>(bytes: &[u8]) -> T {
        postcard::from_bytes(bytes).expect("component deserialization failed (schema change?)")
    }
}

/// A component payload: either zero-copy POD (`POD_SIZE = Some(n)`) or
/// serialized bytes (`POD_SIZE = None`). Implement via `#[derive(Component)]`.
pub trait ComponentData: 'static {
    /// Registered name: bare for own components (host prefixes the mod id),
    /// full `"mod::Name"` for imports.
    const NAME: &'static str;
    const IMPORTED: bool;
    const POD_SIZE: Option<u32>;
    fn encode(&self, out: &mut Vec<u8>);
    fn decode(bytes: &[u8]) -> Self;
}

/// An event payload (fixed-size POD). Implement via `#[derive(Event)]`.
pub trait EventData: 'static {
    const NAME: &'static str;
    const IMPORTED: bool;
    fn encode(&self, out: &mut Vec<u8>);
    fn decode(bytes: &[u8]) -> Self;
}

pub(crate) fn encoded<T: ComponentData>(value: &T) -> Vec<u8> {
    let mut out = Vec::new();
    value.encode(&mut out);
    out
}

/// Wire size passed to the host: fixed size for POD, the blob sentinel for
/// serialized components.
pub(crate) fn wire_size<C: ComponentData>() -> u32 {
    C::POD_SIZE.unwrap_or(wecs_protocol::BLOB_SIZE)
}

// ---------------- type -> runtime id registries ----------------

// A mod registers a handful of types; a linear scan over a small Vec beats a
// SipHash HashMap on the per-row hot path (wasm is single-threaded, so the
// thread_local is effectively a global).
thread_local! {
    static COMPONENT_IDS: RefCell<Vec<(TypeId, u32)>> = const { RefCell::new(Vec::new()) };
    static EVENT_IDS: RefCell<Vec<(TypeId, u32)>> = const { RefCell::new(Vec::new()) };
}

fn bind(map: &'static std::thread::LocalKey<RefCell<Vec<(TypeId, u32)>>>, key: TypeId, id: u32) {
    map.with(|m| {
        let mut m = m.borrow_mut();
        if let Some(slot) = m.iter_mut().find(|(k, _)| *k == key) {
            slot.1 = id;
        } else {
            m.push((key, id));
        }
    });
}

fn lookup(
    map: &'static std::thread::LocalKey<RefCell<Vec<(TypeId, u32)>>>,
    key: TypeId,
) -> Option<u32> {
    map.with(|m| m.borrow().iter().find(|(k, _)| *k == key).map(|(_, id)| *id))
}

pub(crate) fn bind_component<C: ComponentData>(id: u32) {
    bind(&COMPONENT_IDS, TypeId::of::<C>(), id);
}

pub(crate) fn bind_event<E: EventData>(id: u32) {
    bind(&EVENT_IDS, TypeId::of::<E>(), id);
}

/// Runtime component id for `C`; panics if the type was never registered.
#[inline]
pub(crate) fn comp_id<C: ComponentData>() -> u32 {
    lookup(&COMPONENT_IDS, TypeId::of::<C>()).unwrap_or_else(|| {
        panic!(
            "component `{}` used before registration; call app.component::<{}>() in setup",
            C::NAME,
            std::any::type_name::<C>()
        )
    })
}

#[inline]
pub(crate) fn event_id<E: EventData>() -> u32 {
    lookup(&EVENT_IDS, TypeId::of::<E>()).unwrap_or_else(|| {
        panic!(
            "event `{}` used before registration; call app.event::<{}>() in setup",
            E::NAME,
            std::any::type_name::<E>()
        )
    })
}

// ---------------- wit plumbing ----------------

wit_bindgen::generate!({
    path: "../../wit",
    world: "wecs-mod",
});

pub(crate) use crate::wecs::host::ecs as wit_ecs;

pub(crate) type Handler = Box<dyn Fn(&mut SystemCtx)>;
pub(crate) type Migrator = Box<dyn Fn(&str, &[u8]) -> Option<Vec<u8>>>;

thread_local! {
    static REGISTRY: RefCell<HashMap<String, Handler>> = RefCell::new(HashMap::new());
    static MIGRATOR: RefCell<Option<Migrator>> = const { RefCell::new(None) };
}

struct SdkGuest;

impl Guest for SdkGuest {
    fn init(config: Vec<u8>) {
        let mut app = ModApp::new(config);
        // SAFETY: the symbol is provided by the mod crate via `register_mod!`;
        // both sides are compiled by the same toolchain into one binary.
        unsafe { __wecs_mod_setup(&mut app) };
        let (handlers, migrator) = app.into_parts();
        REGISTRY.with(|r| r.borrow_mut().extend(handlers));
        MIGRATOR.with(|m| *m.borrow_mut() = migrator);
    }

    fn migrate_component(full_name: String, _old_size: u32, data: Vec<u8>) -> Option<Vec<u8>> {
        MIGRATOR.with(|m| m.borrow().as_ref().and_then(|f| f(&full_name, &data)))
    }

    fn run_system(name: String, input: Vec<u8>) -> Vec<u8> {
        REGISTRY.with(|r| {
            let reg = r.borrow();
            match reg.get(&name) {
                Some(handler) => {
                    let mut ctx = SystemCtx::parse(&input).expect("malformed snapshot from host");
                    handler(&mut ctx);
                    ctx.finish()
                }
                None => SystemCtx::empty_output(),
            }
        })
    }
}

export!(SdkGuest);

unsafe extern "Rust" {
    fn __wecs_mod_setup(app: &mut ModApp);
}

/// Declare the mod's setup function. Must appear exactly once in a mod crate.
#[macro_export]
macro_rules! register_mod {
    ($setup:path) => {
        #[unsafe(no_mangle)]
        pub extern "Rust" fn __wecs_mod_setup(app: &mut $crate::ModApp) {
            let setup: fn(&mut $crate::ModApp) = $setup;
            setup(app);
        }
    };
}

/// Read a (small, data-style) asset by `mod://<mod-id>/<path>` url. Returns
/// `None` if it does not exist. Usable from setup and from systems.
pub fn read_asset(url: &str) -> Option<Vec<u8>> {
    wit_ecs::read_asset(url)
}

/// Convenience: read an asset and parse it as trimmed UTF-8.
pub fn read_asset_string(url: &str) -> Option<String> {
    read_asset(url).map(|bytes| String::from_utf8_lossy(&bytes).trim().to_owned())
}

/// Low-level escape hatch: batched despawn through the host import.
pub fn despawn_batch(entities: &[u64]) {
    wit_ecs::despawn_batch(entities);
}
