//! Neon trail: Pac-Man leaves a fading rainbow wake. Pure juice — no rules
//! change — and the smallest possible template for a "spawn things, animate
//! them, clean them up" mod: one component, two systems, ~60 lines of logic.
//!
//! Framework angle: short-lived entities are cheap. Each wake dot is a real
//! entity (sprite + own `TrailBit`), faded and despawned by this mod; the
//! engine's sprite pool absorbs the churn, and disabling the mod removes
//! every dot because the mod owns them.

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

// --- own components ---

/// One wake dot: age counts down, hue is fixed at spawn.
#[derive(Component, Clone, Copy, Default)]
#[component(pod)]
#[repr(C)]
struct TrailBit {
    ttl: f32,
    _pad: u32,
}

const ST_PLAYING: u32 = 1;
const TILE: f32 = 24.0;
const KIND_PELLET: u32 = 6;
const TTL: f32 = 0.45;
/// Spawn a dot every N frames while moving.
const EVERY: u64 = 3;

/// Hue wheel -> RGB (RGBA out, alpha supplied by the caller).
fn hue_rgb(t: f32) -> (u32, u32, u32) {
    let h = (t.fract() * 6.0).abs();
    let x = ((1.0 - (h % 2.0 - 1.0).abs()) * 255.0) as u32;
    match h as u32 {
        0 => (255, x, 0),
        1 => (x, 255, 0),
        2 => (0, 255, x),
        3 => (0, x, 255),
        4 => (x, 0, 255),
        _ => (255, 0, x),
    }
}

fn setup(app: &mut ModApp) {
    app.component::<Transform2D>();
    app.component::<EngineSprite>();
    app.component::<Game>();
    app.component::<TrailBit>();

    // Emit: drop a dot at the player's position every few frames.
    app.add_system("trail_emit", Schedule::Update)
        .after("pacman::move_player")
        .reads_global::<Game>()
        .run(move |ctx| {
            let Some(g) = ctx.global::<Game>() else { return };
            if g.state != ST_PLAYING || !ctx.frame().is_multiple_of(EVERY) {
                return;
            }
            let (r, gr, b) = hue_rgb(ctx.frame() as f32 / 90.0);
            Spawner::new()
                .with(Transform2D { x: g.px, y: g.py, rot: 0.0, scale: 1.0 })
                .with(EngineSprite {
                    kind: KIND_PELLET,
                    color: (r << 24) | (gr << 16) | (b << 8) | 0xB4,
                    size: TILE * 0.9,
                    // Above the maze floor, below the actors.
                    layer: 2.0,
                })
                .with(TrailBit { ttl: TTL, _pad: 0 })
                .spawn();
        });

    // Fade: shrink and dim every dot, despawn the spent ones.
    app.add_system("trail_fade", Schedule::Update)
        .after("trail_emit")
        .writes::<TrailBit>()
        .writes::<EngineSprite>()
        .run(move |ctx| {
            let dt = ctx.dt();
            ctx.for_each(|row| {
                let mut bit: TrailBit = row.get();
                bit.ttl -= dt;
                if bit.ttl <= 0.0 {
                    row.despawn();
                    return;
                }
                let k = bit.ttl / TTL;
                let mut s: EngineSprite = row.get();
                s.size = TILE * (0.25 + 0.65 * k);
                s.color = (s.color & !0xFF) | ((180.0 * k) as u32);
                row.set(s);
                row.set(bit);
            });
        });
}

wecs_guest::register_mod!(setup);
