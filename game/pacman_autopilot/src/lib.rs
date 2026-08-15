//! Autopilot: an AI that plays Pac-Man, shipped as a separate mod.
//!
//! As a framework demo this is the deepest cut: the mod *possesses the
//! player* by importing `pacman::Player` and writing its `want` direction —
//! the base mod cannot tell a human from this AI. It also reads the base
//! mod's `Game` global, ghosts and pellets, derives the generated maze from
//! the published `pacman::MazeSeed`, and
//! chases the bonus mod's cherry through a **soft import** (works with or
//! without that mod installed). The same pattern extends to the other
//! gameplay mods when they are present: the portal pair is added to the
//! **path graph itself** (the BFS fields treat stepping on one pad as
//! arriving at the other, for the player only — ghosts cannot follow), so
//! shortcuts and escapes through portals fall out of ordinary pathfinding;
//! and held bricks are spent on a wall behind Pac-Man when a chaser closes
//! in. Toggle it in the loadout menu (M) to switch
//! between demo mode and manual play.
//!
//! The policy is a few tiny systems and a lot of BFS:
//! - `press_start` pushes Space/R so the demo runs unattended;
//! - `track_ghosts` mirrors ghost positions/modes into a `Nav` global;
//! - `track_fruit` / `track_pads` (present only alongside those mods) watch
//!   the cherry and the portal pads;
//! - `pick_target` chooses a goal: huntable frightened ghost > cherry >
//!   power pellet when chased > portal escape when chased > nearest pellet;
//! - `steer` scores the four exits of the current tile by
//!   `danger (capped) * big - distance to goal` over BFS distance fields
//!   (goal distances routed through portals; a pad tile's danger is read at
//!   the exit pad, where the mover will actually be) and writes the winner
//!   into `Player.want`;
//! - `use_bricks` (only with the bricks mod) spends a brick on a wall when a
//!   chaser closes in from behind.

use pacman_core::maze::{bfs_field, bfs_field_linked, dir_vec, field_at, opposite, Maze};
use pacman_core::mazegen::cached as maze_for;
use pacman_core::rng::Rng;
use std::cell::RefCell;
use wecs_guest::prelude::*;

thread_local! {
    /// Variety RNG: the steering scan visits directions in a random order, so
    /// equally scored routes differ between runs (see `pacman_core::rng`).
    static RNG: RefCell<Rng> = RefCell::new(Rng::from_entropy(0xA070));
}

// ---------------- imported layouts ----------------

#[derive(Component, Clone, Copy, Default)]
#[component(pod, import = "engine::Transform2D")]
#[repr(C)]
struct Transform2D {
    x: f32,
    y: f32,
    rot: f32,
    scale: f32,
}

#[derive(Component, Clone, Copy, Default)]
#[component(pod, import = "engine::Input")]
#[repr(C)]
struct EngineInput {
    dir_x: f32,
    dir_y: f32,
    held: u32,
    pressed: u32,
}

#[derive(Component, Clone, Copy, Default)]
#[component(pod, import = "pacman::Game")]
#[repr(C)]
struct Game {
    state: u32,
    score: i32,
    lives: i32,
    level: i32,
    pellets_left: i32,
    combo: i32,
    timer: f32,
    frightened: f32,
    px: f32,
    py: f32,
    pdir: u32,
    high: i32,
}

#[derive(Component, Clone, Copy, Default)]
#[component(pod, import = "pacman::Player")]
#[repr(C)]
struct Player {
    dir: u32,
    want: u32,
    speed: f32,
    anim: f32,
}

#[derive(Component, Clone, Copy, Default)]
#[component(pod, import = "pacman::Ghost")]
#[repr(C)]
struct Ghost {
    kind: u32,
    dir: u32,
    mode: u32,
    timer: f32,
}

#[derive(Component, Clone, Copy, Default)]
#[component(pod, import = "pacman::Pellet")]
#[repr(C)]
struct Pellet {
    power: u32,
    _pad: u32,
}

/// The base mod's published maze seed; the exact level geometry follows from
/// it via the shared `pacman_core::mazegen` algorithm.
#[derive(Component, Clone, Copy, Default)]
#[component(pod, import = "pacman::MazeSeed")]
#[repr(C)]
struct MazeSeed {
    seed: u64,
}

