# M1 Report: Systems, Scheduling & Events

> Date: 2026-08-14 · Builds on the M0 prototype ([m0-report.md](m0-report.md))
> Verdict: **M1 acceptance met** — an example mod implements a full gameplay
> loop purely via mod systems (ordering, events, despawn, fixed timestep),
> and the per-system perf criterion still passes with headroom.

## 1. What was built

### Protocol v1 ([crates/wecs_protocol](../crates/wecs_protocol/src/lib.rs))

- Versioned header; typed `ProtocolError` (no panics on malformed input;
  cursor-based bounds-checked parsing).
- Snapshot gains an **events section** (per subscribed type: id/size/count +
  payload) and a 12-byte aux block (`dt: f32`, `frame: u64`).
- Mutation buffer gains **insert / remove / emit sections** alongside
  write-back rows and despawns — the full command semantics from the design.
- Writers are phase-typed (`SnapshotBuilder` → `SnapshotRowsBuilder`) so
  sections cannot be interleaved out of order.

### WIT 0.2 ([wit/world.wit](../wit/world.wit))

- `schedule` enum (`startup` / `update` / `fixed-update`);
- `system-desc`: query terms (read/write), filters (`require` / `exclude` /
  `changed`), `run-before` / `run-after` ordering, event subscriptions;
- `register-event`; `init` now takes an opaque host config blob.
- Note: `with` is a reserved WIT keyword — hence `require`/`exclude`.

### Host ([crates/wecs_host](../crates/wecs_host/src/lib.rs)) — now a library

- Modules: `registry` (newtyped `GuestComponentId`/`GuestEventId`, validated
  conversion from WIT), `state` (store data + scoped world pointer),
  `snapshot`, `apply`, `events`, `bridge`; `thiserror`-based `HostError`.
- **Schedule Bridge**: each mod system becomes an exclusive bevy system in
  `Startup`/`Update`/`ModFixedUpdate`, wrapped in a dynamic `ModSet(name)` set
  so `before`/`after` constraints translate to bevy set ordering. Fixed
  timestep is host-driven by accumulator (no bevy_time dependency).
- **All guest data validated**: unknown ids, size mismatches, spawn column
  lengths, and writes to undeclared columns (`WriteDenied`) are errors, not
  UB or panics. Imports are trappable (`imports: { default: trappable }`),
  so registration after `init` (sealed registry) traps cleanly.
- **Dynamic events**: double-buffered byte queues (bevy `Events` semantics —
  emit-frame + one more) with per-system cursors, so every system sees each
  event exactly once regardless of schedule position; rotation runs in `Last`.
- **`Changed` filters**: per-system `last_run` tick, checked via
  `get_change_ticks_by_id` during snapshot build; write-backs call
  `set_changed()` so chains of mod systems compose.
- Aliasing model: during a mod system run, the runtime (`Store`) and the
  system states are *removed* from the world, making world / store / state
  three disjoint owners; the world pointer is installed in store data only
  for the duration of each guest call (single `unsafe` seam, documented).

### Guest SDK ([crates/wecs_guest](../crates/wecs_guest/src/lib.rs)) — new

Bevy-flavored, protocol-hidden API for mod authors:

```rust
let health = app.component::<Health>("my_mod::Health");
app.add_system("poison", Schedule::Update)
    .writes(health).reads(poisoned)
    .after("movement")
    .run(move |ctx| {
        let dt = ctx.dt();
        ctx.for_each(|row| {
            let mut hp: Health = row.get(health);
            hp.current -= row.get(poisoned).dps * dt;
            if hp.current <= 0.0 { row.emit(death, Death { entity: row.entity() }); }
            row.set(health, hp);
        });
    });
```

- Typed `ComponentHandle<C>` / `EventHandle<E>` over `bytemuck::Pod` types;
- Sparse write-back: only rows actually `set()` are returned to the host,
  seeded through a reusable scratch row (no per-row allocation);
- `Spawner` / `BatchSpawn` builders; `insert`/`remove`/`despawn`/`emit`;
- `register_mod!(setup)` exports the mod; wit-bindgen glue lives entirely in
  the SDK crate.

### Example mod ([mods/example_mod](../mods/example_mod/src/lib.rs))

Gameplay loop purely as mod systems: `spawn_world` (Startup) →
`movement` → `poison` (after movement, emits `Death`) → `reaper` (after
poison, subscribes `Death`, despawns + tallies kills into a `KillCount`
stats component) + `fixed_tick` (FixedUpdate). Kill tally living in the world
demonstrates the state-ownership rule. Binary: ~90 KB.

## 2. Verification

`wecs_host demo` (90 entities, 200 frames, dt = 0.1):

- kill tally == analytic death model (float boundary band ±0.5 hp) ✅
- alive + kills == population (event → despawn pipeline lossless) ✅
- all positions advanced (ordering held) ✅
- fixed ticks ≈ elapsed / (1/60) within 1% (f32 accumulator drift ~0.5%) ✅

Unit tests: protocol roundtrips (events/inserts/removes/emits), malformed
input rejection, event-cursor exactly-once semantics.

## 3. Benchmark (`wecs_host bench`, 10k entities, 500 frames)

| System | snapshot | call | apply | total |
| --- | --- | --- | --- | --- |
| movement (4 cols rw) | 80 µs | 119 µs | 65 µs | **265 µs** |
| poison (3 cols rw + events) | 79 µs | 121 µs | 65 µs | **265 µs** |
| reaper (events only) | 0.2 µs | 1.0 µs | 0.2 µs | 1.5 µs |
| fixed_tick (1 row) | 0.1 µs | 0.9 µs | 0.1 µs | 1.1 µs |

- **Acceptance (M0 criterion, worst single 10k-entity system < 500 µs): PASS
  at 265 µs** — with a heavier pipeline than M0 (more columns, events, sparse
  write-back, full validation).
- Whole mod pipeline (two full-population systems + two trivial ones):
  532 µs/frame ≈ 3% of a 60 fps budget.
- Optimizations that got here: reusable guest scratch row (removed 10k
  allocations/frame: call 216→119 µs), `EntityRef` queries (one entity lookup
  instead of two: snapshot 95→79 µs), precomputed column metadata, buffer
  capacity reservation.

**Next optimization** (unchanged from the M0 roadmap): columnar/archetype
iteration on the host side — snapshot+apply are still ~55% of system cost and
are per-entity lookups today.

## 4. Gotchas recorded for M2

- WIT reserves `with` (and other short keywords) — check before naming.
- wasmtime 47 bindgen: trappable imports are configured with
  `imports: { default: trappable }` (the old `trappable_imports` flag is gone).
- `bytemuck` derives expand to `::bytemuck` paths — mod crates need a direct
  `bytemuck` dependency even though the SDK re-exports the traits.
- bevy_ecs 0.19: `Tick` lives in `change_detection`; non-send resource APIs
  are `insert_non_send`/`get_non_send`/`remove_non_send`; `Entities::len()`
  counts allocated indices and the world contains internal entities — count
  via queries.
- wasmtime linker requires store data `Send`; the scoped world pointer needs
  a `Send`-asserting wrapper with a documented single-thread invariant.
- f32 fixed-timestep accumulators drift ~0.5% (6 ticks/1200 at dt=0.1);
  switch to f64 if tick-exactness ever matters.

## 5. M2 scope (next)

Packaging & assets: `mod.toml` manifest + semver dependency resolution,
multi-mod loading (shared component namespaces already work by design),
`mod://` asset source, load ordering. Plus columnar snapshot iteration if
profiling demands it.
