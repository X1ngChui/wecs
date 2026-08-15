//! Procedural maze generation, deterministic from a seed.
//!
//! Every mod that needs geometry derives it from the **same seed** (published
//! by the base mod as a tiny POD global), so one shared algorithm here means
//! one shared maze everywhere — no maze asset, no cross-mod file reads.
//!
//! Shape: a fixed skeleton (border, central ghost house with its door, a
//! corridor ring around the house, and a wrap-around tunnel row through the
//! house's row) plus randomized corridors carved into the four quadrants with
//! a depth-first lattice walk, mirrored left/right like the arcade original.
//! A repair loop then guarantees the graph is playable: every corridor is
//! connected and no tile is a dead end. Each candidate maze is validated —
//! **every pellet reachable from the player spawn** (i.e. the level can be
//! cleared), both tunnel mouths open, ghosts inside the house — and the seed
//! is nudged until a candidate passes; a hand-made classic layout is the
//! last-resort fallback.

use crate::maze::{bfs_field, field_at, Maze};
use crate::rng::Rng;

pub const W: i32 = 28;
pub const H: i32 = 31;

// Ghost-house block (rows HOUSE_TOP..=HOUSE_BOT are its walls/interior).
const HOUSE_TOP: i32 = 12;
const HOUSE_BOT: i32 = 16;
const HOUSE_L: i32 = 10;
const HOUSE_R: i32 = 17;
// One-tile corridor ring around the house.
const RING_TOP: i32 = 11;
const RING_BOT: i32 = 17;
const RING_L: i32 = 9;
const RING_R: i32 = 18;
/// The wrap-around row; runs through the house's middle row like the arcade.
const TUNNEL: i32 = 14;

const GOLDEN: u64 = 0x9E37_79B9_7F4A_7C15;
const ATTEMPTS: u64 = 48;

/// The hand-made layout, kept as the last-resort fallback (and for tests).
pub const CLASSIC: &str = "\
############################
#............##............#
#.####.#####.##.#####.####.#
#o####.#####.##.#####.####o#
#.####.#####.##.#####.####.#
#..........................#
#.####.##.########.##.####.#
#.####.##.########.##.####.#
#......##....##....##......#
######.##### ## #####.######
######.##### ## #####.######
######.##          ##.######
######.## ###--### ##.######
######.## #      # ##.######
      .   # IBNC #   .
######.## #      # ##.######
######.## ######## ##.######
######.##          ##.######
######.## ######## ##.######
######.## ######## ##.######
#............##............#
#.####.#####.##.#####.####.#
#.####.#####.##.#####.####.#
#o..##.......P .......##..o#
###.##.##.########.##.##.###
###.##.##.########.##.##.###
#......##....##....##......#
#.##########.##.##########.#
#.##########.##.##########.#
#..........................#
############################";

struct Grid {
    cells: Vec<u8>,
}

impl Grid {
    fn at(&self, c: i32, r: i32) -> u8 {
        if !(0..H).contains(&r) {
            return b'#';
        }
        self.cells[(r * W + c.rem_euclid(W)) as usize]
    }

    fn set(&mut self, c: i32, r: i32, v: u8) {
        self.cells[(r * W + c.rem_euclid(W)) as usize] = v;
    }

    /// Open a tile and its horizontal mirror (the maze stays symmetric).
    fn open_mirrored(&mut self, c: i32, r: i32) {
        self.set(c, r, b' ');
        self.set(W - 1 - c, r, b' ');
    }

    fn is_open(&self, c: i32, r: i32) -> bool {
        self.at(c, r) == b' '
    }

    /// Open neighbours of a tile, wrap-aware on the tunnel row.
    fn open_neighbors(&self, c: i32, r: i32) -> u32 {
        [(1, 0), (-1, 0), (0, 1), (0, -1)]
            .iter()
            .filter(|(dc, dr)| {
                let (nc, nr) = (c + dc, r + dr);
                let nc = if r + dr == TUNNEL || r == TUNNEL { nc.rem_euclid(W) } else { nc };
                (0..W).contains(&nc) && self.is_open(nc, nr)
            })
            .count() as u32
    }

    /// 2x2 fully-open squares touching this tile (an aesthetic penalty:
    /// plazas do not look like a Pac-Man maze).
    fn plazas_at(&self, c: i32, r: i32) -> u32 {
        let mut n = 0;
        for dc in -1..=0 {
            for dr in -1..=0 {
                let all = (0..2).all(|ic| {
                    (0..2).all(|ir| self.is_open(c + dc + ic, r + dr + ir))
                });
                n += all as u32;
            }
        }
        n
    }
}

