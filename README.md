# WECS

A Rust game engine experiment built on the Bevy ecosystem, with **ECS-level
modding**: gameplay ships as sandboxed **WebAssembly components** that define
their own components and events, register scheduled systems, and query and
mutate the shared world — in any language that compiles to a WASM component.

The proof is the demo: a complete graphical **Pac-Man where every rule is a
mod**, including the base game itself, plus seven gameplay mods that extend,
retune, and possess it — all without touching each other's code.

![Bricks, portals and fever in one frame](shots/bricks_texture_showcase.png)

## What the engine does

- **WASM component sandbox** (wasmtime Component Model, WASI p2): per-mod
  stores, call time budgets, memory caps, epoch interruption, and
  **quarantine** — a mod that loops, OOMs, panics, or oversteps its
  capabilities is isolated while the rest of the frame carries on.
- **ECS-level mod surface**: dynamic components (fixed-layout POD *and*
  serialized types holding `Vec`/`HashMap`), dynamic events, global
  (singleton) components, scheduled systems with cross-mod `before`/`after`
  ordering, and batched snapshot/mutation buffers (worst single-system
  roundtrip at 10 000 entities: **~460 µs**, target < 500 µs).
- **A typed guest SDK** with `#[derive(Component)]` / `#[derive(Event)]`,
  compile-time POD safety gates, and an ordinary-Rust feel — mods are normal
  crates and can use crates.io (the demo's RNG is the stock `rand`, seeded
  through `wasi:random`).
- **Cross-mod composition**: import another mod's components and events
  (hard or soft — soft imports resolve only when that mod is installed),
  write its actors, order against its systems, read its assets through
  declared dependencies.
- **Packaging & loadouts**: `mod.toml` manifests with semver dependencies,
  an in-game loadout menu that freezes the simulation while open and
  **refuses invalid combinations** with a popup instead of silently fixing
  them.
- **Hot reload** (transactional, sub-second, state preserved; failures roll
  back) and **savegames** with schema checks and guest-side migration hooks.

## The demo: Pac-Man, entirely as mods

`game/` holds the demo: a base game and seven mods on top of it. The maze is
**procedurally generated and validated** (a BFS proves every pellet
reachable before a layout is used); every run, restart and level is a fresh
board, and mods derive geometry from a shared seed instead of hardcoding
positions.

