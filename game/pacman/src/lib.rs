//! Pac-Man, implemented entirely as a WECS mod.
//!
//! The engine only knows how to draw sprites and text and how to deliver
//! input; every rule below — maze collision, ghost AI, pellets, scoring,
//! lives, the round state machine — runs inside this WebAssembly module.
//!
//! Components defined here are public API for addon mods: `pacman::Game` is
//! the global game state, `pacman::Player` / `pacman::Ghost` /
//! `pacman::Pellet` mark the actors, and the `PelletEaten` / `GhostEaten` /
//! `RoundStarted` events are extension points (see `game/pacman_bonus`).

use pacman_core::maze;
use pacman_core::maze::{
    bfs_field, dir_vec, field_at, nearest_open, opposite, step, Maze, DIR_DOWN, DIR_LEFT,
    DIR_NONE, DIR_RIGHT, DIR_UP, TILE,
};
use pacman_core::rng::Rng;
use std::cell::RefCell;
use wecs_guest::prelude::*;

thread_local! {
    /// Gameplay-variety RNG (see `pacman_core::rng` for why it is not world
    /// state). Used for direction tie-breaking, so ghosts do not always pick
    /// the same corridor when two routes are equally short.
    static RNG: RefCell<Rng> = RefCell::new(Rng::from_entropy(0x9AC0));
}

/// Geometry is *derived* data: regenerated from the published [`MazeSeed`]
/// whenever it changes (fresh run, restart, next level), never stored in the
/// world.
use pacman_core::mazegen::cached as maze_for;

/// A fresh maze seed from OS entropy.
fn roll_seed() -> u64 {
    let mut r = Rng::from_entropy(0x5EED);
    (r.next_u32() as u64) << 32 | r.next_u32() as u64
}

