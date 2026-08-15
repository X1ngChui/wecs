# M0 Prototype Report

> Date: 2026-08-14 · Machine: Windows 11, x86_64 (release build, `lto = "thin"`)
> Verdict: **M0 target met with ~3x headroom.** The batched snapshot/mutation
> buffer protocol is validated; the architecture in
> [mod-system-design.md](mod-system-design.md) holds.

## 1. What was built

End-to-end vertical slice of the mod pipeline:

- **Host** ([crates/wecs_host](../crates/wecs_host/src/main.rs)): wasmtime 47
  Component Model runtime; dynamic bevy_ecs 0.19 components registered at
  runtime via `ComponentDescriptor` (POD byte storage, align 1); dynamic
  queries via `QueryBuilder`; snapshot building and mutation application.
- **Protocol** ([crates/wecs_protocol](../crates/wecs_protocol/src/lib.rs)):
  shared wire format for snapshot (host→guest) and mutation (guest→host)
  buffers — row-major, little-endian, single-pass streaming writers, unit-tested.
- **WIT world** ([wit/world.wit](../wit/world.wit)): `wecs:host@0.1.0` —
  `register-component`, `register-system`, `spawn-batch`, `despawn-batch`
  imports; `init` / `run-system` exports.
- **Example mod** ([mods/example_mod](../mods/example_mod/src/lib.rs)):
  Rust → `wasm32-wasip2` component (no cargo-component needed; the target
  emits components directly). Registers `Health`/`Poisoned` components and a
  `poison_tick` system; spawns 10k benchmark entities plus 16 doomed ones that
  despawn on frame 1 (exercising the despawn path). **Binary size: 56 KB.**

Everything a mod does — component registration, spawning, per-frame logic,
despawning — originates inside the wasm guest. The host has zero compile-time
knowledge of the mod's components.

## 2. Benchmark results

Per-frame cost of one mod system (`poison_tick`: read Health+Poisoned, write
Health, wrap-around logic), 500 measured frames after 50 warmup:

| Entities | snapshot | wasm call | apply | **total avg** | p99 |
| --- | --- | --- | --- | --- | --- |
| 1,000 | 8.0 µs | 3.5 µs | 6.5 µs | **18.0 µs** | 24.7 µs |
| 10,000 | 72.9 µs | 30.6 µs | 61.4 µs | **164.9 µs** | 183.3 µs |
| 100,000 | 1034.5 µs | 468.2 µs | 601.1 µs | **2103.8 µs** | 2191.2 µs |

- **M0 acceptance: 10k entities roundtrip < 500 µs → PASS at 165 µs.**
- Pure boundary-crossing overhead (`noop` system, empty buffers): **0.9 µs**
  per call — two orders of magnitude below the ~100 µs figure from the naive
  pre-component-model experiment (Bevy discussion #5908). The canonical ABI
  earns its keep.
- Scaling is linear (~17–21 µs per 1k entities), no cliffs.
- Snapshot at 10k entities is ~200 KB in, ~200 KB out; `init` (2 component
  registrations + 10,016 spawns through the WIT boundary) takes 1.4 ms.

### Phase breakdown (10k entities)

| Phase | Share | What it is |
| --- | --- | --- |
| snapshot build | 44% | host-side query iteration + buffer packing |
| wasm call | 19% | canonical-ABI list copies in/out + guest logic |
| apply | 37% | host-side per-entity write-back + despawns |

**81% of the cost is host-side World access, not the wasm boundary.** This
decides the optimization roadmap (see §4).

## 3. WASI 0.3 / Preview 3 evaluation

Facts (verified 2026-08-14):

- [WASI 0.3.0 shipped 2026-06-11](https://wasi.dev/roadmap); native async
  (`async func`, `stream<T>`, `future<T>`) moved into the Component Model
  canonical ABI. Host-side support exists in Wasmtime 43+ (we run 47).
- **Rust has no `wasm32-wasip3` target yet** (checked: rustup 1.96.1 lists
  wasip1/wasip1-threads/wasip2 only). Rust guests therefore cannot practically
  target the P3 ABI today; wit-bindgen's async support remains experimental.

What P3 could buy us: `stream<u8>` snapshot delivery writing directly into
guest memory, eliminating the two canonical-ABI list copies.

**Decision: stay on the WASI 0.2 sync ABI for now.** Rationale:

1. The copies P3 would eliminate live inside the "wasm call" phase — **19% of
   total at 10k entities, ~31 µs, and that includes guest logic**. Perfect
   zero-copy caps out well under a 20% win.
2. The dominant costs (snapshot build 44%, apply 37%) are host-side bevy_ecs
   access patterns — P3 does nothing for them.
3. No Rust guest target means shipping P3 mods is not currently possible anyway.

Revisit trigger: when `wasm32-wasip3` lands in rustup **and** profiling shows
the wasm-call phase dominating (e.g. after host-side optimizations land). The
protocol is confined to `wecs_protocol` + the WIT world, so switching transport
to streams later does not disturb mod-facing semantics.

## 4. Optimization roadmap (ordered by measured leverage)

1. **Change-detection filters** (`Changed<T>` in dynamic queries): shrinks
   snapshot *and* apply proportionally to actual mutation rate — attacks the
   81% host-side share. Biggest single lever.
2. **Columnar memcpy**: iterate archetype table columns instead of per-entity
   `get_by_id`, memcpy whole POD columns into the snapshot.
3. **Sparse write-back**: guest already may return only changed rows; pair with
   batched `get_mut_by_id` via table access rather than per-entity lookups.
4. **Zero-copy into guest memory** (works on WASI 0.2 today via exported
   alloc + direct memory writes; P3 streams are the standardized version).

## 5. Gotchas recorded for M1

- `bevy_ecs` 0.19: `Entities::len()` counts *allocated indices* (and the world
  contains internal entities); use `count_spawned()` or query-based counts.
- `ComponentDescriptor::new_with_layout` grew extra parameters
  (`mutable`, `ComponentCloneBehavior`, relationship accessor) vs older Bevy.
- `bevy_ptr::OwnedPtr` is actually `OwningPtr`; `insert_by_id` takes
  `OwningPtr<'_>` and is unsafe (layout contract).
- wasmtime 47: WASI types live at `wasmtime_wasi::{WasiCtx, WasiCtxBuilder,
  WasiView, WasiCtxView}` with `wasmtime_wasi::p2::add_to_linker_sync`;
  world bindgen linking is `WecsMod::add_to_linker::<_, HasSelf<_>>`.
- wasmtime 47 has its own `Error` type; `anyhow::Context` doesn't apply to it
  (use `wasmtime::error::Context` or `map_err`).

## 6. Reproduce

```sh
# guest (emits a component directly, no cargo-component)
cd mods/example_mod && cargo build --release --target wasm32-wasip2

# host + benchmark (from repo root)
cargo run --release -p wecs_host                # 10k entities, 500 frames
cargo run --release -p wecs_host -- mods/example_mod/target/wasm32-wasip2/release/example_mod.wasm 100000 200
```
