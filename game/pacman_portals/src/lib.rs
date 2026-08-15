//! Portals: two linked pads; step on one and Pac-Man pops out of the other.
//! Ghosts cannot use them — a new escape tool that reshapes route planning
//! (and pairs wickedly with the shadow-ghosts mod).
//!
//! Framework angle: this mod **moves another mod's actor**. It watches the
//! base mod's `Game` global for the player position and, on contact, writes
//! the player entity's `engine::Transform2D` — the same component the base
//! mod's movement system owns the rest of the time. Nothing about the level
//! is hardcoded: the maze is generated, so the pads are *derived* from it —
//! the nearest corridors to opposite corners of whatever maze the published
//! `pacman::MazeSeed` describes, recomputed whenever the seed changes.

use pacman_core::maze::{nearest_open, Maze};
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
#[component(pod, import = "pacman::MazeSeed")]
#[repr(C)]
struct MazeSeed {
    seed: u64,
}

// --- own components ---

/// A pad entity; `which` selects its endpoint. Position is refreshed every
/// frame from the current maze, so pads follow level rebuilds automatically.
#[derive(Component, Clone, Copy, Default)]
#[component(pod)]
#[repr(C)]
struct Portal {
    which: u32,
    _pad: u32,
}

/// Re-entry guard so arriving on a pad does not bounce straight back.
#[derive(Component, Clone, Copy, Default)]
#[component(pod)]
#[repr(C)]
struct PortalState {
    cooldown: f32,
    _pad: u32,
}

const ST_PLAYING: u32 = 1;
const TILE: f32 = 24.0;
const KIND_PORTAL: u32 = 13;
/// Pad colours (RGBA): cyan and orange, like you'd expect.
const PAD_COLORS: [u32; 2] = [0x33E0FFFF, 0xFF9A33FF];
const COOLDOWN: f32 = 1.2;

/// Pad endpoints for a maze: the corridors nearest two opposite corners.
fn pad_centers(m: &Maze) -> [(f32, f32); 2] {
    let a = nearest_open(m, (2, m.h / 6), false);
    let b = nearest_open(m, (m.w - 3, m.h - 1 - m.h / 6), false);
    [m.tile_center(a.0, a.1), m.tile_center(b.0, b.1)]
}

fn setup(app: &mut ModApp) {
    app.component::<Transform2D>();
    app.component::<EngineSprite>();
    app.component::<Game>();
    app.component::<Player>();
    app.component::<MazeSeed>();
    app.component::<Portal>();
    app.component::<PortalState>();

    // Spawn placeholders; `portal_fx` puts them onto the current maze on the
    // very first frame.
    app.add_system("portal_spawn", Schedule::Startup).run(move |_ctx| {
        for i in 0..2u32 {
            Spawner::new()
                .with(Transform2D { x: 0.0, y: 0.0, rot: 0.0, scale: 0.0 })
                .with(EngineSprite {
                    kind: KIND_PORTAL,
                    color: PAD_COLORS[i as usize],
                    size: TILE * 1.5,
                    layer: 1.0,
                })
                .with(Portal { which: i, _pad: 0 })
                .spawn();
        }
        Spawner::new().with(PortalState::default()).spawn();
    });

    // Contact check + teleport, right after the base mod has moved the player.
    app.add_system("portal_step", Schedule::Update)
        .after("pacman::move_player")
        .writes::<Transform2D>()
        .with::<Player>()
        .reads_global::<MazeSeed>()
        .writes_global::<Game>()
        .writes_global::<PortalState>()
        .run(move |ctx| {
            let dt = ctx.dt();
            let (Some(mut st), Some(mut g)) =
                (ctx.global::<PortalState>(), ctx.global::<Game>())
            else {
                return;
            };
            if st.cooldown > 0.0 {
                st.cooldown = (st.cooldown - dt).max(0.0);
                ctx.set_global(st);
                return;
            }
            if g.state != ST_PLAYING {
                return;
            }
            let Some(ms) = ctx.global::<MazeSeed>() else { return };
            let centers = pad_centers(&maze_for(ms.seed));
            let hit = (0..2).find(|&i| {
                (centers[i].0 - g.px).abs() < TILE * 0.45
                    && (centers[i].1 - g.py).abs() < TILE * 0.45
            });
            let Some(i) = hit else { return };
            let (ex, ey) = centers[1 - i];

            ctx.for_each(|row| {
                let mut t: Transform2D = row.get();
                t.x = ex;
                t.y = ey;
                row.set(t);
            });
            // Keep the global in sync so ghosts chase the right spot at once.
            g.px = ex;
            g.py = ey;
            ctx.set_global(g);
            st.cooldown = COOLDOWN;
            ctx.set_global(st);
        });

    // Idle animation — and the pads' actual placement, which follows the
    // generated maze whenever the seed changes.
    app.add_system("portal_fx", Schedule::Update)
        .writes::<Transform2D>()
        .reads::<Portal>()
        .reads_global::<MazeSeed>()
        .run(move |ctx| {
            let Some(ms) = ctx.global::<MazeSeed>() else { return };
            let centers = pad_centers(&maze_for(ms.seed));
            let t = ctx.frame() as f32 / 60.0;
            let (rot, scale) = (t * 1.8, 1.0 + 0.12 * (t * 3.0).sin());
            ctx.for_each(|row| {
                let p: Portal = row.get();
                let (x, y) = centers[(p.which as usize).min(1)];
                let mut tf: Transform2D = row.get();
                (tf.x, tf.y, tf.rot, tf.scale) = (x, y, rot, scale);
                row.set(tf);
            });
        });
}

wecs_guest::register_mod!(setup);