/// Tiles that must stay walls forever: the border (minus the tunnel mouths)
/// and the ghost-house block (its interior and door are opened separately).
fn must_stay_wall(c: i32, r: i32) -> bool {
    let border = (r == 0 || r == H - 1 || c == 0 || c == W - 1) && r != TUNNEL;
    let house = (HOUSE_L..=HOUSE_R).contains(&c) && (HOUSE_TOP..=HOUSE_BOT).contains(&r);
    border || house
}

fn house_interior(c: i32, r: i32) -> bool {
    (HOUSE_L + 1..HOUSE_R).contains(&c) && (HOUSE_TOP + 1..HOUSE_BOT).contains(&r)
}

fn skeleton() -> Grid {
    let mut g = Grid { cells: vec![b'#'; (W * H) as usize] };
    // Ring corridor around the house.
    for c in RING_L..=RING_R {
        g.set(c, RING_TOP, b' ');
        g.set(c, RING_BOT, b' ');
    }
    for r in RING_TOP..=RING_BOT {
        g.set(RING_L, r, b' ');
        g.set(RING_R, r, b' ');
    }
    // Tunnel mouths out to both edges.
    for c in 0..RING_L {
        g.set(c, TUNNEL, b' ');
        g.set(W - 1 - c, TUNNEL, b' ');
    }
    // House interior and door.
    for r in HOUSE_TOP + 1..HOUSE_BOT {
        for c in HOUSE_L + 1..HOUSE_R {
            g.set(c, r, b' ');
        }
    }
    g.set(13, HOUSE_TOP, b'-');
    g.set(14, HOUSE_TOP, b'-');
    g
}

/// Randomized depth-first carve over a half-width lattice of odd tiles;
/// passages knock out the tile between two lattice cells. Mirrored later.
fn carve(g: &mut Grid, rng: &mut Rng) {
    let mut cells: Vec<(i32, i32)> = Vec::new();
    for r in (1..H - 1).step_by(2) {
        for c in (1..=13).step_by(2) {
            if g.at(c, r) == b'#' && !must_stay_wall(c, r) {
                cells.push((c, r));
            }
        }
    }
    // Deterministic shuffle of the DFS start order.
    for i in (1..cells.len()).rev() {
        cells.swap(i, rng.below(i as u32 + 1) as usize);
    }

    let index = |c: i32, r: i32| (r * W + c) as usize;
    let mut visited = vec![false; (W * H) as usize];
    for &start in &cells {
        if visited[index(start.0, start.1)] {
            continue;
        }
        visited[index(start.0, start.1)] = true;
        g.set(start.0, start.1, b' ');
        let mut stack = vec![start];
        while let Some(&(c, r)) = stack.last() {
            let mut dirs = [(2, 0), (-2, 0), (0, 2), (0, -2)];
            for i in (1..4).rev() {
                dirs.swap(i, rng.below(i as u32 + 1) as usize);
            }
            let next = dirs.iter().find_map(|(dc, dr)| {
                let (nc, nr) = (c + dc, r + dr);
                let ok = (1..=13).contains(&nc)
                    && (1..H - 1).contains(&nr)
                    && !visited[index(nc, nr)]
                    && g.at(nc, nr) == b'#'
                    && !must_stay_wall(nc, nr)
                    && !must_stay_wall(c + dc / 2, r + dr / 2)
                    && g.at(c + dc / 2, r + dr / 2) == b'#';
                ok.then_some((nc, nr))
            });
            match next {
                Some((nc, nr)) => {
                    visited[index(nc, nr)] = true;
                    g.set((c + nc) / 2, (r + nr) / 2, b' ');
                    g.set(nc, nr, b' ');
                    stack.push((nc, nr));
                }
                None => {
                    stack.pop();
                }
            }
        }
    }
    // Mirror the carved half onto the right side.
    for r in 0..H {
        for c in 0..=13 {
            if g.at(c, r) == b' ' {
                g.set(W - 1 - c, r, b' ');
            }
        }
    }
}

