//! Bonus-fruit addon for the Pac-Man mod — **extends gameplay without
//! touching the base mod's code**.
//!
//! What it demonstrates about the mod framework:
//! - **imports another mod's components and events** by declaring mirror
//!   types with `#[component(import = "...")]` / `#[event(import = "...")]`;
//! - **defines its own components**, one of them a **serialized** type
//!   holding a growable `Vec` — the fruit history — which POD components
//!   cannot express;
//! - **writes the base mod's global state** (adds to the score) and orders
//!   its systems relative to base-mod systems by name;
//! - **reads its own tuning asset**, so behaviour is data-driven.
//!
//! Gameplay: after enough pellets are eaten a cherry appears; grab it before
//! it expires for bonus points. Every collected fruit is remembered in
//! `FruitLog` and counted on a HUD line.

use wecs_guest::prelude::*;

// --- engine builtins ---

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

// --- base mod types we reuse (layout contract checked on import) ---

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

#[derive(Event, Clone, Copy)]
#[event(import = "pacman::PelletEaten")]
#[repr(C)]
struct PelletEaten {
    x: f32,
    y: f32,
    power: u32,
    pellets_left: i32,
}

/// The base mod's published maze seed: the fruit spot is *derived* from the
/// generated geometry (first corridor below the ghost house), not hardcoded.
#[derive(Component, Clone, Copy, Default)]
#[component(pod, import = "pacman::MazeSeed")]
#[repr(C)]
struct MazeSeed {
    seed: u64,
}

// --- this mod's own components ---

#[derive(Component, Clone, Copy, Default)]
#[component(pod)]
#[repr(C)]
struct Fruit {
    points: i32,
    /// Seconds left before it vanishes.
    ttl: f32,
}

/// Pellet/banner bookkeeping. Lives in the world, like all state.
#[derive(Component, Clone, Copy, Default)]
#[component(pod)]
#[repr(C)]
struct BonusState {
    eaten: i32,
    spawned: u32,
    /// Seconds left on the combo banner.
    banner: f32,
    last_combo: i32,
    /// Pellets remaining last tick, to detect a fresh level.
    last_left: i32,
    _pad: u32,
}

/// Serialized history of every fruit ever collected — a growable `Vec`, the
/// non-POD path in a real gameplay mod.
#[derive(Component, Clone, Default, Serialize, Deserialize)]
struct FruitLog {
    /// `(level, points)` per collected fruit.
    taken: Vec<(i32, i32)>,
}

/// Ownership marker for the combo HUD label entity.
#[derive(Component, Clone, Copy, Default)]
#[component(pod)]
#[repr(C)]
struct BonusHud {
    _pad: u64,
}

const ST_PLAYING: u32 = 1;
const TILE: f32 = 24.0;
const KIND_CHERRY: u32 = 10;
const C_FRUIT: u32 = 0xFFFFFFFF;
const C_BANNER: u32 = 0xFF7ACCFF;

/// `trigger points lifetime` from the tuning asset. Where the fruit appears
/// is not tunable: it follows the generated maze.
fn parse_tuning(text: &str) -> (i32, i32, f32) {
    let nums: Vec<&str> = text
        .lines()
        .find(|l| !l.trim_start().starts_with(';') && !l.trim().is_empty())
        .map(|l| l.split_whitespace().collect())
        .unwrap_or_default();
    let get = |i: usize, d: f32| nums.get(i).and_then(|s| s.parse::<f32>().ok()).unwrap_or(d);
    (get(0, 70.0) as i32, get(1, 300.0) as i32, get(2, 9.0))
}

