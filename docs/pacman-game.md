# Pac-Man on WECS: a Graphical Game Built From Mods

> Run it: `cargo run --release -p wecs_engine -- game`
> (build the mod packages first, see [Build](#5-build--run))
> **Demo video**: [`shots/wecs-pacman-demo.mp4`](../shots/wecs-pacman-demo.mp4) —
> one continuous take: the autopilot mod plays the vanilla game, the mod
> loadout menu opens on camera, the bonus mod is switched on, and the fresh
> round shows the extension (cherry, fruit counter) live.

![Pac-Man running on WECS](../shots/pacman_300.png)

Everything you see is produced by two sandboxed WebAssembly mods. The native
engine knows how to draw a sprite, show a line of text and read the keyboard —
it has no idea what a pellet, a ghost or a maze is.

## 1. What lives where

| Layer | Crate / package | Responsibility |
| --- | --- | --- |
| Engine shell | [`crates/wecs_engine`](../crates/wecs_engine) | Bevy app, procedurally drawn sprite atlas, sprite/text mirroring, keyboard input, screenshot mode |
| Mod host | [`crates/wecs_host`](../crates/wecs_host) | wasmtime runtime, ECS bridge, sandbox, save/reload (unchanged by the game) |
| Gameplay | [`game/pacman`](../game/pacman) | maze, movement, ghost AI, pellets, scoring, lives, round state machine, HUD values |
| Extension | [`game/pacman_bonus`](../game/pacman_bonus) | bonus fruit + fruit counter, built entirely on the base mod's public surface |
| Demo AI | [`game/pacman_autopilot`](../game/pacman_autopilot) | an AI that *plays the game* by importing `pacman::Player` and writing its steering — toggle it in the menu for demo mode vs manual play |
| Shared lib | [`game/pacman_core`](../game/pacman_core) | maze parsing/stepping/BFS, reused by both the game and the AI |

The engine defines four **builtin components** that any mod may import:

```text
engine::Transform2D  { x, y, rot, scale: f32 }        world placement (pixels, +y up)
engine::Sprite       { kind, color: u32, size, layer } which generated sprite, RGBA tint
engine::Input        { dir_x, dir_y: f32, held, pressed: u32 }  written by the engine into
                                                       every entity that carries it
engine::Label        { slot, kind: u32, value: i32, color: u32 } HUD text slot + template
```

That is the whole engine-facing API. A mod spawns entities carrying these
components plus its own, and the engine renders whatever it finds.

## 2. Art: drawn in code, not downloaded

[`art.rs`](../crates/wecs_engine/src/art.rs) generates every texture at startup
from signed-distance functions with 3x3 supersampling: Pac-Man's three mouth
frames, the ghost body with its scalloped hem, the frightened face, eyes-only
(for eaten ghosts), pellets, wall blocks, the ghost-house door, a cherry and a
heart. No asset files, no licensing questions, crisp at any tile size.

Sprites are drawn white so mods can tint them (`Sprite::color`), except the
frightened ghosts, whose face must stay readable: a tint multiplies every texel,
so those two frames bake their own colours and the mod tints them white.

## 3. Gameplay, entirely in WASM

[`game/pacman`](../game/pacman/src/lib.rs) registers these systems:

```text
spawn_world (Startup)  parse the maze asset, spawn walls/pellets/actors/HUD
read_input  (Update)   engine::Input -> queued direction; pause / restart
move_player (after read_input)   grid movement with turn-at-centre semantics
eat_pellets (after move_player)  score, power pellets, emits PelletEaten
pellet_fx   (Update)   power pellets blink; sparse write-back (4 rows/toggle)
move_ghosts (after move_player)  scatter/chase/frightened/eaten AI (BFS)
ghost_collide (after move_ghosts) eat ghosts or lose a life; emits GhostEaten
game_flow   (after ghost_collide) round state machine, next level
update_hud  (after game_flow)     writes engine::Label values
life_icons  (after game_flow)     hearts follow the life count
```
(`reset_board`, between input and movement, services full restarts: it
despawns and respawns every pellet and zeroes the run.)

Game feel is data the mod writes, not engine features: the mouth runs a
four-frame chomp cycle (wide/mid/closed/mid); while a power pellet is active
Pac-Man grows ~20% with a sine pulse that rides the remaining frightened
time; death spins him down to nothing via `Transform2D::{rot,scale}`; power
pellets blink by toggling `Sprite::color`; and the bonus mod's cherry blinks
through its last 2.5 seconds before expiring. All of it is ordinary
component writes over the same wire protocol as everything else.

Ghost pathfinding is real search, not a heuristic: at every tile centre the
ghost runs a BFS from its target and descends the distance field. Candidate
directions are visited in a **freshly shuffled random order each decision**
(`pacman_core::rng`, the stock `rand` crate seeded from `wasi:random`), so
equally short routes break
ties differently every time — two runs of the same level play out
differently. Frightened ghosts *climb* a shared distance-from-player field
with a random jitter so the four scatter onto different escape corridors.
The autopilot's steering scan is randomized the same way. The RNG is guest
memory, not world state, deliberately: reseeding on reload is what
randomness wants. The maze is 868 tiles; a BFS costs microseconds, and
decisions only happen at tile centres.

The maze is **procedurally generated**
([`pacman_core::mazegen`](../game/pacman_core/src/mazegen.rs)): a fixed
skeleton (border, ghost house, a corridor ring around it, the wrap-around
tunnel row) plus corridors carved by a mirrored depth-first lattice walk,
then a repair loop that removes every dead end and connects every corridor.
Each candidate is **validated before use — a BFS from the player spawn must
reach every pellet** (the level is provably clearable), both tunnel mouths
must be open, and the ghosts must sit inside a working house; the seed is
nudged until a candidate passes (a hand-made classic layout is the fallback,
exercised never in 200 tested seeds). Generation is deterministic from a
seed, and the base mod publishes that seed as a tiny POD global
(`pacman::MazeSeed`): every run, restart (R) and level clear rolls a new
seed, and **every other mod derives the identical maze from it** — portal
pads, the bonus-fruit spot and brick locations are computed from geometry,
never hardcoded. Ghost-house detection is a flood fill from below the door,
so any generated maze works.

Rounds start on **Space, and only on Space** — READY waits for the player
(the countdown merely debounces the respawn moment). Opening the loadout
menu (M) freezes the whole simulation via a host-level switch
(`SimPaused`): no mod system runs, no clock or event queue advances, and
the shell keeps its own always-running frame counter so recordings and
scripted runs stay live. Applying a loadout with missing dependencies is
**refused with a popup** listing each violation — nothing is silently
trimmed.

The base game also exposes a **dynamic-wall extension point**: any entity
carrying `pacman::Blocker` + a `Transform2D` is collected into a `BlockSet`
global each frame, and both movement systems treat those tiles as walls
(the shared `step()` takes the overlay as a parameter). The bricks mod is
built entirely on this hook.

Movement is exact rather than sampled: [`step()`](../game/pacman/src/maze.rs)
walks tile-centre to tile-centre and asks a callback for the direction at each
centre, so turns can never be missed at high speed and ghosts decide exactly
where the classic game does.

## 4. The extension mod: new gameplay, zero changes to the base

[`game/pacman_bonus`](../game/pacman_bonus/src/lib.rs) adds a bonus cherry and a
fruit counter using only public surface:

- `import_component::<Game>("pacman::Game")` — reads *and writes* the base mod's
  global state (it adds the fruit's points to the score);
- `import_event::<PelletEaten>("pacman::PelletEaten")` / `GhostEaten` — counts
  pellets and reacts to ghost kills;
- `after("pacman::eat_pellets")` — orders its systems against another mod's;
- its own `Fruit` / `BonusState` components and its own HUD slot;
- its own tuning asset, `mod://pacman-bonus/data/bonus.txt`
  (`trigger points lifetime`), so the balance is data-driven — the fruit's
  *position* is not tuned but derived from the generated maze
  (`Maze::fruit_tile`, the first corridor below the ghost house).

Delete the package and the game still runs; add it and the game gains a
mechanic. That is the point of the whole engine.

## 4b. The autopilot mod: an AI as a mod

[`game/pacman_autopilot`](../game/pacman_autopilot/src/lib.rs) is the deepest
framework cut: it **possesses the player**. It imports `pacman::Player` and
writes the `want` direction every frame (ordered `after pacman::read_input`,
`before pacman::move_player`) — the base mod cannot tell a human from the AI.
Three systems: `track_ghosts` mirrors ghost state into a `Nav` global,
`pick_target` chooses a goal (nearby frightened ghost > **the bonus mod's
cherry** > power pellet when chased > nearest pellet), and `steer` scores the
four exits of the current tile with BFS distance fields (`danger capped at 8
tiles dominates, then distance to goal decides`). It derives the maze from
the published `pacman::MazeSeed` global via the shared `pacman_core`
generator, so it always navigates exactly the level being played. When the
portals mod is installed, the pad pair is added to the autopilot's **path
graph itself** (`bfs_field_linked`): its own distance fields treat stepping
on one pad as arriving at the other, while the ghosts' danger fields do not
— so portal shortcuts and portal escapes both fall out of ordinary BFS, and
the danger of standing on a pad is judged at the exit pad where the mover
will actually be.

The cherry chase is a **soft integration**: the autopilot does not depend on
the bonus mod. It calls `try_import_component("pacman-bonus::Fruit")` and only
registers its fruit-tracking system when that resolves, plus a
`load-after = ["pacman-bonus"]` ordering hint in its manifest so the bonus
mod's registration (if installed) happens first. Remove the bonus package and
the autopilot still works; add it and the AI starts hunting cherries.

## 4c. The mod pack: four more mods, one distributable

Four further mods round the demo out into a shippable pack, each built to
prove a different extension pattern:

| Mod | Pattern it demonstrates |
| --- | --- |
| [`pacman_shadow`](../game/pacman_shadow/src/lib.rs) | **behaviour rides on data**: it spawns entities wearing `pacman::Ghost` and the base mod's AI, collisions, and round respawns drive them — its only own system is a purple re-skin pass |
| [`pacman_fever`](../game/pacman_fever/src/lib.rs) | **live-retuning another mod's actor**: chain pellets to ignite a fever that writes `Player.speed` (the field the base movement system reads) plus rainbow skin and bonus scoring |
| [`pacman_portals`](../game/pacman_portals/src/lib.rs) | **moving another mod's actor**: contact with a pad rewrites the player's `Transform2D` and the shared `Game.px/py`, teleporting across the maze; pad tiles are the corridors nearest two opposite corners of whatever maze the seed generated |
| [`pacman_trail`](../game/pacman_trail/src/lib.rs) | **cheap entity churn**: a fading rainbow wake of short-lived sprite entities, spawned/faded/despawned at ~20/s with no measurable cost |
| [`pacman_bricks`](../game/pacman_bricks/src/lib.rs) | **the `Blocker` extension point + an own input receiver**: pick up bricks (spots derived from the maze), press Space to drop a timed wall behind you that blocks every mover; the mod hears the key through its own `engine::Input` entity |

Because a mod can leave persistent marks on components it does not own (the
fever boost lives in `Player.speed`), the base mod reclaims tunable fields on
respawn — a pattern worth copying: *owners reset their own data at
well-known lifecycle points*.

[`scripts/package.py`](../scripts/package.py) builds every mod plus the
engine shell and assembles `dist/wecs-pacman-modpack-v0.2.0.zip`: the game
binary, a launcher `.bat`, a player-facing README, and one folder per mod
(manifest rewritten to point at the bundled `.wasm`, assets copied). The
result runs from an unzipped folder with no toolchain installed.

## 5. Build & run

```sh
# mods (WebAssembly components)
(cd game/pacman           && cargo build --release --target wasm32-wasip2)
(cd game/pacman_bonus     && cargo build --release --target wasm32-wasip2)
(cd game/pacman_autopilot && cargo build --release --target wasm32-wasip2)

# play
cargo run --release -p wecs_engine -- game

# automated capture (scripted input, saves a PNG and exits)
cargo run --release -p wecs_engine -- game --screenshot 300 shots/pacman.png --script

# record the demo video (PNG sequence at fixed 60 Hz sim, every 3rd frame),
# then assemble with the imageio helper (see scratch make_video.py):
cargo run --release -p wecs_engine -- game --demo-video --record frames 3 3400
```

Controls: arrows/WASD to move, Space to start, P to pause, R to restart,
**M for the mod loadout menu** — pick which mods run, Space toggles (manifest
dependencies cascade both ways), Enter applies and starts a fresh round. The
choice is persisted to `<mods-dir>/loadout.txt` and honoured on the next
launch, where a disabled mod's Startup systems never run at all.

## 6. Engine features this game forced into existence

- **Singleton (global) components.** Cross-entity state — score, game state,
  player position — did not fit a per-entity query. Systems now declare
  `reads_global` / `writes_global`; the host packs the unique instance into the
  snapshot's aux block and write-backs return through the mutation buffer. A
  system may have *no* query at all and still run once per tick.
- **Engine builtin components**, registered by the host before any mod loads,
  so mods and native systems share a vocabulary (`ModHostConfig::builtins`).
- **`install_mods_from_dir(&mut App, ...)`**: the host can now be installed into
  an app someone else owns (a real Bevy app with `DefaultPlugins`), instead of
  owning a headless one. `ModHost` is now a thin wrapper for the headless path.
- **Per-frame driver as a bevy system** (`frame_tick` in `First`), so the
  fixed-timestep schedule works under any runner.
- **stdout/stderr for guests**, so `println!` in a mod reaches the terminal.

## 7. Known rough edges

- Ghost chase targets are the classic personalities with Inky simplified
  (his real formula needs Blinky's position, which one query pass cannot see).
- One sprite = one texture + one tint, so a ghost's eyes take the body colour;
  the frightened frames work around it by baking colours.
- The engine mirrors ~800 sprites every frame through a pooled immediate-mode
  sync. Fine at this scale; a change-detected diff would scale further.