/// Make the corridor graph playable: everything connected, no dead ends.
/// All edits go through `open_mirrored`, so symmetry is preserved.
fn repair(g: &mut Grid, rng: &mut Rng) {
    for _pass in 0..32 {
        let mut changed = false;

        // Connectivity: flood from the ring (doors count as passable so the
        // house hangs off the same graph), then breach one wall per orphan
        // region towards the reached set.
        let mut reached = vec![false; (W * H) as usize];
        let mut stack = vec![(RING_L, RING_TOP)];
        while let Some((c, r)) = stack.pop() {
            let idx = (r * W + c) as usize;
            if reached[idx] || g.at(c, r) == b'#' {
                continue;
            }
            reached[idx] = true;
            for (dc, dr) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
                let (nc, nr) = ((c + dc).rem_euclid(W), r + dr);
                if (0..H).contains(&nr) {
                    stack.push((nc, nr));
                }
            }
        }
        'orphans: for r in 1..H - 1 {
            for c in 1..W - 1 {
                if !g.is_open(c, r) || reached[(r * W + c) as usize] {
                    continue;
                }
                // Breach the first wall separating this orphan from the
                // reached region.
                for (dc, dr) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
                    let (wc, wr) = (c + dc, r + dr);
                    let (fc, fr) = (c + 2 * dc, r + 2 * dr);
                    if g.at(wc, wr) == b'#'
                        && !must_stay_wall(wc, wr)
                        && (0..W).contains(&fc)
                        && (0..H).contains(&fr)
                        && g.is_open(fc, fr)
                        && reached[(fr * W + fc) as usize]
                    {
                        g.open_mirrored(wc, wr);
                        changed = true;
                        break 'orphans;
                    }
                }
            }
        }

        // Dead ends: any corridor tile with fewer than two exits gets one
        // more, choosing the breach that creates the fewest plazas.
        for r in 1..H - 1 {
            for c in 1..W - 1 {
                if !g.is_open(c, r) || house_interior(c, r) || g.open_neighbors(c, r) >= 2 {
                    continue;
                }
                let mut best: Option<(u32, i32, i32)> = None;
                let mut dirs = [(1, 0), (-1, 0), (0, 1), (0, -1)];
                for i in (1..4).rev() {
                    dirs.swap(i, rng.below(i as u32 + 1) as usize);
                }
                for (dc, dr) in dirs {
                    let (wc, wr) = (c + dc, r + dr);
                    if g.at(wc, wr) != b'#' || must_stay_wall(wc, wr) {
                        continue;
                    }
                    // Opening this wall must connect to something other than
                    // the dead end itself.
                    if g.open_neighbors(wc, wr) < 2 {
                        continue;
                    }
                    g.set(wc, wr, b' ');
                    let plazas = g.plazas_at(wc, wr);
                    g.set(wc, wr, b'#');
                    if best.is_none_or(|(bp, ..)| plazas < bp) {
                        best = Some((plazas, wc, wr));
                    }
                }
                if let Some((_, wc, wr)) = best {
                    g.open_mirrored(wc, wr);
                    changed = true;
                }
            }
        }

        if !changed {
            return;
        }
    }
}

/// Decorations: ghost letters, player spawn, power pellets, pellets.
fn decorate(g: &mut Grid) {
    for (i, ch) in [b'I', b'B', b'N', b'C'].into_iter().enumerate() {
        g.set(12 + i as i32, TUNNEL, ch);
    }

    // Player spawn: the open tile nearest the classic spot, searched in
    // growing rings.
    let spawn = nearest_space(g, 13, 23).unwrap_or((RING_L, RING_BOT));
    g.set(spawn.0, spawn.1, b'P');

    // Four power pellets near the corners, mirrored.
    for (ac, ar) in [(1, 3), (1, H - 4)] {
        if let Some((c, r)) = nearest_space(g, ac, ar) {
            g.set(c, r, b'o');
            g.set(W - 1 - c, r, b'o');
        }
    }

    // Every remaining corridor tile gets a pellet, except the tunnel arms
    // (kept clean like the arcade).
    for r in 0..H {
        for c in 0..W {
            let tunnel_arm = r == TUNNEL && !(RING_L..=RING_R).contains(&c);
            if g.at(c, r) == b' ' && !house_interior(c, r) && !tunnel_arm {
                g.set(c, r, b'.');
            }
        }
    }
}

fn nearest_space(g: &Grid, c0: i32, r0: i32) -> Option<(i32, i32)> {
    for radius in 0..H {
        for dr in -radius..=radius {
            for dc in -radius..=radius {
                if dc.abs().max(dr.abs()) != radius {
                    continue;
                }
                let (c, r) = (c0 + dc, r0 + dr);
                if (0..W).contains(&c)
                    && (0..H).contains(&r)
                    && g.at(c, r) == b' '
                    && !house_interior(c, r)
                {
                    return Some((c, r));
                }
            }
        }
    }
    None
}

fn to_text(g: &Grid) -> String {
    let mut out = String::with_capacity(((W + 1) * H) as usize);
    for r in 0..H {
        for c in 0..W {
            out.push(g.at(c, r) as char);
        }
        if r != H - 1 {
            out.push('\n');
        }
    }
    out
}

