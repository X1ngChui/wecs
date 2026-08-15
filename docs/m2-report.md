# M2 Report: Packaging, Multi-Mod Loading & Assets

> Date: 2026-08-14 · Builds on M1 ([m1-report.md](m1-report.md))
> Verdict: **M2 acceptance met** — two packaged mods with a dependency between
> them load in resolved order; the addon extends the base mod's gameplay
> through imported components, cross-mod system ordering and cross-mod asset
> reads, verified end-to-end.

## 1. What was built

### `wecs_manifest` ([crates/wecs_manifest](../crates/wecs_manifest/src/lib.rs)) — new

- `mod.toml` parsing (serde + toml + semver): id/name/version/authors,
  `[engine] api` requirement, `[dependencies]` (semver reqs on other mods),
  `[capabilities]` (parsed now, enforced in M3), `[entry] wasm`, assets dir.
- `resolve_load_order`: id validation/uniqueness, engine-api check, dependency
  presence + version-req matching, Kahn topological sort with deterministic
  id-based tie-breaking; typed errors for every failure (missing dep, version
  conflict, cycle with the offending ids, engine mismatch).

### WIT 0.3 ([wit/world.wit](../wit/world.wit))

- **Namespacing**: names a mod registers are auto-prefixed with `<mod-id>::`
  by the host; a mod cannot claim another mod's namespace. `run-before`/
  `run-after` strings without `::` refer to the mod's own systems.
- `import-component` / `import-event`: reference another mod's definitions by
  full name; the host traps on missing names or size mismatches (layout
  contract check).
- `read-asset(url) -> option<list<u8>>`: data-style asset reads through the
  host's router.

### Host ([crates/wecs_host](../crates/wecs_host/src/lib.rs))

- **Multi-mod runtime**: one wasmtime `Store`/instance per mod sharing a
  single `Engine` + `Linker`; mods are instantiated and `init`ed in resolved
  dependency order.
- **Shared registry** (`Arc<Mutex<Registry>>`): one global component/event/
  system namespace across all mods, with `owner` attribution on every
  definition. The lock is never held across a guest call (imports take it
  themselves), so re-entrancy cannot deadlock.
- **`AssetRouter`**: `mod://<mod-id>/<path>` resolution with strict validation
  (unknown mod, absolute paths and `..` traversal rejected — unit-tested).
  It is the single mount table for guest reads today and the future
  `bevy_asset` source. Full `bevy_asset` integration is deliberately deferred
  until the engine shell has real loaders to feed; wiring it into a headless
  host would exercise nothing.
- Post-seal validation: every `before`/`after` reference must name a
  registered system, so typos and missing ordering targets fail at load time
  instead of silently not ordering.

### Second mod ([mods/addon_regen](../mods/addon_regen/src/lib.rs)) — new

`regen-addon` depends on `example` (its directory sorts *before* the base
mod's, so correct load order is the resolver's doing, not luck):

```rust
let health = app.import_component::<Health>("example::Health");
let factor = read_asset_string("mod://regen-addon/data/regen_factor.txt");
let drain  = read_asset_string("mod://example/data/drain.txt"); // cross-mod
app.add_system("regen", Schedule::Update)
    .writes(health).with(poisoned)
    .after("example::poison")
    .run(...);
```

The base mod's poison drain rate itself now ships as a data asset
(`mod://example/data/drain.txt`), read at init.

## 2. Verification

`wecs_host demo` (90 entities, 200 frames, dt = 0.1) asserts:

- load order is `["example", "regen-addon"]` despite reverse scan order ✅
- `example::Health` exists, owned by mod 0; `regen-addon::regen` registered
  under its namespace ✅
- **kill count now matches the analytic model *including* the addon's regen**
  (15 kills at net drain 1.2 hp/s vs 20 without the addon — a broken import,
  ordering constraint or asset read would each produce a different number) ✅
- alive + kills == population; movement advanced; fixed ticks within 1% ✅

Unit tests: 11 total — manifest resolution (ordering, determinism, missing/
conflicting deps, cycles, duplicate ids, engine mismatch), asset-url
validation, protocol roundtrips, event cursor semantics.

## 3. Benchmark (10k entities, 500 frames — now three full-population systems)

| System | snapshot | call | apply | total |
| --- | --- | --- | --- | --- |
| example::movement | 62 µs | 127 µs | 65 µs | **253 µs** |
| example::poison | 61 µs | 122 µs | 65 µs | **249 µs** |
| regen-addon::regen (cross-mod) | 39 µs | 100 µs | 65 µs | **204 µs** |
| example::reaper / fixed_tick | — | — | — | ~2 µs |

- **Acceptance (worst single system at 10k < 500 µs): PASS at 253 µs.**
- A cross-mod system costs the same as a same-mod one — the boundary is per
  system, not per mod pair.
- Whole pipeline: 709 µs/frame for three 10k-entity systems ≈ 4% of a 60 fps
  budget. Columnar snapshot iteration remains the next optimization lever.

## 4. Notes & deferred items

- `capabilities` are parsed and carried but not yet enforced (M3, together
  with epoch interruption, memory caps and quarantine). `read-asset` currently
  allows reading any loaded mod's assets — the capability model will scope it.
- Engine-side `bevy_asset` source (`mod://` for textures/scenes with handles)
  lands when the host grows real loaders; `AssetRouter` is the shared
  foundation.
- Per-mod `init` config blobs are host-supplied (`ModHostConfig::init_blobs`);
  a `[config]` table in mod.toml could feed the same channel later.

## 5. M3 scope (next)

Robustness: epoch interruption + per-frame budgets, store memory caps,
capability enforcement (filesystem scoping for `read-asset`), mod quarantine
on trap/violation, and the `wecs dev` hot-reload CLI (re-instantiate +
re-register, state survives in the world).
