# Writing WECS Mods

A practical guide for mod authors. Working examples: [game/pacman](../game/pacman/src/lib.rs)
(a complete graphical game) and [game/pacman_bonus](../game/pacman_bonus/src/lib.rs)
(extending it without touching its code); [mods/example_mod](../mods/example_mod/src/lib.rs)
and [mods/addon_regen](../mods/addon_regen/src/lib.rs) are the smaller headless
equivalents used by the engine's test suite.

## 1. Package layout

```text
my_mod/
├─ mod.toml          # metadata (see below)
├─ Cargo.toml        # a normal Rust cdylib crate
├─ src/lib.rs
└─ assets/           # anything your mod ships (data files, later media)
   └─ data/...
```

```toml
# mod.toml
[mod]
id = "my-mod"                # globally unique; becomes your namespace prefix
name = "My Mod"
version = "0.1.0"

[engine]
api = "^0.4"                 # wecs:host WIT world version you build against

[dependencies]               # other mods you rely on (semver)
example = "^0.1"

[capabilities]               # everything defaults to off
filesystem = "own-assets"    # lets you read-asset from yourself + your deps

[entry]
wasm = "target/wasm32-wasip2/release/my_mod.wasm"
```

```toml
# Cargo.toml essentials
[lib]
crate-type = ["cdylib"]

[dependencies]
wecs_guest = { path = "..." }                        # the SDK
serde = { version = "1", features = ["derive"] }     # only if you use serialized components
```

Build with `cargo build --release --target wasm32-wasip2` — the target emits a
WebAssembly component directly.

## 2. Components, events, systems

Data types are plain Rust with a derive; systems reference them **by type** —
no name strings or handles at use sites:

```rust
use wecs_guest::prelude::*;

// Hot-path component: zero-copy raw bytes. Requires #[repr(C)] and no
// padding (the derive checks both at compile time).
#[derive(Component, Clone, Copy)]
#[component(pod)]
#[repr(C)]
struct Health { current: f32, max: f32 }

// Rich component (the default): serialized with serde/postcard.
// Vec, String, HashMap — anything serde-friendly works.
#[derive(Component, Clone, Default, Serialize, Deserialize)]
struct Inventory {
    items: Vec<String>,
    counts: std::collections::HashMap<String, u32>,
}

#[derive(Event, Clone, Copy)]
#[repr(C)]
struct Death { entity: u64 }

fn setup(app: &mut ModApp) {
    app.component::<Health>();      // name defaults to the type name
    app.component::<Inventory>();
    app.event::<Death>();

    app.add_system("regen", Schedule::Update)   // Startup | Update | FixedUpdate
        .writes::<Health>()                     // .reads / .with / .without / .changed
        .after("poison")                        // own system: bare name
        .after("example::poison")               // other mod's system: full name
        .reads_events::<Death>()
        .run(move |ctx| {
            let dt = ctx.dt();
            ctx.for_each(|row| {
                let mut hp: Health = row.get();
                hp.current = (hp.current + dt).min(hp.max);
                row.set(hp);                    // only written rows are synced
            });
        });
}

wecs_guest::register_mod!(setup);
```

Choosing between the two component kinds:

| | `#[component(pod)]` | default (serialized) |
| --- | --- | --- |
| contents | fixed-size scalars only | any serde type (Vec/Map/String/enums) |
| boundary cost | memcpy | postcard encode/decode |
| needs | `#[repr(C)]`, `Copy`, no padding | `Serialize + Deserialize` (add the `serde` dependency) |
| use for | per-entity hot data (positions, hp) | inventories, logs, config-ish state |

Attributes: `#[component(name = "X")]` overrides the registered name;
`#[component(import = "mod::X")]` declares a mirror of another mod's type.
`run_each(|row| ...)` is sugar for pure per-row systems.

Spawning: `Spawner::new().with(Health { .. }).with(Inventory::default()).spawn()`
for one entity, `BatchSpawn::new(n).column(&values).spawn()` for many (one host
call). Insert/remove/despawn/emit are on `SystemCtx` (and `Row::despawn` /
`Row::emit` inside iteration).

## 3. Using another mod's content

Declare a mirror type carrying the full name; layout is checked on import
(size mismatch traps at load — that is a bug, not an absence):

```rust
#[derive(Component, Clone, Copy)]
#[component(pod, import = "example::Health")]
#[repr(C)]
struct Health { current: f32, max: f32 }

#[derive(Event, Clone, Copy)]
#[event(import = "pacman::PelletEaten")]
#[repr(C)]
struct PelletEaten { x: f32, y: f32, power: u32, pellets_left: i32 }

// in setup:
app.component::<Health>();       // resolves the import
app.event::<PelletEaten>();
```