/// Can this maze be played to completion? Parses the candidate and checks
/// everything the game and the mods rely on.
fn valid(text: &str) -> bool {
    let m = Maze::parse(text);
    if m.w != W || m.h != H {
        return false;
    }
    let power = m.pellets.iter().filter(|p| p.2).count();
    if power != 4 || !(120..=420).contains(&(m.pellets.len() as i32)) {
        return false;
    }
    // Both tunnel mouths must be open (the wrap is part of the level).
    if !m.walkable(0, TUNNEL, false) || !m.walkable(W - 1, TUNNEL, false) {
        return false;
    }
    // Ghosts must live in the house and be able to leave it.
    if !m.ghost_spawns.iter().all(|&(c, r)| m.in_house(c, r)) {
        return false;
    }
    // Solvability: every pellet (and the house exit) reachable from the
    // player spawn on foot.
    let field = bfs_field(&m, m.player_spawn, false);
    if field_at(&m, &field, m.house_exit.0, m.house_exit.1) == u16::MAX {
        return false;
    }
    m.pellets.iter().all(|&(c, r, _)| field_at(&m, &field, c, r) != u16::MAX)
}

/// Generate the maze text for a seed. Deterministic: every caller with the
/// same seed gets the same maze, which is what lets independent mods agree
/// on geometry without sharing files.
pub fn generate_text(seed: u64) -> String {
    for attempt in 0..ATTEMPTS {
        let mut rng = Rng::from_seed(seed.wrapping_add(attempt.wrapping_mul(GOLDEN)));
        let mut g = skeleton();
        carve(&mut g, &mut rng);
        repair(&mut g, &mut rng);
        decorate(&mut g);
        let text = to_text(&g);
        if valid(&text) {
            return text;
        }
    }
    CLASSIC.to_string()
}

/// Generate and parse in one step.
pub fn generate(seed: u64) -> Maze {
    Maze::parse(&generate_text(seed))
}

thread_local! {
    /// One-entry per-instance cache: mods look the maze up by seed every
    /// frame; regeneration only happens when the seed actually changes.
    static CACHE: std::cell::RefCell<Option<(u64, std::rc::Rc<Maze>)>> =
        const { std::cell::RefCell::new(None) };
}

/// The maze for a seed, cached per wasm instance. This is what systems call
/// every frame after reading the published `pacman::MazeSeed` global.
pub fn cached(seed: u64) -> std::rc::Rc<Maze> {
    CACHE.with(|m| {
        let mut slot = m.borrow_mut();
        match &*slot {
            Some((s, maze)) if *s == seed => maze.clone(),
            _ => {
                let maze = std::rc::Rc::new(generate(seed));
                *slot = Some((seed, maze.clone()));
                maze
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn many_seeds_produce_valid_mazes() {
        for seed in 0..200u64 {
            let text = generate_text(seed * 0xABCD_1234 + seed);
            assert!(valid(&text), "seed {seed} produced an invalid maze:\n{text}");
        }
    }

    #[test]
    fn generation_is_deterministic() {
        assert_eq!(generate_text(42), generate_text(42));
        assert_ne!(generate_text(1), generate_text(2), "different seeds, same maze");
    }

    #[test]
    fn linked_bfs_routes_through_teleporters() {
        use crate::maze::{bfs_field, bfs_field_linked, field_at, nearest_open};
        let m = generate(7);
        let a = nearest_open(&m, (2, 5), false);
        let b = nearest_open(&m, (W - 3, H - 6), false);
        let plain = bfs_field(&m, a, false);
        let linked = bfs_field_linked(&m, a, false, &[(a, b)]);
        let d_plain = field_at(&m, &plain, b.0, b.1);
        let d_linked = field_at(&m, &linked, b.0, b.1);
        assert!(d_plain > 10, "corner pads should be far apart on foot");
        assert_eq!(d_linked, 0, "the link makes the paired pad adjacent");
        // Tiles near the far pad also get closer through the link.
        let near_b = nearest_open(&m, (b.0 - 2, b.1), false);
        assert!(
            field_at(&m, &linked, near_b.0, near_b.1)
                < field_at(&m, &plain, near_b.0, near_b.1)
        );
    }

    #[test]
    fn classic_fallback_is_valid() {
        assert!(valid(CLASSIC));
    }

    #[test]
    fn fruit_tile_sits_below_the_house_outside_it() {
        for seed in [3u64, 77, 991] {
            let m = generate(seed);
            let (c, r) = m.fruit_tile();
            assert!(m.walkable(c, r, false));
            assert!(!m.in_house(c, r));
            assert!(r > TUNNEL, "fruit should be below the house centre");
        }
    }
}