// ---------------- engine builtin mirrors ----------------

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
#[component(pod, import = "engine::Input")]
#[repr(C)]
struct EngineInput {
    dir_x: f32,
    dir_y: f32,
    held: u32,
    pressed: u32,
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

mod button {
    pub const UP: u32 = 1 << 0;
    pub const DOWN: u32 = 1 << 1;
    pub const LEFT: u32 = 1 << 2;
    pub const RIGHT: u32 = 1 << 3;
    pub const ACTION: u32 = 1 << 4;
    pub const RESTART: u32 = 1 << 5;
    pub const PAUSE: u32 = 1 << 6;
}

mod sprite_kind {
    pub const PAC_WIDE: u32 = 0;
    pub const PAC_MID: u32 = 1;
    pub const PAC_CLOSED: u32 = 2;
    pub const GHOST: u32 = 3;
    pub const GHOST_SCARED: u32 = 4;
    pub const GHOST_EYES: u32 = 5;
    pub const PELLET: u32 = 6;
    pub const POWER: u32 = 7;
    pub const WALL: u32 = 8;
    pub const DOOR: u32 = 9;
    pub const HEART: u32 = 11;
    pub const GHOST_SCARED_BLINK: u32 = 12;
}

// Packed 0xRRGGBBAA colours.
const C_WALL: u32 = 0x2A44E0FF;
const C_DOOR: u32 = 0xF7B8D0FF;
const C_PELLET: u32 = 0xFFE9B0FF;
const C_POWER: u32 = 0xFFC04AFF;
const C_PLAYER: u32 = 0xFFE100FF;
const C_TEXT: u32 = 0xF2F2F2FF;
const C_ALERT: u32 = 0xFF5A5AFF;
const GHOST_COLORS: [u32; 4] = [0xFF1F1FFF, 0xFFB8FFFF, 0x22E0FFFF, 0xFFA83CFF];
const C_EYES: u32 = 0xF0F0FFFF;

// ---------------- gameplay components ----------------

/// Global game state. Addon mods may read (and, with care, write) this.
#[derive(Component, Clone, Copy, Default)]
#[component(pod)]
#[repr(C)]
struct Game {
    /// 0 ready, 1 playing, 2 dying, 3 game over, 4 level clear, 5 paused,
    /// 6 restart pending, 7 next-level rebuild pending.
    state: u32,
    score: i32,
    lives: i32,
    level: i32,
    pellets_left: i32,
    combo: i32,
    /// Countdown for the current state, seconds.
    timer: f32,
    /// Remaining frightened time, seconds.
    frightened: f32,
    /// Player position and facing, published for systems on other entities.
    px: f32,
    py: f32,
    pdir: u32,
    high: i32,
}

#[derive(Component, Clone, Copy, Default)]
#[component(pod)]
#[repr(C)]
struct Player {
    dir: u32,
    want: u32,
    speed: f32,
    /// Mouth animation phase, 0..2.
    anim: f32,
}

#[derive(Component, Clone, Copy, Default)]
#[component(pod)]
#[repr(C)]
struct Ghost {
    /// 0 blinky, 1 pinky, 2 inky, 3 clyde.
    kind: u32,
    dir: u32,
    /// 0 scatter, 1 chase, 2 frightened, 3 eaten.
    mode: u32,
    /// Scatter/chase alternation timer.
    timer: f32,
}

#[derive(Component, Clone, Copy, Default)]
#[component(pod)]
#[repr(C)]
struct Pellet {
    power: u32,
    _pad: u32,
}

/// Ownership marker for maze tiles, so the whole board belongs to this mod.
#[derive(Component, Clone, Copy, Default)]
#[component(pod)]
#[repr(C)]
struct Wall {
    door: u32,
    _pad: u32,
}

/// Binds a HUD label entity to a value from [`Game`].
#[derive(Component, Clone, Copy, Default)]
#[component(pod)]
#[repr(C)]
struct Hud {
    /// 0 score, 1 level, 2 message, 3 sub-message, 4 lives.
    which: u32,
    _pad: u32,
}

/// One life icon; `index` is its slot in the row of hearts.
#[derive(Component, Clone, Copy, Default)]
#[component(pod)]
#[repr(C)]
struct LifeIcon {
    index: i32,
    _pad: u32,
}

/// The published maze seed. Any mod derives the exact level geometry from
/// this via `pacman_core::mazegen::generate(seed)` — one shared algorithm
/// instead of hardcoded positions or cross-mod asset files.
#[derive(Component, Clone, Copy, Default)]
#[component(pod)]
#[repr(C)]
struct MazeSeed {
    seed: u64,
}

/// Extension point: an entity carrying this (plus a `Transform2D`) is a
/// temporary wall. Every mover — player and ghosts — routes around it. Mods
/// spawn and despawn these freely (see the bricks mod).
#[derive(Component, Clone, Copy, Default)]
#[component(pod)]
#[repr(C)]
struct Blocker {
    _pad: u64,
}

/// This frame's blocker tiles, collected into a fixed-capacity POD global so
/// the movement systems can consume them without a second query.
#[derive(Component, Clone, Copy, Default)]
#[component(pod)]
#[repr(C)]
struct BlockSet {
    count: u32,
    _pad: u32,
    cols: [i32; 8],
    rows: [i32; 8],
}

impl BlockSet {
    fn tiles(&self) -> Vec<(i32, i32)> {
        (0..self.count.min(8) as usize).map(|i| (self.cols[i], self.rows[i])).collect()
    }
}

// ---------------- events (public extension points) ----------------

#[derive(Event, Clone, Copy)]
#[repr(C)]
struct PelletEaten {
    x: f32,
    y: f32,
    power: u32,
    pellets_left: i32,
}

#[derive(Event, Clone, Copy)]
#[repr(C)]
struct GhostEaten {
    x: f32,
    y: f32,
    combo: i32,
    _pad: u32,
}

#[derive(Event, Clone, Copy)]
#[repr(C)]
struct RoundStarted {
    level: i32,
    lives: i32,
}

// ---------------- state ids ----------------

const ST_READY: u32 = 0;
const ST_PLAYING: u32 = 1;
const ST_DYING: u32 = 2;
const ST_GAME_OVER: u32 = 3;
const ST_CLEAR: u32 = 4;
const ST_PAUSED: u32 = 5;
/// Transient: `reset_board` rebuilds pellets and zeroes the run next frame.
const ST_RESTART: u32 = 6;
/// Transient: next level — new maze, run continues (score/lives kept).
const ST_REBUILD: u32 = 7;

const PLAYER_SPEED: f32 = 6.6 * TILE;
const GHOST_SPEED: f32 = 5.6 * TILE;
const FRIGHT_SPEED: f32 = 3.6 * TILE;
const EATEN_SPEED: f32 = 11.0 * TILE;
const FRIGHT_TIME: f32 = 7.0;
const START_LIVES: i32 = 5;
const MAX_LIFE_ICONS: i32 = 5;

fn spawn_actor_transform(m: &Maze, tile: (i32, i32)) -> Transform2D {
    let (x, y) = m.tile_center(tile.0, tile.1);
    Transform2D { x, y, rot: 0.0, scale: 1.0 }
}

fn setup(app: &mut ModApp) {
    // Engine builtins (imports), own components, events.
    app.component::<Transform2D>();
    app.component::<EngineSprite>();
    app.component::<EngineInput>();
    app.component::<EngineLabel>();
    app.component::<Game>();
    app.component::<Player>();
    app.component::<Ghost>();
    app.component::<Pellet>();
    app.component::<Wall>();
    app.component::<Hud>();
    app.component::<LifeIcon>();
    app.component::<MazeSeed>();
    app.component::<Blocker>();
    app.component::<BlockSet>();
    app.event::<PelletEaten>();
    app.event::<GhostEaten>();
    app.event::<RoundStarted>();

    // ---------------- startup ----------------
    app.add_system("spawn_world", Schedule::Startup).run(move |_ctx| {
        // The maze is generated, not loaded: a fresh seed per run, published
        // to every mod as a global.
        let seed = roll_seed();
        let m = maze_for(seed);
        Spawner::new().with(MazeSeed { seed }).spawn();
        spawn_walls(&m);
        spawn_pellets(&m);

        // Player carries `engine::Input`: the engine writes the current input
        // state into every entity that has it.
        Spawner::new()
            .with(spawn_actor_transform(&m, m.player_spawn))
            .with(EngineSprite {
                kind: sprite_kind::PAC_MID,
                color: C_PLAYER,
                size: TILE * 1.6,
                layer: 3.0,
            })
            .with(Player { dir: DIR_LEFT, want: DIR_NONE, speed: PLAYER_SPEED, anim: 0.0 })
            .with(EngineInput::default())
            .spawn();

        for kind in 0..4u32 {
            Spawner::new()
                .with(spawn_actor_transform(&m, m.ghost_spawns[kind as usize]))
                .with(EngineSprite {
                    kind: sprite_kind::GHOST,
                    color: GHOST_COLORS[kind as usize],
                    size: TILE * 1.6,
                    layer: 4.0,
                })
                .with(Ghost { kind, dir: DIR_UP, mode: 0, timer: 7.0 })
                .spawn();
        }

        // Global state singleton.
        Spawner::new()
            .with(Game {
                state: ST_READY,
                lives: START_LIVES,
                level: 1,
                pellets_left: m.pellets.len() as i32,
                timer: 0.9,
                pdir: DIR_LEFT,
                ..Game::default()
            })
            .spawn();

        // Blocker collection target (starts empty).
        Spawner::new().with(BlockSet::default()).spawn();

        // HUD labels (engine renders them; this mod owns their values).
        for (which, slot, kind) in
            [(0u32, 0u32, 1u32), (1, 1, 3), (2, 2, 4), (3, 3, 4), (4, 4, 2)]
        {
            Spawner::new()
                .with(EngineLabel { slot, kind, value: 0, color: C_TEXT })
                .with(Hud { which, _pad: 0 })
                .spawn();
        }
    });

    // Life icons: a row of hearts below the maze, one per remaining life.
    // Generated mazes always use the same canvas size, so this is layout,
    // not geometry.
    app.add_system("spawn_life_icons", Schedule::Startup).run(move |_ctx| {
        for i in 0..MAX_LIFE_ICONS {
            let x = TILE * (1.5 + i as f32 * 1.2);
            let y = -(pacman_core::mazegen::H as f32 * TILE) / 2.0 + maze::ORIGIN_Y - TILE * 0.35;
            Spawner::new()
                .with(Transform2D { x, y, rot: 0.0, scale: 1.0 })
                .with(EngineSprite {
                    kind: sprite_kind::HEART,
                    color: C_PLAYER,
                    size: TILE * 0.95,
                    layer: 5.0,
                })
                .with(LifeIcon { index: i, _pad: 0 })
                .spawn();
        }
    });

    // ---------------- input ----------------
    app.add_system("read_input", Schedule::Update)
        .writes::<Player>()
        .reads::<EngineInput>()
        .writes_global::<Game>()
        .run(move |ctx| {
            let mut g = ctx.global::<Game>().unwrap_or_default();
            let mut changed = false;
            ctx.for_each(|row| {
                let inp: EngineInput = row.get();
                let mut p: Player = row.get();
                let want = if inp.held & button::LEFT != 0 {
                    DIR_LEFT
                } else if inp.held & button::RIGHT != 0 {
                    DIR_RIGHT
                } else if inp.held & button::UP != 0 {
                    DIR_UP
                } else if inp.held & button::DOWN != 0 {
                    DIR_DOWN
                } else {
                    DIR_NONE
                };
                if want != DIR_NONE && want != p.want {
                    p.want = want;
                    row.set(p);
                }

                // "PRESS SPACE TO START" means exactly that: rounds begin on
                // the key, never on a timer. The short countdown after a
                // respawn only debounces the transition.
                if inp.pressed & button::ACTION != 0 && g.state == ST_READY && g.timer == 0.0 {
                    g.state = ST_PLAYING;
                    row.emit(RoundStarted { level: g.level, lives: g.lives });
                    changed = true;
                }
                if inp.pressed & button::PAUSE != 0 {
                    g.state = match g.state {
                        ST_PLAYING => ST_PAUSED,
                        ST_PAUSED => ST_PLAYING,
                        other => other,
                    };
                    changed = true;
                }
                // Restart is accepted from any state (the mod menu injects it
                // after applying a new loadout).
                if inp.pressed & button::RESTART != 0 && g.state != ST_RESTART {
                    g.state = ST_RESTART;
                    changed = true;
                }
            });
            if changed {
                ctx.set_global(g);
            }
        });

    // ---------------- board rebuilds ----------------
    // Both a full restart (R) and a level clear reroll the maze: a fresh
    // seed is published, the walls are torn down and rebuilt, and
    // `reset_board` follows with the pellets. Player/ghost placement follows
    // from the READY state on the new geometry.
    app.add_system("reset_walls", Schedule::Update)
        .after("read_input")
        .reads::<Wall>()
        .reads_global::<Game>()
        .writes_global::<MazeSeed>()
        .run(move |ctx| {
            let Some(g) = ctx.global::<Game>() else { return };
            if g.state != ST_RESTART && g.state != ST_REBUILD {
                return;
            }
            let seed = roll_seed();
            ctx.set_global(MazeSeed { seed });
            ctx.for_each(|row| row.despawn());
            spawn_walls(&maze_for(seed));
        });

    app.add_system("reset_board", Schedule::Update)
        .after("reset_walls")
        .before("move_player")
        .reads::<Pellet>()
        .reads_global::<MazeSeed>()
        .writes_global::<Game>()
        .run(move |ctx| {
            let (Some(g), Some(ms)) = (ctx.global::<Game>(), ctx.global::<MazeSeed>()) else {
                return;
            };
            if g.state != ST_RESTART && g.state != ST_REBUILD {
                return;
            }
            let m = maze_for(ms.seed);
            ctx.for_each(|row| row.despawn());
            spawn_pellets(&m);
            let fresh = if g.state == ST_RESTART {
                // Full restart: everything back to square one.
                Game { lives: START_LIVES, level: 1, ..Game::default() }
            } else {
                // Next level: the run continues on the new maze.
                Game { score: g.score, lives: g.lives, level: g.level, ..Game::default() }
            };
            ctx.set_global(Game {
                state: ST_READY,
                pellets_left: m.pellets.len() as i32,
                timer: 0.9,
                pdir: DIR_LEFT,
                high: g.high,
                ..fresh
            });
        });

    // ---------------- dynamic blockers ----------------
    // Gather every `Blocker` entity's tile into the `BlockSet` global before
    // anything moves; the movement systems treat those tiles as walls.
    app.add_system("collect_blockers", Schedule::Update)
        .after("read_input")
        .before("move_player")
        .reads::<Transform2D>()
        .with::<Blocker>()
        .reads_global::<MazeSeed>()
        .writes_global::<BlockSet>()
        .run(move |ctx| {
            let Some(ms) = ctx.global::<MazeSeed>() else { return };
            let m = maze_for(ms.seed);
            let mut bs = BlockSet::default();
            ctx.for_each(|row| {
                let t: Transform2D = row.get();
                if (bs.count as usize) < bs.cols.len() {
                    let (c, r) = m.tile_at(t.x, t.y);
                    bs.cols[bs.count as usize] = c.rem_euclid(m.w);
                    bs.rows[bs.count as usize] = r;
                    bs.count += 1;
                }
            });
            ctx.set_global(bs);
        });

    // ---------------- player movement ----------------
    app.add_system("move_player", Schedule::Update)
        .after("read_input")
        .writes::<Transform2D>()
        .writes::<Player>()
        .writes::<EngineSprite>()
        .writes_global::<Game>()
        .reads_global::<MazeSeed>()
        .reads_global::<BlockSet>()
        .run(move |ctx| {
            let dt = ctx.dt();
            let Some(mut g) = ctx.global::<Game>() else { return };
            let Some(ms) = ctx.global::<MazeSeed>() else { return };
            let m = maze_for(ms.seed);
            let blocked = ctx.global::<BlockSet>().unwrap_or_default().tiles();
            let playing = g.state == ST_PLAYING;
            let respawn = g.state == ST_READY;
            let (mut px, mut py, mut pdir) = (g.px, g.py, g.pdir);

            ctx.for_each(|row| {
                let mut t: Transform2D = row.get();
                let mut p: Player = row.get();

                if respawn {
                    t = spawn_actor_transform(&m, m.player_spawn);
                    p.dir = DIR_LEFT;
                    p.want = DIR_NONE;
                    p.anim = 0.0;
                    // Reclaim tuning fields other mods may have written (e.g.
                    // a speed boost), so removing such a mod leaves no residue.
                    p.speed = PLAYER_SPEED;
                } else if playing {
                    let want = p.want;
                    let (nx, ny, ndir) =
                        step(&m, t.x, t.y, p.dir, p.speed * dt, false, &blocked, |_, dir| {
                            if want == DIR_NONE { dir } else { want }
                        });
                    let moved = (nx - t.x).abs() + (ny - t.y).abs() > 0.0001;
                    t.x = nx;
                    t.y = ny;
                    p.dir = ndir;
                    if moved {
                        p.anim = (p.anim + dt * 9.0) % 2.0;
                    }
                }

                // Face the travel direction; the sprite art points +x.
                t.rot = match p.dir {
                    DIR_LEFT => std::f32::consts::PI,
                    DIR_UP => std::f32::consts::FRAC_PI_2,
                    DIR_DOWN => -std::f32::consts::FRAC_PI_2,
                    _ => 0.0,
                };
                let mut s: EngineSprite = row.get();
                // Four-frame chomp cycle: wide, mid, closed, mid.
                let phase = ((p.anim * 2.0) as usize) % 4;
                s.kind = [
                    sprite_kind::PAC_WIDE,
                    sprite_kind::PAC_MID,
                    sprite_kind::PAC_CLOSED,
                    sprite_kind::PAC_MID,
                ][phase];
                // Powered up (ghosts edible): visibly bigger, with a hungry
                // pulse that fades as the effect runs out.
                s.size = if playing && g.frightened > 0.0 {
                    TILE * (1.95 + 0.18 * (g.frightened * 9.0).sin())
                } else {
                    TILE * 1.6
                };
                if g.state == ST_DYING {
                    // Death: spin and shrink away until the respawn.
                    s.kind = sprite_kind::PAC_WIDE;
                    t.rot = (1.4 - g.timer) * 14.0;
                    t.scale = (g.timer / 1.4).clamp(0.05, 1.0);
                } else if !playing && !respawn {
                    s.kind = sprite_kind::PAC_CLOSED;
                }
                row.set(s);
                row.set(t);
                row.set(p);

                px = t.x;
                py = t.y;
                pdir = p.dir;
            });

            if g.px != px || g.py != py || g.pdir != pdir {
                g.px = px;
                g.py = py;
                g.pdir = pdir;
                ctx.set_global(g);
            }
        });

    // ---------------- pellets ----------------
    app.add_system("eat_pellets", Schedule::Update)
        .after("move_player")
        .reads::<Transform2D>()
        .reads::<Pellet>()
        .writes_global::<Game>()
        .reads_global::<MazeSeed>()
        .run(move |ctx| {
            let Some(mut g) = ctx.global::<Game>() else { return };
            if g.state != ST_PLAYING {
                return;
            }
            let Some(ms) = ctx.global::<MazeSeed>() else { return };
            let m = maze_for(ms.seed);
            let ptile = m.tile_at(g.px, g.py);
            let mut eaten: Vec<(f32, f32, u32)> = Vec::new();

            ctx.for_each(|row| {
                let t: Transform2D = row.get();
                let p: Pellet = row.get();
                if m.tile_at(t.x, t.y) == ptile {
                    eaten.push((t.x, t.y, p.power));
                    row.despawn();
                }
            });

            for (x, y, power) in eaten {
                g.pellets_left -= 1;
                if power != 0 {
                    g.score += 50;
                    g.frightened = FRIGHT_TIME;
                    g.combo = 0;
                } else {
                    g.score += 10;
                }
                ctx.emit(PelletEaten { x, y, power, pellets_left: g.pellets_left });
            }
            if g.score > g.high {
                g.high = g.score;
            }
            if g.pellets_left <= 0 && g.state == ST_PLAYING {
                g.state = ST_CLEAR;
                g.timer = 2.5;
            }
            ctx.set_global(g);
        });

    // ---------------- pellet fx ----------------
    // Power pellets blink; the tiny ones stay steady. Sparse write-back means
    // only the four power pellets actually cross the boundary, and only on
    // toggle frames.
    app.add_system("pellet_fx", Schedule::Update)
        .writes::<EngineSprite>()
        .reads::<Pellet>()
        .run(move |ctx| {
            let lit = (ctx.frame() / 14).is_multiple_of(2);
            let color = if lit { C_POWER } else { 0xFFC04A3A };
            ctx.for_each(|row| {
                let p: Pellet = row.get();
                if p.power == 0 {
                    return;
                }
                let mut s: EngineSprite = row.get();
                if s.color != color {
                    s.color = color;
                    row.set(s);
                }
            });
        });

    // ---------------- ghosts ----------------
    app.add_system("move_ghosts", Schedule::Update)
        .after("move_player")
        .writes::<Transform2D>()
        .writes::<Ghost>()
        .writes::<EngineSprite>()
        .reads_global::<Game>()
        .reads_global::<MazeSeed>()
        .reads_global::<BlockSet>()
        .run(move |ctx| {
            let dt = ctx.dt();
            let Some(g) = ctx.global::<Game>() else { return };
            let Some(ms) = ctx.global::<MazeSeed>() else { return };
            let m = maze_for(ms.seed);
            let blocked = ctx.global::<BlockSet>().unwrap_or_default().tiles();
            let playing = g.state == ST_PLAYING;
            let respawn = g.state == ST_READY;
            let ptile = m.tile_at(g.px, g.py);
            // Shared flee field: BFS distance from the player, computed once
            // per frame and reused by every frightened ghost decision.
            let flee_field = if playing && g.frightened > 0.0 {
                Some(bfs_field(&m, ptile, true))
            } else {
                None
            };

            ctx.for_each(|row| {
                let mut t: Transform2D = row.get();
                let mut gh: Ghost = row.get();
                let mut s: EngineSprite = row.get();

                if respawn {
                    t = spawn_actor_transform(&m, m.ghost_spawns[gh.kind as usize]);
                    gh.dir = DIR_UP;
                    gh.mode = 0;
                    gh.timer = 7.0 + gh.kind as f32 * 0.7;
                } else if playing {
                    // Mode bookkeeping: frightened overrides scatter/chase;
                    // eaten ghosts head home and revive there.
                    if gh.mode == 3 {
                        let home = m.ghost_spawns[gh.kind as usize];
                        if m.tile_at(t.x, t.y) == home {
                            gh.mode = 1;
                            gh.timer = 5.0;
                        }
                    } else if g.frightened > 0.0 {
                        gh.mode = 2;
                    } else if gh.mode == 2 {
                        gh.mode = 1;
                        gh.timer = 5.0;
                    } else {
                        gh.timer -= dt;
                        if gh.timer <= 0.0 {
                            gh.mode = if gh.mode == 0 { 1 } else { 0 };
                            gh.timer = if gh.mode == 0 { 5.0 } else { 18.0 };
                        }
                    }

                    let speed = match gh.mode {
                        2 => FRIGHT_SPEED,
                        3 => EATEN_SPEED,
                        _ => GHOST_SPEED,
                    };
                    let ghost_snapshot = gh;
                    let flee = flee_field.as_deref();
                    let (nx, ny, ndir) =
                        step(&m, t.x, t.y, gh.dir, speed * dt, true, &blocked, |tile, dir| {
                            let mut probe = ghost_snapshot;
                            probe.dir = dir;
                            choose_ghost_dir(&m, &probe, tile, ptile, g.pdir, flee, &blocked)
                        });
                    t.x = nx;
                    t.y = ny;
                    gh.dir = ndir;
                }

                // Appearance follows mode; frightened ghosts blink at the end.
                let (kind, color) = match gh.mode {
                    2 => {
                        let blink =
                            g.frightened < 2.0 && ((g.frightened * 6.0) as u32).is_multiple_of(2);
                        let kind = if blink {
                            sprite_kind::GHOST_SCARED_BLINK
                        } else {
                            sprite_kind::GHOST_SCARED
                        };
                        (kind, 0xFFFFFFFF)
                    }
                    3 => (sprite_kind::GHOST_EYES, C_EYES),
                    _ => (sprite_kind::GHOST, GHOST_COLORS[gh.kind as usize]),
                };
                s.kind = kind;
                s.color = color;

                row.set(s);
                row.set(t);
                row.set(gh);
            });
        });

    // ---------------- collisions ----------------
    app.add_system("ghost_collide", Schedule::Update)
        .after("move_ghosts")
        .reads::<Transform2D>()
        .writes::<Ghost>()
        .writes_global::<Game>()
        .run(move |ctx| {
            let Some(mut g) = ctx.global::<Game>() else { return };
            if g.state != ST_PLAYING {
                return;
            }
            let mut hits: Vec<(f32, f32)> = Vec::new();
            let mut died = false;

            ctx.for_each(|row| {
                let t: Transform2D = row.get();
                let mut gh: Ghost = row.get();
                if gh.mode == 3 {
                    return;
                }
                let close = (t.x - g.px).abs() < TILE * 0.6 && (t.y - g.py).abs() < TILE * 0.6;
                if !close {
                    return;
                }
                if gh.mode == 2 {
                    gh.mode = 3; // eaten: eyes run home
                    row.set(gh);
                    hits.push((t.x, t.y));
                } else {
                    died = true;
                }
            });

            for (x, y) in hits {
                g.combo += 1;
                let points = 200 * (1 << (g.combo.min(4) - 1).max(0));
                g.score += points;
                ctx.emit(GhostEaten { x, y, combo: g.combo, _pad: 0 });
            }
            if died {
                g.lives -= 1;
                g.state = ST_DYING;
                g.timer = 1.4;
                g.frightened = 0.0;
            }
            if g.score > g.high {
                g.high = g.score;
            }
            ctx.set_global(g);
        });

    // ---------------- round state machine ----------------
    app.add_system("game_flow", Schedule::Update)
        .after("ghost_collide")
        .writes_global::<Game>()
        .run(move |ctx| {
            let dt = ctx.dt();
            let Some(mut g) = ctx.global::<Game>() else { return };
            if g.frightened > 0.0 {
                g.frightened = (g.frightened - dt).max(0.0);
                if g.frightened == 0.0 {
                    g.combo = 0;
                }
            }
            if g.timer > 0.0 {
                g.timer = (g.timer - dt).max(0.0);
            }

            // READY never times out into PLAYING: starting a round is the
            // player's call (Space), handled in `read_input`.
            match g.state {
                ST_DYING if g.timer == 0.0 => {
                    if g.lives > 0 {
                        g.state = ST_READY;
                        g.timer = 0.9;
                    } else {
                        g.state = ST_GAME_OVER;
                    }
                }
                ST_CLEAR if g.timer == 0.0 => {
                    // Next level: reroll the maze. `reset_walls` and
                    // `reset_board` do the rebuild next frame.
                    g.level += 1;
                    g.state = ST_REBUILD;
                }
                _ => {}
            }
            ctx.set_global(g);
        });

    // ---------------- HUD ----------------
    app.add_system("update_hud", Schedule::Update)
        .after("game_flow")
        .writes::<EngineLabel>()
        .reads::<Hud>()
        .reads_global::<Game>()
        .run(move |ctx| {
            let Some(g) = ctx.global::<Game>() else { return };
            ctx.for_each(|row| {
                let h: Hud = row.get();
                let mut l: EngineLabel = row.get();
                let (value, color) = match h.which {
                    0 => (g.score, C_TEXT),
                    1 => (g.level, C_TEXT),
                    2 => (
                        match g.state {
                            ST_READY => 1,
                            ST_GAME_OVER => 2,
                            ST_CLEAR => 7,
                            ST_PAUSED => 4,
                            _ => 0,
                        },
                        match g.state {
                            ST_GAME_OVER => C_ALERT,
                            ST_CLEAR => C_POWER,
                            _ => C_PLAYER,
                        },
                    ),
                    3 => (
                        match g.state {
                            ST_READY => 5,
                            ST_GAME_OVER => 6,
                            _ => 0,
                        },
                        C_TEXT,
                    ),
                    _ => (g.lives, C_PLAYER),
                };
                if l.value != value || l.color != color {
                    l.value = value;
                    l.color = color;
                    row.set(l);
                }
            });
        });

    // Hearts fade out as lives are lost (state stays in the world, as always).
    app.add_system("life_icons", Schedule::Update)
        .after("game_flow")
        .writes::<EngineSprite>()
        .reads::<LifeIcon>()
        .reads_global::<Game>()
        .run(move |ctx| {
            let Some(g) = ctx.global::<Game>() else { return };
            ctx.for_each(|row| {
                let icon: LifeIcon = row.get();
                let mut s: EngineSprite = row.get();
                let color = if icon.index < g.lives { C_PLAYER } else { 0x00000000 };
                if s.color != color {
                    s.color = color;
                    row.set(s);
                }
            });
        });
}

fn spawn_walls(m: &Maze) {
    for (col, row, is_door) in m.wall_tiles() {
        let (x, y) = m.tile_center(col, row);
        Spawner::new()
            .with(Transform2D { x, y, rot: 0.0, scale: 1.0 })
            .with(EngineSprite {
                kind: if is_door { sprite_kind::DOOR } else { sprite_kind::WALL },
                color: if is_door { C_DOOR } else { C_WALL },
                size: TILE,
                layer: 0.0,
            })
            .with(Wall { door: is_door as u32, _pad: 0 })
            .spawn();
    }
}

fn spawn_pellets(m: &Maze) {
    let n = m.pellets.len() as u32;
    let mut transforms = Vec::with_capacity(n as usize);
    let mut sprites = Vec::with_capacity(n as usize);
    let mut pellets = Vec::with_capacity(n as usize);
    for &(col, row, power) in &m.pellets {
        let (x, y) = m.tile_center(col, row);
        transforms.push(Transform2D { x, y, rot: 0.0, scale: 1.0 });
        sprites.push(EngineSprite {
            kind: if power { sprite_kind::POWER } else { sprite_kind::PELLET },
            color: if power { C_POWER } else { C_PELLET },
            size: TILE,
            layer: 1.0,
        });
        pellets.push(Pellet { power: power as u32, _pad: 0 });
    }
    BatchSpawn::new(n)
        .column(&transforms)
        .column(&sprites)
        .column(&pellets)
        .spawn();
}

/// Ghost AI: at each tile centre, pick the next step by true shortest path.
///
/// Chase/scatter/eaten run a BFS from the target tile and descend the distance
/// field; frightened ghosts climb a shared distance-from-player field, i.e.
/// they flee along real corridors instead of hugging a wall toward a corner.
/// The candidate directions are visited in a **freshly shuffled order every
/// decision**, so equally good routes are picked at random instead of the
/// arcade's fixed UP > LEFT > DOWN > RIGHT bias — two runs of the same level
/// play out differently. The maze is 868 tiles, so a BFS per decision costs
/// microseconds — and decisions only happen at tile centres.
fn choose_ghost_dir(
    m: &Maze,
    gh: &Ghost,
    tile: (i32, i32),
    player_tile: (i32, i32),
    player_dir: u32,
    flee_field: Option<&[u16]>,
    blocked: &[(i32, i32)],
) -> u32 {
    let no_reverse = gh.mode != 3;
    let legal = |dir: u32| {
        let (dx, dy) = dir_vec(dir);
        let t = ((tile.0 + dx).rem_euclid(m.w), tile.1 - dy);
        m.walkable(t.0, t.1, true) && !blocked.contains(&t)
    };
    let (dirs, jitter) = RNG.with(|r| {
        let mut r = r.borrow_mut();
        (r.shuffled_dirs(), r.below(8))
    });

    // Frightened: maximise real path distance from the player, with a random
    // jitter so four ghosts do not collapse onto one escape route.
    if gh.mode == 2 {
        if let Some(field) = flee_field {
            let mut best = None;
            for dir in dirs {
                if (no_reverse && dir == opposite(gh.dir)) || !legal(dir) {
                    continue;
                }
                let (dx, dy) = dir_vec(dir);
                let d = field_at(m, field, tile.0 + dx, tile.1 - dy);
                if d == u16::MAX {
                    continue;
                }
                let score = (d as u32) * 8 + jitter;
                if best.is_none_or(|(bs, _)| score > bs) {
                    best = Some((score, dir));
                }
            }
            if let Some((_, dir)) = best {
                return dir;
            }
        }
        return opposite(gh.dir);
    }

    let (pdx, pdy) = dir_vec(player_dir);
    let target = match gh.mode {
        // Eaten: head back to the ghost house.
        3 => m.ghost_spawns[gh.kind as usize],
        // Scatter: each ghost patrols its own corner.
        0 => [(m.w - 3, 1), (2, 1), (m.w - 2, m.h - 2), (1, m.h - 2)][gh.kind as usize],
        // Chase: the classic personalities (Inky simplified).
        _ => match gh.kind {
            0 => player_tile,
            1 => (player_tile.0 + pdx * 4, player_tile.1 - pdy * 4),
            2 => (player_tile.0 + pdx * 2, player_tile.1 - pdy * 2),
            _ => {
                let d = (player_tile.0 - tile.0).pow(2) + (player_tile.1 - tile.1).pow(2);
                if d > 64 { player_tile } else { (1, m.h - 2) }
            }
        },
    };

    // Inside the ghost house the only useful goal is the exit above the door.
    let target = if gh.mode != 3 && m.in_house(tile.0, tile.1) {
        m.house_exit
    } else {
        nearest_open(m, target, true)
    };

    let field = bfs_field(m, target, true);
    let mut best = None;
    for dir in dirs {
        if (no_reverse && dir == opposite(gh.dir)) || !legal(dir) {
            continue;
        }
        let (dx, dy) = dir_vec(dir);
        let d = field_at(m, field.as_slice(), tile.0 + dx, tile.1 - dy);
        if d == u16::MAX {
            continue;
        }
        if best.is_none_or(|(bd, _)| d < bd) {
            best = Some((d, dir));
        }
    }
    match best {
        Some((_, dir)) => dir,
        // Nothing legal without reversing: reverse.
        None => opposite(gh.dir),
    }
}

wecs_guest::register_mod!(setup);
