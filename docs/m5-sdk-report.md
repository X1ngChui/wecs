# SDK v2 Report: Derive Macros & Non-POD Components

> Date: 2026-08-15 · Motivated by the experience of writing the Pac-Man mods
> Verdict: mod authoring boilerplate is largely gone (derive macros + typed
> APIs), and components can now hold `Vec` / `HashMap` / `String` — any serde
> data — end to end: registration, queries, globals, spawns, savegames.

## 1. What writing a mod used to look like, and looks like now

Before (M1–M4 API):

```rust
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]        // + direct bytemuck dependency
struct Health { current: f32, max: f32 }

let health = app.component::<Health>("Health");   // name string
let death = app.event::<Death>("Death");          // handles everywhere...
app.add_system("regen", Schedule::Update)
    .writes(health)                                // ...captured into
    .run(move |ctx| {                              // every closure
        ctx.for_each(|row| {
            let mut hp: Health = row.get(health);
            row.set(health, hp);
        });
    });
```

Now:

```rust
#[derive(Component, Clone, Copy)]
#[component(pod)]
#[repr(C)]
struct Health { current: f32, max: f32 }

app.component::<Health>();                 // name = type name
app.add_system("regen", Schedule::Update)
    .writes::<Health>()                    // by type, no handles
    .run_each(|row| {
        let mut hp: Health = row.get();
        row.set(hp);
    });
```

And the previously impossible:

```rust
#[derive(Component, Clone, Default, Serialize, Deserialize)]
struct Inventory { items: Vec<String>, counts: HashMap<String, u32> }
```

## 2. The macros ([`wecs_guest_macros`](../crates/wecs_guest_macros/src/lib.rs))

- `#[derive(Component)]` / `#[derive(Event)]` implement the SDK's
  `ComponentData` / `EventData` traits.
- `#[component(pod)]` selects the zero-copy path and generates the unsafe
  bytemuck impls **behind compile-time safety gates**: the type must be
  `#[repr(C)]`, every field must itself be `Pod`, and a const assertion
  rejects padding ("add explicit `_pad` fields"). Mods no longer depend on
  bytemuck directly.
- Default (no `pod`) is the serialized path via serde + postcard.
- `#[component(name = "X")]` overrides the registered name;
  `#[component(import = "mod::X")]` declares a cross-mod mirror — the same
  `app.component::<T>()` call then imports instead of defining, and
  `app.try_component::<T>()` gives the soft-import variant.
- Type-to-id resolution happens in a registration type-map (linear-scan
  small-vec — measured faster than a SipHash `HashMap` on the per-row path),
  so `row.get::<Health>()`, `.writes::<Health>()`, `Spawner.with(value)` need
  no handle plumbing, and using an unregistered type panics with a
  "call app.component::<T>() in setup" message.

## 3. Non-POD components, end to end

A serialized component is postcard bytes of any serde type. Support had to
land in every layer:

- **Wire protocol v2** ([`wecs_protocol`](../crates/wecs_protocol/src/lib.rs)):
  columns are fixed-size or variable (`size == BLOB_SIZE` sentinel); variable
  cells are length-prefixed. All-fixed rows keep the old O(1) stride path; any
  variable column switches the reader to a one-pass row index. Same for spawn
  columns and the singleton aux block.
- **Host storage**: a blob component is registered with
  `Layout::new::<Vec<u8>>()` **and a drop fn**, so the world column stores a
  real `Vec<u8>` that is freed on despawn. Snapshot reads the vec's contents;
  write-backs `clear()+extend` in place; inserts/spawns move a fresh vec in
  via `OwningPtr::make`.
- **Savegames**: blob payloads are naturally variable-length in the save
  format; restore validates POD sizes but accepts any length for blobs.
  Verified in the headless demo: a `Journal { Vec<String>, HashMap }` global
  grows as deaths are logged (584 → 749 bytes across a restore in the test
  run), survives save → restore → save **byte-identically**, and keeps
  growing afterwards.
- **In the game**: the Pac-Man bonus mod now keeps a serialized
  `FruitLog { taken: Vec<(level, points)> }` global; its HUD shows the
  lifetime fruit count from `log.taken.len()`.

Costs, measured (10k-entity systems, all-POD hot path):

| | M4 handle API | SDK v2 first cut | after tuning |
| --- | --- | --- | --- |
| worst system | 288 µs | 993 µs | **466 µs** (PASS < 500 µs) |

The regressions were found by the bench and fixed: per-`set` allocations →
reusable per-column staging cells; SipHash type-map → linear scan; per-cell
column walk → precomputed offsets on the all-fixed path. The remaining gap vs
M4 is the typed indirection + protocol v2 generality; acceptable, and POD
stays POD — serialization costs only apply to types that opt into it.

## 4. Breaking changes

- SDK API surface (typed generics instead of handles) — all six in-repo mods
  migrated; each got shorter.
- Wire protocol v1 → v2 (host and guests must be rebuilt together).
- Mods no longer need `bytemuck`; serialized components need `serde`.
- Events remain fixed-size POD (a variable-size event queue is future work).

## 5. Notes

- postcard is compact but **not self-describing**: changing a serialized
  component's fields breaks old saves. Version such types explicitly or
  handle them in `on_migrate` (documented in the author guide).
- Guest binary size grew ~35 KB per mod from serde/postcard — acceptable
  (pacman: 120 → 155 KB).
