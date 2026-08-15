//! Shadow ghosts: extra ghosts for the Pac-Man mod — **without one line of
//! AI code**.
//!
//! The trick, and the reason this mod is ~80 lines: in an ECS, behaviour
//! attaches to *data*, not to whoever spawned it. The base mod's
//! `move_ghosts` / `ghost_collide` systems run over every entity carrying a
//! `pacman::Ghost` component. So this mod imports that component, spawns
//! fresh entities wearing it, and the base game drives them: house exit,
//! scatter/chase BFS, frightened flight, being eaten, round respawns — all
//! of it just happens.
//!
//! The only system this mod adds is cosmetic: a re-skin pass after the base
//! mod's movement so the extra ghosts stay recognisably "shadow" purple
//! while calm (frightened/eaten visuals are left to the base game).

use pacman_core::maze::DIR_UP;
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
#[component(pod, import = "pacman::Ghost")]
#[repr(C)]
struct Ghost {
    kind: u32,
    dir: u32,
    mode: u32,
    timer: f32,
}

// --- own components ---

/// Marks the ghosts this mod added (also makes them despawn with the mod).
#[derive(Component, Clone, Copy, Default)]
#[component(pod)]
#[repr(C)]
struct Shadow {
    _pad: u64,
}

const TILE: f32 = 24.0;
const KIND_GHOST: u32 = 3;
/// Shadow purple (RGBA).
const C_SHADOW: u32 = 0x9B4DFFFF;
/// Calm modes where the re-skin applies: 0 scatter, 1 chase.
const MODE_CHASE: u32 = 1;

fn setup(app: &mut ModApp) {
    app.component::<Transform2D>();
    app.component::<EngineSprite>();
    app.component::<Ghost>();
    app.component::<Shadow>();

    let count: usize = read_asset_string("mod://pacman-shadow/data/shadow.txt")
        .unwrap_or_default()
        .lines()
        .find(|l| !l.trim_start().starts_with(';') && !l.trim().is_empty())
        .and_then(|l| l.trim().parse().ok())
        .unwrap_or(1);

    app.add_system("shadow_spawn", Schedule::Startup).run(move |_ctx| {
        for i in 0..count.clamp(1, 3) {
            // Position and mode are placeholders: the base mod's READY-state
            // respawn pass repositions every `Ghost` entity, ours included.
            // `kind` picks which of the four brains (and home tiles) to use.
            Spawner::new()
                .with(Transform2D { x: 0.0, y: 0.0, rot: 0.0, scale: 1.0 })
                .with(EngineSprite {
                    kind: KIND_GHOST,
                    color: C_SHADOW,
                    size: TILE * 1.6,
                    layer: 4.0,
                })
                .with(Ghost { kind: i as u32, dir: DIR_UP, mode: 0, timer: 9.0 })
                .with(Shadow { _pad: 0 })
                .spawn();
        }
    });

    // Re-skin after the base mod has decided appearance for this frame.
    app.add_system("shadow_skin", Schedule::Update)
        .after("pacman::move_ghosts")
        .writes::<EngineSprite>()
        .reads::<Ghost>()
        .with::<Shadow>()
        .run(move |ctx| {
            ctx.for_each(|row| {
                let gh: Ghost = row.get();
                let mut s: EngineSprite = row.get();
                if gh.mode <= MODE_CHASE && s.color != C_SHADOW {
                    s.color = C_SHADOW;
                    row.set(s);
                }
            });
        });
}

wecs_guest::register_mod!(setup);
