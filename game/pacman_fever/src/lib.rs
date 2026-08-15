//! Fever chain: eat pellets without pausing and Pac-Man catches fire —
//! faster movement, rainbow skin, and +20 bonus points per pellet while the
//! chain holds. Miss a beat and the fever cools off.
//!
//! Framework angle: this mod **retunes the base game's actor live**. It
//! imports `pacman::Player` and writes its `speed` field — the same field
//! the base mod's `move_player` reads every frame — and layers its own
//! scoring on top through the shared `Game` global. No hooks, no callbacks:
//! just components with agreed-upon meanings.

use wecs_guest::prelude::*;

// --- imported layouts ---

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

#[derive(Event, Clone, Copy)]
#[event(import = "pacman::PelletEaten")]
#[repr(C)]
struct PelletEaten {
    x: f32,
    y: f32,
    power: u32,
    pellets_left: i32,
}

// --- own state ---

#[derive(Component, Clone, Copy, Default)]
#[component(pod)]
#[repr(C)]
struct FeverState {
    /// Pellets eaten without letting `heat` reach zero.
    chain: i32,
    /// Seconds left before the chain breaks.
    heat: f32,
    /// The player's unmodified speed, captured before the first boost.
    base_speed: f32,
    active: u32,
}

const ST_PLAYING: u32 = 1;
/// Chain length that ignites the fever.
const CHAIN_ON: i32 = 12;
/// Seconds allowed between pellets before the chain breaks.
const HEAT_WINDOW: f32 = 1.25;
const SPEED_BOOST: f32 = 1.35;
const BONUS_PER_PELLET: i32 = 20;
const C_PLAYER: u32 = 0xFFE100FF;

/// Cheap rainbow: walk the hue wheel, full saturation (RGBA out).
fn rainbow(t: f32) -> u32 {
    let h = (t.fract() * 6.0).abs();
    let x = (1.0 - (h % 2.0 - 1.0).abs()) * 255.0;
    let (r, g, b) = match h as u32 {
        0 => (255.0, x, 0.0),
        1 => (x, 255.0, 0.0),
        2 => (0.0, 255.0, x),
        3 => (0.0, x, 255.0),
        4 => (x, 0.0, 255.0),
        _ => (255.0, 0.0, x),
    };
    ((r as u32) << 24) | ((g as u32) << 16) | ((b as u32) << 8) | 0xFF
}

fn setup(app: &mut ModApp) {
    app.component::<EngineSprite>();
    app.component::<Game>();
    app.component::<Player>();
    app.component::<FeverState>();
    app.event::<PelletEaten>();

    app.add_system("fever_setup", Schedule::Startup).run(move |_ctx| {
        Spawner::new().with(FeverState::default()).spawn();
    });

    app.add_system("fever_tick", Schedule::Update)
        .after("pacman::eat_pellets")
        .reads_events::<PelletEaten>()
        .writes::<Player>()
        .writes::<EngineSprite>()
        .writes_global::<FeverState>()
        .writes_global::<Game>()
        .run(move |ctx| {
            let dt = ctx.dt();
            let (Some(mut f), Some(mut g)) =
                (ctx.global::<FeverState>(), ctx.global::<Game>())
            else {
                return;
            };

            let eaten = ctx.events::<PelletEaten>().count() as i32;
            if g.state != ST_PLAYING {
                // Death, restart, level clear: the chain does not survive.
                f.chain = 0;
                f.heat = 0.0;
            } else if eaten > 0 {
                f.chain += eaten;
                f.heat = HEAT_WINDOW;
            } else {
                f.heat -= dt;
                if f.heat <= 0.0 {
                    f.heat = 0.0;
                    f.chain = 0;
                }
            }
            let active = f.chain >= CHAIN_ON;

            // Bonus scoring while the fever burns.
            if active && eaten > 0 {
                g.score += BONUS_PER_PELLET * eaten;
                if g.score > g.high {
                    g.high = g.score;
                }
                ctx.set_global(g);
            }

            // Live-retune the player: speed field + rainbow skin.
            let t = ctx.frame() as f32 / 40.0;
            ctx.for_each(|row| {
                let mut p: Player = row.get();
                if f.base_speed == 0.0 {
                    f.base_speed = p.speed;
                }
                let target = if active { f.base_speed * SPEED_BOOST } else { f.base_speed };
                if p.speed != target {
                    p.speed = target;
                    row.set(p);
                }
                let mut s: EngineSprite = row.get();
                let color = if active { rainbow(t) } else { C_PLAYER };
                if s.color != color {
                    s.color = color;
                    row.set(s);
                }
            });
            f.active = active as u32;
            ctx.set_global(f);
        });
}

wecs_guest::register_mod!(setup);