Declare the dependency in `mod.toml` — it guarantees load order (their `init`
runs before yours) and extends your asset scope.

For **optional** integrations use the soft variant plus a soft ordering hint:

```rust
// false when that mod is not installed; register systems conditionally.
if app.try_component::<Fruit>() {
    app.add_system("track_fruit", Schedule::Update).with::<Fruit>()/*...*/;
}
```

```toml
[mod]
# Load after it IF present, without requiring it (soft imports need the
# other mod's init to have run first).
load-after = ["pacman-bonus"]
```

## 4. Global (singleton) state

A query only sees components on *one* entity. For state that belongs to the
whole game — score, phase, the player's position — declare a global:

```rust
app.add_system("scoring", Schedule::Update)
    .writes_global::<Game>()      // or .reads_global::<Game>()
    .reads_events::<PelletEaten>()
    .run(move |ctx| {
        let Some(mut g) = ctx.global::<Game>() else { return };
        g.score += 10 * ctx.events::<PelletEaten>().count() as i32;
        ctx.set_global(g);         // or ctx.update_global::<Game>(|g| ...)
    });
```

Globals may be serialized components too — a `Vec`-carrying log as a global
works exactly the same way (see `Journal` in the example mod or `FruitLog`
in the Pac-Man bonus mod).

The host finds the single entity carrying that component, ships it alongside the
snapshot and applies write-backs to it. A system may declare globals with **no
query at all**; it then runs once per tick.

## 5. Assets

```rust
let text = read_asset_string("mod://my-mod/data/config.txt");   // your own
let base = read_asset_string("mod://example/data/drain.txt");   // a dependency's
```

Requires `filesystem = "own-assets"`; scope is you + your direct dependencies.
Reading anything else traps (and quarantines your mod). Keep `read-asset` for
small data files; media goes through host-side loaders by path (future).

## 5b. Using crates.io libraries

Mods are ordinary Rust crates compiled to `wasm32-wasip2`, so pure-Rust
libraries from crates.io just work — the game mods use `serde`/`postcard`
(serialized components) and `rand` (AI variety; its entropy comes from
`getrandom` -> `wasi:random`, which the host links for every guest).

What works: anything computational — data structures, math, parsers, RNGs,
compression, serde-based formats. What does not: crates that open files,
sockets or threads on their own; the sandbox has no ambient OS access —
files go through `read_asset`, and there is no network. If a crate insists
on `std::fs`/`std::net` at runtime it will trap (and quarantine your mod),
not silently escape the sandbox.

## 6. Rules that keep you alive

- **State lives in the World.** Never keep cross-frame state in globals or
  statics; put it in components (a singleton stats entity is the idiom — see
  `KillCount` in the example mod). This is what makes hot reload, crash
  recovery and savegames work for free.
- **Don't store entity ids inside components you expect to survive a save** —
  restore does not preserve entity identity.
- **Budgets are real.** A system call that exceeds the host's time budget
  (default 200 ms), the memory cap, or panics gets your whole mod quarantined
  until the next reload.
- Declare the access you use: writing a component you didn't `.writes()` is
  rejected host-side (`WriteDenied` → quarantine). The same applies to
  `insert`/`remove` on existing entities: allowed only for components you own
  or declared writable (query term or global). Spawning new entities is free.
- **Stamp an ownership marker on every entity you spawn** (at least one
  component your mod defines — a `Wall` tag on a wall, a `BonusHud` tag on a
  label). The host identifies "your" entities by owned components when the
  player disables your mod in the loadout menu; unmarked entities leak.
- Disabling a mod stops its systems and despawns its marked entities;
  re-enabling re-runs its `Startup` systems so it can rebuild from scratch —
  design Startup as a complete world-builder, which is also exactly what hot
  reload and restart want.

## 7. Savegame migration

If you change a component's layout, old saves carry the old bytes. POD
components trigger the migrator on size changes; serialized (postcard)
components are **not self-describing**, so field changes are also breaking —
version them yourself (e.g. an enum wrapper or a version field) or migrate:

```rust
app.on_migrate(|name, old_bytes| {
    if name == "my-mod::Health" && old_bytes.len() == 4 {
        let mut v = old_bytes.to_vec();
        v.extend_from_slice(&100.0f32.to_le_bytes()); // new field default
        return Some(v);                               // must match new size
    }
    None // unknown shape: drop the component from that entity
});
```

## 8. Development loop

```sh
cargo run --release -p wecs_host -- dev   # host watches your wasm
# in your mod dir, on every change:
cargo build --release --target wasm32-wasip2
```

The host hot-reloads in tens of milliseconds; your components keep their
values (registration is idempotent across reloads — but a component *size*
change requires a session restart).