/// Soft mirror of `pacman-bonus::Fruit`: resolved with `try_component`, so
/// this mod works with or without the bonus mod installed.
#[derive(Component, Clone, Copy, Default)]
#[component(pod, import = "pacman-bonus::Fruit")]
#[repr(C)]
struct Fruit {
    points: i32,
    ttl: f32,
}

/// Soft mirror of `pacman-portals::Portal` (pad marker).
#[derive(Component, Clone, Copy, Default)]
#[component(pod, import = "pacman-portals::Portal")]
#[repr(C)]
struct Portal {
    which: u32,
    _pad: u32,
}

/// Soft mirror of `pacman-bricks::BrickState` (inventory global).
#[derive(Component, Clone, Copy, Default)]
#[component(pod, import = "pacman-bricks::BrickState")]
#[repr(C)]
struct BrickState {
    held: i32,
    was_playing: u32,
    seed: u64,
}

/// Soft mirror of `pacman-bricks::BrickInput` (its input-receiver marker) —
/// the autopilot "presses" the build key by writing that entity's input.
#[derive(Component, Clone, Copy, Default)]
#[component(pod, import = "pacman-bricks::BrickInput")]
#[repr(C)]
struct BrickInput {
    _pad: u64,
}

/// Soft mirror of `pacman-bricks::Pickup` (a brick lying in the maze).
#[derive(Component, Clone, Copy, Default)]
#[component(pod, import = "pacman-bricks::Pickup")]
#[repr(C)]
struct BrickPickup {
    _pad: u64,
}

// ---------------- own state ----------------

/// Everything the steering brain needs, gathered by the collector systems.
#[derive(Component, Clone, Copy, Default)]
#[component(pod)]
#[repr(C)]
struct Nav {
    gx: [f32; 4],
    gy: [f32; 4],
    gmode: [u32; 4],
    /// Chosen goal tile centre.
    target_x: f32,
    target_y: f32,
    has_target: u32,
    /// Bonus-fruit sighting (via the soft import).
    fruit_x: f32,
    fruit_y: f32,
    fruit_seen: u32,
    /// Portal pads (via the soft import).
    pad_x: [f32; 2],
    pad_y: [f32; 2],
    pads_seen: u32,
    /// Nearest brick pickup (via the soft import).
    brick_x: f32,
    brick_y: f32,
    brick_seen: u32,
    /// BFS distance to the nearest hostile ghost, updated by `pick_target`.
    chaser_d: u32,
    /// Seconds until the next brick may be spent.
    build_cool: f32,
    _pad: u32,
}

/// The portal pair as BFS links, when both pads are known.
fn pad_links(m: &Maze, n: &Nav) -> Vec<((i32, i32), (i32, i32))> {
    if n.pads_seen < 2 {
        return Vec::new();
    }
    vec![(m.tile_at(n.pad_x[0], n.pad_y[0]), m.tile_at(n.pad_x[1], n.pad_y[1]))]
}

const ST_READY: u32 = 0;
const ST_PLAYING: u32 = 1;
const ST_GAME_OVER: u32 = 3;
const MODE_FRIGHTENED: u32 = 2;
const MODE_EATEN: u32 = 3;
/// Engine input bits (see the engine's `buttons` table).
const BTN_ACTION: u32 = 1 << 4;
const BTN_RESTART: u32 = 1 << 5;
/// Danger cap: beyond this many tiles a ghost stops influencing steering.
const DANGER_CAP: u16 = 8;

