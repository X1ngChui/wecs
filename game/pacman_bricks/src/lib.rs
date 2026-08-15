//! Bricks: pick up bricks scattered around the maze, then press Space while
//! playing to drop a temporary wall on the tile behind you. Ghosts (and you)
//! cannot pass it until it crumbles — buy yourself an exit.
//!
//! Framework angle: this mod exercises the base game's **`pacman::Blocker`
//! extension point** — any entity carrying `Blocker` + `Transform2D` is
//! treated as a wall by every mover. It also has its own **input receiver**:
//! the engine writes `engine::Input` into every entity that carries it, so
//! the mod spawns one of its own instead of touching the player. Brick
//! pickup spots are derived from the generated maze (quadrant centres), so
//! nothing is hardcoded.

use pacman_core::maze::{dir_vec, nearest_open};
use pacman_core::mazegen::cached as maze_for;
use wecs_guest::prelude::*;

// --- imported layouts ---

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
#[component(pod, import = "engine::Sprite")]
#[repr(C)]
struct EngineSprite {
    kind: u32,
    color: u32,
    size: f32,
    layer: f32,
}

#[derive(Component, Clone, Copy, Default)]
#[component(pod, import = "engine::Label")]
#[repr(C)]
struct EngineLabel {
    slot: u32,
    kind: u32,
    value: i32,
    color: u32,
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
#[component(pod, import = "pacman::MazeSeed")]
#[repr(C)]
struct MazeSeed {
    seed: u64,
}

/// The base game's dynamic-wall extension point.
#[derive(Component, Clone, Copy, Default)]
#[component(pod, import = "pacman::Blocker")]
#[repr(C)]
struct Blocker {
    _pad: u64,
}

// --- own components ---

/// A brick lying in the maze, waiting to be picked up.
#[derive(Component, Clone, Copy, Default)]
#[component(pod)]
#[repr(C)]
struct Pickup {
    _pad: u64,
}

/// A placed wall; crumbles when `ttl` runs out.
#[derive(Component, Clone, Copy, Default)]
#[component(pod)]
#[repr(C)]
struct BrickWall {
    ttl: f32,
    _pad: u32,
}

/// Marks this mod's held-bricks HUD label entity.
#[derive(Component, Clone, Copy, Default)]
#[component(pod)]
#[repr(C)]
struct BrickHud {
    _pad: u64,
}

/// Marks this mod's own input-receiver entity.
#[derive(Component, Clone, Copy, Default)]
#[component(pod)]
#[repr(C)]
struct BrickInput {
    _pad: u64,
}

/// Inventory + bookkeeping.
#[derive(Component, Clone, Copy, Default)]
#[component(pod)]
#[repr(C)]
struct BrickState {
    held: i32,
    /// Space starts a round in READY; this keeps that press from also
    /// dropping a wall on the first PLAYING frame.
    was_playing: u32,
    /// Seed the current pickups were placed for.
    seed: u64,
}

const ST_PLAYING: u32 = 1;
const ST_RESTART: u32 = 6;
const TILE: f32 = 24.0;
const KIND_BRICK_WALL: u32 = 14;
const KIND_BRICK_ITEM: u32 = 15;
const BTN_ACTION: u32 = 1 << 4;
/// Brick amber (RGBA) for pickups and placed walls.
const C_BRICK: u32 = 0xE0913AFF;
const WALL_TTL: f32 = 7.0;
const PICKUPS: usize = 4;

fn setup(app: &mut ModApp) {
    app.component::<Transform2D>();
    app.component::<EngineSprite>();
    app.component::<EngineLabel>();
    app.component::<EngineInput>();
    app.component::<Game>();
    app.component::<MazeSeed>();
    app.component::<Blocker>();
    app.component::<Pickup>();
    app.component::<BrickWall>();
    app.component::<BrickHud>();
    app.component::<BrickInput>();
    app.component::<BrickState>();

    app.add_system("bricks_setup", Schedule::Startup).run(move |_ctx| {
        Spawner::new().with(BrickState::default()).spawn();
        // Our own ears: the engine fills `engine::Input` on every entity
        // carrying it, this mod's included.
        Spawner::new().with(EngineInput::default()).with(BrickInput { _pad: 0 }).spawn();
        // Held-bricks HUD line (bottom right).
        Spawner::new()
            .with(EngineLabel { slot: 5, kind: 8, value: 0, color: C_BRICK })
            .with(BrickHud { _pad: 0 })
            .spawn();
    });

    // Walls crumble over time — and a rerolled maze sweeps them all away.
    app.add_system("bricks_wall_tick", Schedule::Update)
        .writes::<BrickWall>()
        .writes::<EngineSprite>()
        .reads_global::<Game>()
        .reads_global::<MazeSeed>()
        .reads_global::<BrickState>()
        .run(move |ctx| {
            let dt = ctx.dt();
            let g = ctx.global::<Game>().unwrap_or_default();
            let stale = match (ctx.global::<MazeSeed>(), ctx.global::<BrickState>()) {
                (Some(ms), Some(st)) => ms.seed != st.seed,
                _ => false,
            };
            ctx.for_each(|row| {
                let mut wall: BrickWall = row.get();
                if stale {
                    row.despawn();
                    return;
                }
                if g.state != ST_PLAYING {
                    return;
                }
                wall.ttl -= dt;
                if wall.ttl <= 0.0 {
                    row.despawn();
                    return;
                }
                // Crumbling warning: blink through the final stretch.
                let dim = wall.ttl < 1.5 && !((wall.ttl * 4.0) as u32).is_multiple_of(2);
                let color = if dim { 0xE0913A50 } else { C_BRICK };
                let mut s: EngineSprite = row.get();
                if s.color != color {
                    s.color = color;
                    row.set(s);
                }
                row.set(wall);
            });
        });

    // Pickups follow the maze: rerolled seed -> fresh bricks in the new
    // quadrants. A full restart also empties the inventory.
    app.add_system("bricks_pickups", Schedule::Update)
        .after("bricks_wall_tick")
        .reads::<Pickup>()
        .reads_global::<Game>()
        .reads_global::<MazeSeed>()
        .writes_global::<BrickState>()
        .run(move |ctx| {
            let (Some(ms), Some(mut st)) =
                (ctx.global::<MazeSeed>(), ctx.global::<BrickState>())
            else {
                return;
            };
            let g = ctx.global::<Game>().unwrap_or_default();
            if g.state == ST_RESTART {
                st.held = 0;
                ctx.set_global(st);
                return;
            }
            if ms.seed == st.seed {
                return;
            }
            st.seed = ms.seed;
            ctx.for_each(|row| row.despawn());
            let m = maze_for(ms.seed);
            // One brick per quadrant, snapped to the nearest corridor.
            let (qw, qh) = (m.w / 4, m.h / 4);
            for (ac, ar) in
                [(qw, qh), (3 * qw, qh), (qw, 3 * qh), (3 * qw, 3 * qh)].into_iter().take(PICKUPS)
            {
                let (c, r) = nearest_open(&m, (ac, ar), false);
                let (x, y) = m.tile_center(c, r);
                Spawner::new()
                    .with(Transform2D { x, y, rot: 0.0, scale: 1.0 })
                    .with(EngineSprite {
                        kind: KIND_BRICK_ITEM,
                        color: C_BRICK,
                        size: TILE * 1.1,
                        layer: 1.2,
                    })
                    .with(Pickup { _pad: 0 })
                    .spawn();
            }
            ctx.set_global(st);
        });

    // Walk over a brick to pocket it.
    app.add_system("bricks_collect", Schedule::Update)
        .after("pacman::move_player")
        .reads::<Transform2D>()
        .with::<Pickup>()
        .reads_global::<Game>()
        .reads_global::<MazeSeed>()
        .writes_global::<BrickState>()
        .run(move |ctx| {
            let (Some(g), Some(ms), Some(mut st)) = (
                ctx.global::<Game>(),
                ctx.global::<MazeSeed>(),
                ctx.global::<BrickState>(),
            ) else {
                return;
            };
            if g.state != ST_PLAYING {
                return;
            }
            let m = maze_for(ms.seed);
            let ptile = m.tile_at(g.px, g.py);
            let mut got = 0;
            ctx.for_each(|row| {
                let t: Transform2D = row.get();
                if m.tile_at(t.x, t.y) == ptile {
                    row.despawn();
                    got += 1;
                }
            });
            if got > 0 {
                st.held += got;
                ctx.set_global(st);
            }
        });

    // Space while playing: drop a wall on the tile behind you.
    app.add_system("bricks_build", Schedule::Update)
        .after("bricks_collect")
        .reads::<EngineInput>()
        .with::<BrickInput>()
        .reads_global::<Game>()
        .reads_global::<MazeSeed>()
        .writes_global::<BrickState>()
        .run(move |ctx| {
            let (Some(g), Some(ms), Some(mut st)) = (
                ctx.global::<Game>(),
                ctx.global::<MazeSeed>(),
                ctx.global::<BrickState>(),
            ) else {
                return;
            };
            let mut build = false;
            ctx.for_each(|row| {
                let inp: EngineInput = row.get();
                build |= inp.pressed & BTN_ACTION != 0;
            });

            let playing = g.state == ST_PLAYING;
            if build && playing && st.was_playing != 0 && st.held > 0 {
                let m = maze_for(ms.seed);
                let (pc, pr) = m.tile_at(g.px, g.py);
                let (dx, dy) = dir_vec(g.pdir);
                let behind = ((pc - dx).rem_euclid(m.w), pr + dy);
                if m.walkable(behind.0, behind.1, false) && !m.in_house(behind.0, behind.1) {
                    let (x, y) = m.tile_center(behind.0, behind.1);
                    Spawner::new()
                        .with(Transform2D { x, y, rot: 0.0, scale: 1.0 })
                        .with(EngineSprite {
                            kind: KIND_BRICK_WALL,
                            color: C_BRICK,
                            size: TILE,
                            layer: 1.5,
                        })
                        .with(BrickWall { ttl: WALL_TTL, _pad: 0 })
                        .with(Blocker { _pad: 0 })
                        .spawn();
                    st.held -= 1;
                }
            }
            if (st.was_playing != 0) != playing {
                st.was_playing = playing as u32;
            }
            ctx.set_global(st);
        });
    // Keep the held-bricks HUD in sync.
    app.add_system("bricks_hud", Schedule::Update)
        .after("bricks_build")
        .writes::<EngineLabel>()
        .with::<BrickHud>()
        .reads_global::<BrickState>()
        .run(move |ctx| {
            let held = ctx.global::<BrickState>().map(|b| b.held).unwrap_or(0);
            ctx.for_each(|row| {
                let mut l: EngineLabel = row.get();
                if l.value != held {
                    l.value = held;
                    row.set(l);
                }
            });
        });
}

wecs_guest::register_mod!(setup);