| Mod | What it adds | Framework pattern it demonstrates |
| --- | --- | --- |
| `pacman` | maze, pellets, four BFS-driven ghosts, lives, levels | the whole game as a mod; publishes components/events as public API |
| `pacman_bonus` | timed bonus cherry + fruit counter | events, soft state sharing, serialized `Vec` component |
| `pacman_bricks` | pick up bricks, drop timed walls that block everyone | the base game's `Blocker` extension point + an own input receiver |
| `pacman_fever` | chain pellets to ignite speed + rainbow + bonus points | live-retuning another mod's actor (`Player.speed`) |
| `pacman_portals` | two linked teleporter pads (ghosts can't follow) | moving another mod's actor; geometry derived from the maze seed |
| `pacman_shadow` | extra ghosts driven by the base game's own AI | behaviour rides on data: spawn entities wearing `pacman::Ghost` |
| `pacman_trail` | fading rainbow wake | cheap short-lived entity churn |
| `pacman_autopilot` | an AI that plays the game — and its mods | possesses the player; portal pads join its **path graph** (BFS links), bricks are spent defensively |

<p>
<img src="shots/gen_maze_ready.png"  width="32%" alt="A generated maze"/>
<img src="shots/menu_loadout.png"    width="32%" alt="Mod loadout menu"/>
<img src="shots/menu_invalid_popup.png" width="32%" alt="Invalid loadout refused"/>
</p>

Controls: arrows/WASD steer · Space starts a round (and drops a brick wall
mid-game) · R restarts with a fresh maze · M opens the mod menu. Flip
`Autopilot` on to watch it play whatever combination you picked —
[shots/autopilot_portal_transit.png](shots/autopilot_portal_transit.png)
catches it walking into one portal and out of the other.

There is also an early [demo video](shots/wecs-pacman-demo.mp4) from a
previous milestone (it predates the generated mazes).

## Layout

```text
crates/wecs_protocol      shared wire format (snapshot / mutation buffers, v2)
crates/wecs_manifest      mod.toml parsing + semver dependency resolution
crates/wecs_host          host library + binary: wasmtime CM <-> bevy_ecs bridge
crates/wecs_guest         SDK for mod authors (typed API, POD + serialized components)
crates/wecs_guest_macros  #[derive(Component)] / #[derive(Event)]
crates/wecs_engine        graphical shell: Bevy app, generated art, input, HUD, menu
wit/world.wit             the wecs:host WIT world (engine <-> mod contract)
game/                     THE DEMO: Pac-Man and its seven gameplay mods
game/pacman_core          shared maze-generation/BFS library used by the mods
mods/                     TEST PACKAGES for the headless engine harness:
mods/example_mod            correctness fixture (gameplay loop, savegames)
mods/addon_regen            depends on `example`, extends it (cross-mod tests)
mods/chaos_mod              misbehaves on demand (sandbox/quarantine tests)
scripts/package.py        builds the distributable mod-pack zip
docs/                     design doc + milestone reports + mod-author guide
```

## Build & run

Requires stable Rust with the `wasm32-wasip2` target
(`rustup target add wasm32-wasip2`).

```sh
# the demo: build the game mods, then run the graphical shell
for m in pacman pacman_bonus pacman_bricks pacman_fever pacman_portals \
         pacman_shadow pacman_trail pacman_autopilot; do
  (cd game/$m && cargo build --release --target wasm32-wasip2)
done
cargo run --release -p wecs_engine -- game

# the tests: headless correctness demo + benchmark + hot-reload dev mode,
# driven by the fixture packages in mods/
for m in example_mod addon_regen chaos_mod; do
  (cd mods/$m && cargo build --release --target wasm32-wasip2)
done
cargo run --release -p wecs_host -- demo   # asserts the whole feature set
cargo run --release -p wecs_host -- bench  # [mods-dir] [entities] [frames]
cargo run --release -p wecs_host -- dev    # hot-reloads on wasm changes

# maze-generator unit tests (solvability across 200 seeds, linked BFS)
(cd game/pacman_core && cargo test)

# package the redistributable demo (binary + mods + README in one zip)
python scripts/package.py
```

## Writing a mod

Mods are ordinary Rust crates (`crate-type = ["cdylib"]`, target
`wasm32-wasip2`) using the typed SDK — see
[docs/writing-mods.md](docs/writing-mods.md) for the full guide.

```rust
use wecs_guest::prelude::*;

/// A fixed-layout component; the derive checks POD safety at compile time.
#[derive(Component, Clone, Copy, Default)]
#[component(pod)]
#[repr(C)]
struct Health {
    current: f32,
    max: f32,
}

fn setup(app: &mut ModApp) {
    app.component::<Health>();
    app.add_system("regen", Schedule::Update)
        .writes::<Health>()
        .run(|ctx| {
            let dt = ctx.dt();
            ctx.for_each(|row| {
                let mut hp: Health = row.get();
                hp.current = (hp.current + dt).min(hp.max);
                row.set(hp);
            });
        });
}

wecs_guest::register_mod!(setup);
```

## Documents

- [Research & design](docs/mod-system-design.md) — prior-art survey, full architecture
- [M0 report](docs/m0-report.md) — baseline benchmarks, WASI 0.3 evaluation
- [M1 report](docs/m1-report.md) — scheduling/events architecture, SDK, benchmarks
- [M2 report](docs/m2-report.md) — packaging, multi-mod loading, assets
- [M3 report](docs/m3-report.md) — sandbox limits, quarantine, hot reload
- [M4 report](docs/m4-report.md) — savegames & migration, transactional reload
- [SDK v2 report](docs/m5-sdk-report.md) — derive macros, typed API, non-POD components
- [Writing mods](docs/writing-mods.md) — guide for mod authors
- [Pac-Man on WECS](docs/pacman-game.md) — how the demo is built from mods

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.