fn setup(app: &mut ModApp) {
    app.component::<Transform2D>();
    app.component::<EngineInput>();
    app.component::<Game>();
    app.component::<Player>();
    app.component::<Ghost>();
    app.component::<Pellet>();
    app.component::<MazeSeed>();
    app.component::<Nav>();
    // Soft integrations: each resolves only when that mod is installed.
    let has_fruit = app.try_component::<Fruit>();
    let has_portals = app.try_component::<Portal>();
    let has_bricks = app.try_component::<BrickState>()
        && app.try_component::<BrickInput>()
        && app.try_component::<BrickPickup>();

    app.add_system("nav_setup", Schedule::Startup).run(move |_ctx| {
        Spawner::new().with(Nav::default()).spawn();
    });

    // --- press the buttons, not just the stick ---
    // Rounds only begin on Space, so a demo that plays itself must push the
    // start button like a human: write the bit into the player's
    // `engine::Input` just before the base mod reads it. GAME OVER rolls
    // straight into a fresh run, making the demo loop unattended.
    app.add_system("press_start", Schedule::Update)
        .before("pacman::read_input")
        .writes::<EngineInput>()
        .with::<Player>()
        .reads_global::<Game>()
        .run(move |ctx| {
            let Some(g) = ctx.global::<Game>() else { return };
            let bit = match g.state {
                ST_READY => BTN_ACTION,
                ST_GAME_OVER => BTN_RESTART,
                _ => 0,
            };
            if bit == 0 {
                return;
            }
            ctx.for_each(|row| {
                let mut inp: EngineInput = row.get();
                inp.pressed |= bit;
                row.set(inp);
            });
        });

    // --- collect ghost positions/modes into the Nav global ---
    // Reads last frame's ghost positions (a cycle-free ordering; one frame of
    // staleness is irrelevant to steering).
    app.add_system("track_ghosts", Schedule::Update)
        .before("pacman::move_player")
        .reads::<Ghost>()
        .reads::<Transform2D>()
        .writes_global::<Nav>()
        .run(move |ctx| {
            let Some(mut n) = ctx.global::<Nav>() else { return };
            ctx.for_each(|row| {
                let g: Ghost = row.get();
                let t: Transform2D = row.get();
                let k = (g.kind as usize).min(3);
                n.gx[k] = t.x;
                n.gy[k] = t.y;
                n.gmode[k] = g.mode;
            });
            ctx.set_global(n);
        });

    // --- optional: watch for the bonus mod's fruit ---
    if has_fruit {
        app.add_system("track_fruit", Schedule::Update)
            .after("track_ghosts")
            .before("pick_target")
            .reads::<Transform2D>()
            .with::<Fruit>()
            .writes_global::<Nav>()
            .run(move |ctx| {
                let Some(mut n) = ctx.global::<Nav>() else { return };
                n.fruit_seen = 0;
                ctx.for_each(|row| {
                    let t: Transform2D = row.get();
                    n.fruit_x = t.x;
                    n.fruit_y = t.y;
                    n.fruit_seen = 1;
                });
                ctx.set_global(n);
            });
    }

    // --- optional: mirror the portal pads ---
    if has_portals {
        app.add_system("track_pads", Schedule::Update)
            .after("track_ghosts")
            .before("pick_target")
            .reads::<Transform2D>()
            .with::<Portal>()
            .writes_global::<Nav>()
            .run(move |ctx| {
                let Some(mut n) = ctx.global::<Nav>() else { return };
                n.pads_seen = 0;
                ctx.for_each(|row| {
                    let t: Transform2D = row.get();
                    let i = (n.pads_seen as usize).min(1);
                    n.pad_x[i] = t.x;
                    n.pad_y[i] = t.y;
                    n.pads_seen += 1;
                });
                ctx.set_global(n);
            });
    }

    // --- optional: watch the brick pickups ---
    if has_bricks {
        app.add_system("track_bricks", Schedule::Update)
            .after("track_ghosts")
            .before("pick_target")
            .reads::<Transform2D>()
            .with::<BrickPickup>()
            .reads_global::<Game>()
            .writes_global::<Nav>()
            .run(move |ctx| {
                let (Some(g), Some(mut n)) = (ctx.global::<Game>(), ctx.global::<Nav>())
                else {
                    return;
                };
                n.brick_seen = 0;
                let mut best = f32::MAX;
                ctx.for_each(|row| {
                    let t: Transform2D = row.get();
                    let d = (t.x - g.px).powi(2) + (t.y - g.py).powi(2);
                    if d < best {
                        best = d;
                        n.brick_x = t.x;
                        n.brick_y = t.y;
                        n.brick_seen = 1;
                    }
                });
                ctx.set_global(n);
            });
    }

    // --- choose a goal tile ---
    app.add_system("pick_target", Schedule::Update)
        .after("track_ghosts")
        .reads::<Pellet>()
        .reads::<Transform2D>()
        .reads_global::<Game>()
        .reads_global::<MazeSeed>()
        .writes_global::<Nav>()
        .run(move |ctx| {
            let (Some(g), Some(mut n)) = (ctx.global::<Game>(), ctx.global::<Nav>()) else {
                return;
            };
            if g.state != ST_PLAYING {
                return;
            }
            let Some(ms) = ctx.global::<MazeSeed>() else { return };
            let m = maze_for(ms.seed);
            let ptile = m.tile_at(g.px, g.py);
            let links = pad_links(&m, &n);
            // Distances *for us*: routed through portals when they help.
            let from_player = bfs_field_linked(&m, ptile, false, &links);
            let dist_to = |x: f32, y: f32| {
                let (c, r) = m.tile_at(x, y);
                field_at(&m, &from_player, c, r)
            };
            // Distances *for threats*: ghosts cannot take portals, so their
            // closing distance is measured on the plain graph.
            let walk_field =
                if links.is_empty() { None } else { Some(bfs_field(&m, ptile, false)) };
            let threat_dist = |x: f32, y: f32| {
                let (c, r) = m.tile_at(x, y);
                field_at(&m, walk_field.as_deref().unwrap_or(&from_player), c, r)
            };

            // Nearest hostile ghost, published for the brick logic too.
            n.chaser_d = (0..4)
                .filter(|&k| n.gmode[k] != MODE_FRIGHTENED && n.gmode[k] != MODE_EATEN)
                .map(|k| threat_dist(n.gx[k], n.gy[k]) as u32)
                .min()
                .unwrap_or(u32::MAX);

            // A frightened ghost within reach is free points.
            let mut best: Option<(u16, f32, f32)> = None;
            if g.frightened > 1.0 {
                for k in 0..4 {
                    if n.gmode[k] != MODE_FRIGHTENED {
                        continue;
                    }
                    let d = dist_to(n.gx[k], n.gy[k]);
                    if d <= 10 && best.is_none_or(|(bd, ..)| d < bd) {
                        best = Some((d, n.gx[k], n.gy[k]));
                    }
                }
            }

            // The bonus fruit outranks pellets: it is worth 300 and expires.
            if best.is_none() && n.fruit_seen != 0 {
                let d = dist_to(n.fruit_x, n.fruit_y);
                if d != u16::MAX {
                    best = Some((d, n.fruit_x, n.fruit_y));
                }
            }

            // A brick within a short, safe detour is worth pocketing: it is
            // ammunition for the wall trick later.
            if best.is_none() && n.brick_seen != 0 && n.chaser_d > 6 {
                let d = dist_to(n.brick_x, n.brick_y);
                if (1..=7).contains(&d) {
                    best = Some((d, n.brick_x, n.brick_y));
                }
            }

            // Otherwise: nearest pellet — or a power pellet if we are being
            // chased closely and one is near.
            if best.is_none() {
                let mut nearest: Option<(u16, f32, f32)> = None;
                let mut nearest_power: Option<(u16, f32, f32)> = None;
                ctx.for_each(|row| {
                    let t: Transform2D = row.get();
                    let p: Pellet = row.get();
                    let d = dist_to(t.x, t.y);
                    if d == u16::MAX {
                        return;
                    }
                    if nearest.is_none_or(|(bd, ..)| d < bd) {
                        nearest = Some((d, t.x, t.y));
                    }
                    if p.power != 0 && nearest_power.is_none_or(|(bd, ..)| d < bd) {
                        nearest_power = Some((d, t.x, t.y));
                    }
                });
                let chaser_close = n.chaser_d <= 6;
                best = match (chaser_close, nearest_power, nearest) {
                    (true, Some(p), _) if p.0 <= 8 => Some(p),
                    (_, _, fallback) => fallback,
                };
            }

            if let Some((_, x, y)) = best {
                n.target_x = x;
                n.target_y = y;
                n.has_target = 1;
            } else {
                n.has_target = 0;
            }
            ctx.set_global(n);
        });

    // --- steer the player ---
    app.add_system("steer", Schedule::Update)
        .after("pick_target")
        .after("pacman::read_input")
        .before("pacman::move_player")
        .writes::<Player>()
        .reads::<Transform2D>()
        .reads_global::<Game>()
        .reads_global::<Nav>()
        .reads_global::<MazeSeed>()
        .run(move |ctx| {
            let (Some(g), Some(n)) = (ctx.global::<Game>(), ctx.global::<Nav>()) else { return };
            if g.state != ST_PLAYING || n.has_target == 0 {
                return;
            }
            let Some(ms) = ctx.global::<MazeSeed>() else { return };
            let m = maze_for(ms.seed);

            // Distance-to-goal field (from the goal, so one BFS serves all
            // four candidate tiles), routed through the portal pair — walking
            // onto a pad genuinely IS being at the other pad, and the field
            // knows it. Danger fields per chaser stay on the plain graph:
            // ghosts cannot take portals.
            let links = pad_links(&m, &n);
            let goal_field =
                bfs_field_linked(&m, m.tile_at(n.target_x, n.target_y), false, &links);
            let danger_fields: Vec<Vec<u16>> = (0..4)
                .filter(|&k| n.gmode[k] != MODE_FRIGHTENED && n.gmode[k] != MODE_EATEN)
                .map(|k| bfs_field(&m, m.tile_at(n.gx[k], n.gy[k]), false))
                .collect();

            ctx.for_each(|row| {
                let t: Transform2D = row.get();
                let mut p: Player = row.get();
                let tile = m.tile_at(t.x, t.y);

                let mut best: Option<(i32, u32)> = None;
                let dirs = RNG.with(|r| r.borrow_mut().shuffled_dirs());
                for dir in dirs {
                    let (dx, dy) = dir_vec(dir);
                    let (nc, nr) = (tile.0 + dx, tile.1 - dy);
                    if !m.walkable(nc, nr, false) {
                        continue;
                    }
                    let goal_d = field_at(&m, &goal_field, nc, nr);
                    if goal_d == u16::MAX {
                        continue;
                    }
                    // Danger is judged where the mover will actually stand:
                    // stepping onto a pad means standing at the *exit* pad.
                    let mut spot = (nc.rem_euclid(m.w), nr);
                    if let Some(&(a, b)) = links.first() {
                        if spot == a {
                            spot = b;
                        } else if spot == b {
                            spot = a;
                        }
                    }
                    let danger = danger_fields
                        .iter()
                        .map(|f| field_at(&m, f, spot.0, spot.1))
                        .min()
                        .unwrap_or(u16::MAX)
                        .min(DANGER_CAP);
                    // Safety dominates until the cap, then distance decides.
                    // A tiny penalty for reversing keeps the run smooth.
                    let mut score = danger as i32 * 1000 - goal_d as i32;
                    if dir == opposite(p.dir) {
                        score -= 350;
                    }
                    if best.is_none_or(|(bs, _)| score > bs) {
                        best = Some((score, dir));
                    }
                }

                if let Some((_, dir)) = best
                    && p.want != dir
                {
                    p.want = dir;
                    row.set(p);
                }
            });
        });
    // --- optional: spend bricks defensively ---
    // When a hostile ghost closes in from behind, "press" the build key on
    // the bricks mod's own input entity — a timed wall slams shut in the
    // pursuer's face. Registered only when the bricks mod is installed.
    if has_bricks {
        app.add_system("use_bricks", Schedule::Update)
            .after("pick_target")
            .before("pacman-bricks::bricks_build")
            .writes::<EngineInput>()
            .with::<BrickInput>()
            .reads_global::<Game>()
            .reads_global::<BrickState>()
            .writes_global::<Nav>()
            .run(move |ctx| {
                let dt = ctx.dt();
                let (Some(g), Some(mut n)) = (ctx.global::<Game>(), ctx.global::<Nav>())
                else {
                    return;
                };
                if n.build_cool > 0.0 {
                    n.build_cool = (n.build_cool - dt).max(0.0);
                    ctx.set_global(n);
                    return;
                }
                let held = ctx.global::<BrickState>().map(|b| b.held).unwrap_or(0);
                if g.state != ST_PLAYING || held <= 0 || n.chaser_d > 3 {
                    return;
                }
                // Only worth a brick if the nearest chaser is behind us:
                // the wall drops on the tile we just left.
                let (fx, fy) = dir_vec(g.pdir);
                let behind_it = (0..4)
                    .filter(|&k| n.gmode[k] != MODE_FRIGHTENED && n.gmode[k] != MODE_EATEN)
                    .min_by_key(|&k| {
                        ((n.gx[k] - g.px).powi(2) + (n.gy[k] - g.py).powi(2)) as i64
                    })
                    .is_some_and(|k| {
                        (n.gx[k] - g.px) * (fx as f32) + (n.gy[k] - g.py) * (fy as f32) < 0.0
                    });
                if !behind_it {
                    return;
                }
                ctx.for_each(|row| {
                    let mut inp: EngineInput = row.get();
                    inp.pressed |= BTN_ACTION;
                    row.set(inp);
                });
                n.build_cool = 1.5;
                ctx.set_global(n);
            });
    }
}

wecs_guest::register_mod!(setup);