fn setup(app: &mut ModApp) {
    app.component::<Transform2D>();
    app.component::<EngineSprite>();
    app.component::<EngineLabel>();
    app.component::<Game>();
    app.component::<Fruit>();
    app.component::<BonusState>();
    app.component::<FruitLog>();
    app.component::<BonusHud>();
    app.component::<MazeSeed>();
    app.event::<PelletEaten>();

    let (trigger, points, lifetime) = parse_tuning(
        &read_asset_string("mod://pacman-bonus/data/bonus.txt").unwrap_or_default(),
    );

    app.add_system("bonus_setup", Schedule::Startup).run(move |_ctx| {
        Spawner::new().with(BonusState::default()).with(FruitLog::default()).spawn();
        // Our own HUD line (top centre, a slot the base mod does not use).
        // The marker makes the entity ours, so disabling this mod removes it.
        Spawner::new()
            .with(EngineLabel { slot: 6, kind: 7, value: 0, color: C_BANNER })
            .with(BonusHud { _pad: 0 })
            .spawn();
    });

    // Count pellets via the base mod's event, and spawn the fruit on schedule.
    app.add_system("bonus_watch", Schedule::Update)
        .after("pacman::eat_pellets")
        .reads_events::<PelletEaten>()
        .writes_global::<BonusState>()
        .reads_global::<Game>()
        .reads_global::<MazeSeed>()
        .run(move |ctx| {
            let dt = ctx.dt();
            let Some(mut b) = ctx.global::<BonusState>() else { return };
            let g = ctx.global::<Game>().unwrap_or_default();

            // A fresh level repopulates the maze: pellets_left jumps back up.
            if b.last_left != 0 && g.pellets_left > b.last_left {
                b.eaten = 0;
                b.spawned = 0;
            }
            b.last_left = g.pellets_left;
            b.eaten += ctx.events::<PelletEaten>().count() as i32;

            if b.spawned == 0 && b.eaten >= trigger && g.state == ST_PLAYING {
                b.spawned = 1;
                b.banner = 2.0;
                // Fruit appears just below the ghost house — a spot derived
                // from whatever maze the current seed generated.
                let Some(ms) = ctx.global::<MazeSeed>() else { return };
                let m = pacman_core::mazegen::cached(ms.seed);
                let (fc, fr) = m.fruit_tile();
                let (fruit_x, fruit_y) = m.tile_center(fc, fr);
                Spawner::new()
                    .with(Transform2D { x: fruit_x, y: fruit_y, rot: 0.0, scale: 1.0 })
                    .with(EngineSprite {
                        kind: KIND_CHERRY,
                        color: C_FRUIT,
                        size: TILE * 1.5,
                        layer: 2.5,
                    })
                    .with(Fruit { points, ttl: lifetime })
                    .spawn();
            }

            b.banner = (b.banner - dt).max(0.0);
            ctx.set_global(b);
        });

    // Collect the fruit: award points straight into the base mod's score and
    // remember it in the serialized log.
    app.add_system("bonus_collect", Schedule::Update)
        .after("bonus_watch")
        .reads::<Transform2D>()
        .writes::<Fruit>()
        .writes::<EngineSprite>()
        .writes_global::<Game>()
        .writes_global::<FruitLog>()
        .run(move |ctx| {
            let dt = ctx.dt();
            let Some(mut g) = ctx.global::<Game>() else { return };
            let mut gained = 0;

            ctx.for_each(|row| {
                let t: Transform2D = row.get();
                let mut f: Fruit = row.get();
                if g.state != ST_PLAYING {
                    return;
                }
                let close = (t.x - g.px).abs() < TILE * 0.7 && (t.y - g.py).abs() < TILE * 0.7;
                if close {
                    gained += f.points;
                    row.despawn();
                    return;
                }
                f.ttl -= dt;
                if f.ttl <= 0.0 {
                    row.despawn();
                } else {
                    // Blink through the final stretch so the player knows the
                    // cherry is about to vanish.
                    let mut s: EngineSprite = row.get();
                    let dim = f.ttl < 2.5 && !((f.ttl * 4.0) as u32).is_multiple_of(2);
                    let color = if dim { 0xFFFFFF30 } else { C_FRUIT };
                    if s.color != color {
                        s.color = color;
                        row.set(s);
                    }
                    row.set(f);
                }
            });

            if gained > 0 {
                g.score += gained;
                if g.score > g.high {
                    g.high = g.score;
                }
                let level = g.level;
                ctx.update_global::<FruitLog>(|log| log.taken.push((level, gained)));
                ctx.set_global(g);
            }
        });

    // Our HUD line: the lifetime fruit count from the serialized log. (The
    // ghost-combo meter used to live here; it belongs to the base game now.)
    app.add_system("bonus_hud", Schedule::Update)
        .after("bonus_collect")
        .writes::<EngineLabel>()
        .with::<BonusHud>()
        .reads_global::<FruitLog>()
        .run(move |ctx| {
            let fruits = ctx.global::<FruitLog>().map(|l| l.taken.len() as i32).unwrap_or(0);
            ctx.for_each(|row| {
                let mut l: EngineLabel = row.get();
                if l.value != fruits {
                    l.value = fruits;
                    row.set(l);
                }
            });
        });
}

wecs_guest::register_mod!(setup);
