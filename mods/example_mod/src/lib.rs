//! Engine test mod: a small gameplay loop implemented purely as mod systems.
//!
//! - `spawn_world` (Startup): spawns the population plus a stats singleton.
//! - `movement` (Update): integrates `Position += Velocity * dt`.
//! - `poison` (Update, after movement): drains `Health`; emits `Death` events.
//! - `reaper` (Update, after poison): despawns the dead, tallies kills.
//! - `journal` (Update): appends every death to a **serialized** global
//!   component (`Vec<String>` + `HashMap` — the non-POD path), exercised by
//!   the host demo through savegame roundtrips.
//!
//! Demonstrates: system ordering, events, despawn via events, sparse
//! write-back, POD and serialized components, and the "state lives in the
//! world" rule.

use std::collections::HashMap;
use wecs_guest::prelude::*;

#[derive(Component, Clone, Copy)]
#[component(pod)]
#[repr(C)]
struct Position {
    x: f32,
    y: f32,
}

#[derive(Component, Clone, Copy)]
#[component(pod)]
#[repr(C)]
struct Velocity {
    dx: f32,
    dy: f32,
}

#[derive(Component, Clone, Copy)]
#[component(pod)]
#[repr(C)]
struct Health {
    current: f32,
    max: f32,
}

#[derive(Component, Clone, Copy)]
#[component(pod)]
#[repr(C)]
struct Poisoned {
    dps: f32,
}

/// Stats singleton component ("state lives in the world").
#[derive(Component, Clone, Copy)]
#[component(pod)]
#[repr(C)]
struct KillCount {
    kills: u32,
    _pad: u32,
}

/// Fixed-timestep tick tally, also on the stats singleton.
#[derive(Component, Clone, Copy)]
#[component(pod)]
#[repr(C)]
struct TickCounter {
    ticks: u32,
    _pad: u32,
}

/// Global counter written by a query-less system (singleton path).
#[derive(Component, Clone, Copy)]
#[component(pod)]
#[repr(C)]
struct GlobalTicks {
    ticks: u32,
    _pad: u32,
}

/// The non-POD showcase: a serialized component with growable collections.
/// Stored host-side as a byte blob; postcard-encoded by the SDK.
#[derive(Component, Clone, Default, Serialize, Deserialize)]
struct Journal {
    entries: Vec<String>,
    tally: HashMap<String, u32>,
}

#[derive(Event, Clone, Copy)]
#[repr(C)]
struct Death {
    entity: u64,
}

fn setup(app: &mut ModApp) {
    app.component::<Position>();
    app.component::<Velocity>();
    app.component::<Health>();
    app.component::<Poisoned>();
    app.component::<KillCount>();
    app.component::<TickCounter>();
    app.component::<GlobalTicks>();
    app.component::<Journal>();
    app.event::<Death>();

    // Host config blob: LE u32 = benchmark population size.
    let n = u32::from_le_bytes(app.config()[..4].try_into().unwrap_or([0; 4])).max(1);

    // Poison drain rate ships as a data asset in this mod's package.
    let drain: f32 = read_asset_string("mod://example/data/drain.txt")
        .and_then(|s| s.parse().ok())
        .unwrap_or(1.5);

    // Savegame migration: Health was once `{ current: f32 }` (4 bytes).
    // Upgrade old saves by padding with a sentinel max (77.0 — distinguishable
    // from the regular 100.0 so tests can prove the migrator ran).
    app.on_migrate(|name, old| {
        if name == "example::Health" && old.len() == 4 {
            let mut v = Vec::with_capacity(8);
            v.extend_from_slice(&old[..4]);
            v.extend_from_slice(&77.0f32.to_le_bytes());
            return Some(v);
        }
        None
    });

    app.add_system("spawn_world", Schedule::Startup).run(move |_ctx| {
        let count = n as usize;
        let mut positions = Vec::with_capacity(count);
        let mut velocities = Vec::with_capacity(count);
        let mut healths = Vec::with_capacity(count);
        let mut poisons = Vec::with_capacity(count);
        for i in 0..count {
            positions.push(Position { x: 0.0, y: 0.0 });
            velocities.push(Velocity { dx: 1.0, dy: 0.5 });
            // Health 10..100, dps 1.5 => deaths trickle in over time.
            healths.push(Health { current: 10.0 + (i % 90) as f32, max: 100.0 });
            poisons.push(Poisoned { dps: drain });
        }
        BatchSpawn::new(n)
            .column(&positions)
            .column(&velocities)
            .column(&healths)
            .column(&poisons)
            .spawn();

        Spawner::new()
            .with(KillCount { kills: 0, _pad: 0 })
            .with(TickCounter { ticks: 0, _pad: 0 })
            .with(GlobalTicks { ticks: 0, _pad: 0 })
            .with(Journal::default())
            .spawn();
    });

    // No query at all: this system only reads and writes a global component.
    app.add_system("count_globally", Schedule::Update)
        .writes_global::<GlobalTicks>()
        .run(move |ctx| {
            ctx.update_global::<GlobalTicks>(|g| g.ticks += 1);
        });

    // Exercises the host's fixed-timestep schedule.
    app.add_system("fixed_tick", Schedule::FixedUpdate)
        .writes::<TickCounter>()
        .run_each(move |row| {
            let mut tc: TickCounter = row.get();
            tc.ticks += 1;
            row.set(tc);
        });

    app.add_system("movement", Schedule::Update)
        .writes::<Position>()
        .reads::<Velocity>()
        .run(move |ctx| {
            let dt = ctx.dt();
            ctx.for_each(|row| {
                let mut p: Position = row.get();
                let v: Velocity = row.get();
                p.x += v.dx * dt;
                p.y += v.dy * dt;
                row.set(p);
            });
        });

    app.add_system("poison", Schedule::Update)
        .writes::<Health>()
        .reads::<Poisoned>()
        .after("movement")
        .run(move |ctx| {
            let dt = ctx.dt();
            ctx.for_each(|row| {
                let mut hp: Health = row.get();
                let dps = row.get::<Poisoned>().dps;
                hp.current -= dps * dt;
                if hp.current <= 0.0 {
                    // Report the death; `reaper` decides what to do with it.
                    row.emit(Death { entity: row.entity() });
                    hp.current = 0.0;
                }
                row.set(hp);
            });
        });

    app.add_system("reaper", Schedule::Update)
        .writes::<KillCount>()
        .after("poison")
        .reads_events::<Death>()
        .run(move |ctx| {
            let deaths: Vec<Death> = ctx.events().collect();
            if deaths.is_empty() {
                return;
            }
            ctx.for_each(|row| {
                let mut kc: KillCount = row.get();
                kc.kills += deaths.len() as u32;
                row.set(kc);
            });
            for d in &deaths {
                ctx.despawn(d.entity);
            }
        });

    // Serialized-global path: append a line per death; grows without bound —
    // exactly what POD components cannot express.
    app.add_system("journal", Schedule::Update)
        .after("reaper")
        .reads_events::<Death>()
        .writes_global::<Journal>()
        .run(move |ctx| {
            let deaths: Vec<Death> = ctx.events().collect();
            if deaths.is_empty() {
                return;
            }
            let frame = ctx.frame();
            ctx.update_global::<Journal>(|j| {
                for d in &deaths {
                    j.entries.push(format!("frame {frame}: entity {:x} died", d.entity));
                }
                *j.tally.entry("deaths".to_string()).or_insert(0) += deaths.len() as u32;
            });
        });
}

wecs_guest::register_mod!(setup);
