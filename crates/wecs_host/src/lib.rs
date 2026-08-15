//! WECS host runtime (M1): loads WASM component mods and bridges them into a
//! `bevy_app` schedule.
//!
//! Architecture (see docs/mod-system-design.md):
//! - The bevy `World` is the single authoritative state store; mods keep no
//!   cross-frame state in wasm memory.
//! - Each mod system crosses the wasm boundary once per run: the host packs a
//!   query snapshot buffer, the guest returns a mutation buffer, and the host
//!   validates and applies it.
//! - Mod systems are inserted into bevy schedules (Startup / Update / a
//!   host-driven fixed-timestep schedule) as exclusive systems, ordered via
//!   dynamically created [`ModSet`](bridge::ModSet)s from the mod's declared
//!   `before`/`after` constraints.

mod apply;
mod assets;
mod bridge;
mod error;
mod events;
mod registry;
mod savegame;
mod snapshot;
mod state;

pub use assets::AssetRouter;
pub use bridge::{
    engine_api, frame_tick, install_mods, install_mods_from_dir, mod_manifests, mod_stats,
    mod_states, quarantined_mods, reload_mods, restore_world, save_world, set_mod_enabled,
    BuiltinComponent, FrameClock, SimPaused,
    ModFixedUpdate, ModHost, ModHostConfig, ModSet, SharedRegistry, SystemStats, WecsTick,
};
pub use savegame::{RestoreReport, SaveFile};
pub use error::HostError;
pub use events::DynEventQueues;
pub use registry::{GuestComponentId, GuestEventId, Registry, SystemSpec};
pub use wecs_manifest::{Capabilities, ManifestError, ModManifest};

pub(crate) mod wit {
    wasmtime::component::bindgen!({
        path: "../../wit",
        world: "wecs-mod",
        // Imports return `wasmtime::Result<T>` so host-side validation errors
        // become traps instead of panics.
        imports: { default: trappable },
    });
}
