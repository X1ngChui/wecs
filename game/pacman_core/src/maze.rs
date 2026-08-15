//! Maze data: the tile grid every mover reasons about.
//!
//! Parsed from generator output (see [`crate::mazegen`]). This is *derived*
//! data, not state: it is regenerated from the published seed on every load,
//! reload and reroll, so keeping it in guest memory does not violate the
//! "state lives in the world" rule.

pub const TILE: f32 = 24.0;
/// Vertical shift so the HUD has room above the maze.
pub const ORIGIN_Y: f32 = -24.0;

pub const DIR_NONE: u32 = 4;
pub const DIR_RIGHT: u32 = 0;
pub const DIR_LEFT: u32 = 1;
pub const DIR_UP: u32 = 2;
pub const DIR_DOWN: u32 = 3;

/// Unit vector for a direction, in tile space (`+y` = up).
pub fn dir_vec(dir: u32) -> (i32, i32) {
    match dir {
        DIR_RIGHT => (1, 0),
        DIR_LEFT => (-1, 0),
        DIR_UP => (0, 1),
        DIR_DOWN => (0, -1),
        _ => (0, 0),
    }
}

pub fn opposite(dir: u32) -> u32 {
    match dir {
        DIR_RIGHT => DIR_LEFT,
        DIR_LEFT => DIR_RIGHT,
        DIR_UP => DIR_DOWN,
        DIR_DOWN => DIR_UP,
        _ => DIR_NONE,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Cell {
    Wall,
    Door,
    Open,
}

pub struct Maze {
    pub w: i32,
    pub h: i32,
    cells: Vec<Cell>,
    /// `(col, row, power)` for every pellet in the level.
    pub pellets: Vec<(i32, i32, bool)>,
    pub player_spawn: (i32, i32),
    /// `(col, row)` per ghost, indexed by ghost kind.
    pub ghost_spawns: Vec<(i32, i32)>,
    /// Tile just outside the ghost-house door; ghosts head here to get out.
    pub house_exit: (i32, i32),
    /// Interior tiles of the ghost house (flood-filled from below the door),
    /// so "am I still stuck inside?" is an exact test rather than a guess.
    house: Vec<bool>,
}

impl Maze {
    pub fn parse(text: &str) -> Self {
        // `;` starts a comment line; every other line is maze geometry (and
        // may legitimately begin with a `#` wall tile).
        let rows: Vec<&str> = text
            .lines()
            .map(|l| l.trim_end_matches(['\r', '\n']))
            .filter(|l| !l.starts_with(';') && !l.trim().is_empty())
            .collect();
        let h = rows.len() as i32;
        let w = rows.iter().map(|r| r.chars().count()).max().unwrap_or(0) as i32;

        let mut cells = vec![Cell::Open; (w * h) as usize];
        let mut pellets = Vec::new();
        let mut player_spawn = (14, 23);
        let mut ghost_spawns = vec![(13, 14); 4];
        let mut door_cols: Vec<i32> = Vec::new();
        let mut door_row = 12;

        for (y, row) in rows.iter().enumerate() {
            for (x, ch) in row.chars().enumerate() {
                let (col, r) = (x as i32, y as i32);
                let idx = (r * w + col) as usize;
                match ch {
                    '#' => cells[idx] = Cell::Wall,
                    '-' => {
                        cells[idx] = Cell::Door;
                        door_cols.push(col);
                        door_row = r;
                    }
                    '.' => pellets.push((col, r, false)),
                    'o' => pellets.push((col, r, true)),
                    'P' => player_spawn = (col, r),
                    'B' => ghost_spawns[0] = (col, r),
                    'I' => ghost_spawns[1] = (col, r),
                    'N' => ghost_spawns[2] = (col, r),
                    'C' => ghost_spawns[3] = (col, r),
                    _ => {}
                }
            }
        }

        let exit_col = if door_cols.is_empty() {
            w / 2
        } else {
            door_cols.iter().sum::<i32>() / door_cols.len() as i32
        };

        // Flood-fill the ghost house: start just below the door and spread
        // through open tiles without ever crossing the door row, so the fill
        // is bounded by the house walls.
        let mut house = vec![false; (w * h) as usize];
        let mut stack = vec![(exit_col, door_row + 1)];
        while let Some((col, row)) = stack.pop() {
            if col < 0 || col >= w || row <= door_row || row >= h {
                continue;
            }
            let idx = (row * w + col) as usize;
            if house[idx] || cells[idx] == Cell::Wall {
                continue;
            }
            house[idx] = true;
            stack.extend([(col + 1, row), (col - 1, row), (col, row + 1), (col, row - 1)]);
        }

        Self {
            w,
            h,
            cells,
            pellets,
            player_spawn,
            ghost_spawns,
            house_exit: (exit_col, door_row - 1),
            house,
        }
    }

    /// Is this tile inside the ghost house?
    pub fn in_house(&self, col: i32, row: i32) -> bool {
        if col < 0 || col >= self.w || row < 0 || row >= self.h {
            return false;
        }
        self.house[(row * self.w + col) as usize]
    }

    pub fn cell(&self, col: i32, row: i32) -> Cell {
        if row < 0 || row >= self.h {
            return Cell::Wall;
        }
        // Columns wrap: the tunnel row is open at both ends.
        let col = col.rem_euclid(self.w);
        self.cells[(row * self.w + col) as usize]
    }

    /// Can this mover enter the tile? Only ghosts may pass the house door.
    pub fn walkable(&self, col: i32, row: i32, ghost: bool) -> bool {
        match self.cell(col, row) {
            Cell::Wall => false,
            Cell::Door => ghost,
            Cell::Open => true,
        }
    }

    /// World-space centre of a tile (pixels, `+y` up, maze centred on origin).
    pub fn tile_center(&self, col: i32, row: i32) -> (f32, f32) {
        (
            (col as f32 + 0.5 - self.w as f32 / 2.0) * TILE,
            (self.h as f32 / 2.0 - row as f32 - 0.5) * TILE + ORIGIN_Y,
        )
    }

    /// Tile containing a world position.
    pub fn tile_at(&self, x: f32, y: f32) -> (i32, i32) {
        let col = (x / TILE + self.w as f32 / 2.0).floor() as i32;
        let row = ((self.h as f32 / 2.0) - (y - ORIGIN_Y) / TILE).floor() as i32;
        (col, row)
    }

    /// Horizontal wrap-around for the tunnel row.
    pub fn wrap_x(&self, x: f32) -> f32 {
        let half = self.w as f32 * TILE / 2.0;
        if x < -half - TILE / 2.0 {
            x + self.w as f32 * TILE
        } else if x > half + TILE / 2.0 {
            x - self.w as f32 * TILE
        } else {
            x
        }
    }

    /// A good bonus-fruit spot: the first corridor tile below the ghost
    /// house, on the door's column. Derived from geometry so it works on any
    /// generated maze — nothing to hardcode in the mods that use it.
    pub fn fruit_tile(&self) -> (i32, i32) {
        let (col, above_door) = self.house_exit;
        for row in above_door + 2..self.h {
            if !self.in_house(col, row) && self.walkable(col, row, false) {
                return (col, row);
            }
        }
        nearest_open(self, (col, self.h / 2 + 3), false)
    }

    /// Walls to draw, as `(col, row)`.
    pub fn wall_tiles(&self) -> impl Iterator<Item = (i32, i32, bool)> + '_ {
        (0..self.h).flat_map(move |row| {
            (0..self.w).filter_map(move |col| match self.cell(col, row) {
                Cell::Wall => Some((col, row, false)),
                Cell::Door => Some((col, row, true)),
                Cell::Open => None,
            })
        })
    }
}

/// BFS distance field over the grid from `from`, respecting `ghost`
/// walkability (doors) and the tunnel wrap. `u16::MAX` = unreachable.
/// 868 cells on the classic maze — microseconds, not milliseconds.
pub fn bfs_field(maze: &Maze, from: (i32, i32), ghost: bool) -> Vec<u16> {
    bfs_field_linked(maze, from, ghost, &[])
}

/// [`bfs_field`] with extra zero-length "links": stepping onto either tile of
/// a pair continues from the other, the way a teleporter pair behaves. Pass
/// the portal pads here for a mover that can use them (the player); pass
/// nothing for one that cannot (ghosts) — that asymmetry is exactly what
/// makes a portal an escape route.
pub fn bfs_field_linked(
    maze: &Maze,
    from: (i32, i32),
    ghost: bool,
    links: &[((i32, i32), (i32, i32))],
) -> Vec<u16> {
    let (w, h) = (maze.w, maze.h);
    let mut field = vec![u16::MAX; (w * h) as usize];
    let start = (from.0.rem_euclid(w), from.1.clamp(0, h - 1));
    if !maze.walkable(start.0, start.1, ghost) {
        return field;
    }
    let mut queue = std::collections::VecDeque::with_capacity(256);
    field[(start.1 * w + start.0) as usize] = 0;
    queue.push_back(start);
    while let Some((col, row)) = queue.pop_front() {
        let d = field[(row * w + col) as usize];
        let mut relax = |nc: i32, nr: i32, nd: u16, queue: &mut std::collections::VecDeque<(i32, i32)>| {
            if nr < 0 || nr >= h || !maze.walkable(nc, nr, ghost) {
                return;
            }
            let idx = (nr * w + nc) as usize;
            if field[idx] > nd {
                field[idx] = nd;
                queue.push_back((nc, nr));
            }
        };
        for dir in [DIR_UP, DIR_LEFT, DIR_DOWN, DIR_RIGHT] {
            let (dx, dy) = dir_vec(dir);
            relax((col + dx).rem_euclid(w), row - dy, d + 1, &mut queue);
        }
        // Teleporter links: the paired tile is reachable "for free".
        for &(a, b) in links {
            if (col, row) == a {
                relax(b.0.rem_euclid(w), b.1, d, &mut queue);
            } else if (col, row) == b {
                relax(a.0.rem_euclid(w), a.1, d, &mut queue);
            }
        }
    }
    field
}

/// Read a BFS field at a (wrapped) tile.
pub fn field_at(maze: &Maze, field: &[u16], col: i32, row: i32) -> u16 {
    if row < 0 || row >= maze.h {
        return u16::MAX;
    }
    field[(row * maze.w + col.rem_euclid(maze.w)) as usize]
}

/// Nearest walkable tile to `target` (ring search), for targets that land in
/// walls (e.g. Pinky's four-ahead projection).
pub fn nearest_open(maze: &Maze, target: (i32, i32), ghost: bool) -> (i32, i32) {
    let clamped = (target.0.rem_euclid(maze.w), target.1.clamp(0, maze.h - 1));
    if maze.walkable(clamped.0, clamped.1, ghost) {
        return clamped;
    }
    for r in 1i32..6 {
        for dy in -r..=r {
            for dx in -r..=r {
                if dx.abs() != r && dy.abs() != r {
                    continue;
                }
                let (c, w) = (clamped.0 + dx, clamped.1 + dy);
                if w >= 0 && w < maze.h && maze.walkable(c.rem_euclid(maze.w), w, ghost) {
                    return (c.rem_euclid(maze.w), w);
                }
            }
        }
    }
    maze.player_spawn
}

/// Advance a mover along the grid, asking `choose` for a direction every time
/// it reaches a tile centre. Returns the new `(x, y, dir)`.
///
/// `choose(tile, current_dir)` returns the *desired* direction; if that tile is
/// blocked the mover keeps going straight, and if that is blocked too it stops
/// on the centre. Deciding inside the walk (rather than sampling "am I near a
/// centre?" from outside) means turns can never be missed at high speed.
///
/// `blocked` lists extra tiles that are walls *this frame* — dynamic
/// obstacles (e.g. a mod's temporary brick wall) layered over the static
/// maze. Tiles are compared wrap-normalised.
#[allow(clippy::too_many_arguments)]
pub fn step(
    maze: &Maze,
    mut x: f32,
    mut y: f32,
    mut dir: u32,
    distance: f32,
    ghost: bool,
    blocked: &[(i32, i32)],
    mut choose: impl FnMut((i32, i32), u32) -> u32,
) -> (f32, f32, u32) {
    const EPS: f32 = 0.05;
    let mut remaining = distance;
    // Decide immediately only if the mover is already resting on a centre;
    // otherwise carry on to the next one. (Snapping unconditionally would drag
    // the mover backwards every call.)
    let mut on_center = {
        let (col, row) = maze.tile_at(x, y);
        let (cx, cy) = maze.tile_center(col, row);
        dir == DIR_NONE || ((x - cx).abs() < EPS && (y - cy).abs() < EPS)
    };
    for _ in 0..10 {
        if on_center {
            let (col, row) = maze.tile_at(x, y);
            let (cx, cy) = maze.tile_center(col, row);
            x = cx;
            y = cy;
            let can_go = |d: u32| {
                let (dx, dy) = dir_vec(d);
                let tile = ((col + dx).rem_euclid(maze.w), row - dy);
                d != DIR_NONE && maze.walkable(tile.0, tile.1, ghost) && !blocked.contains(&tile)
            };
            let desired = choose((col, row), dir);
            dir = if can_go(desired) {
                desired
            } else if can_go(dir) {
                dir
            } else {
                DIR_NONE // dead end: rest on this centre
            };
            if dir == DIR_NONE {
                break;
            }
        }
        if remaining <= 0.0 {
            break;
        }

        // Distance to the next centre strictly ahead: exactly on a centre
        // means the next one is a full tile away.
        let (col, row) = maze.tile_at(x, y);
        let (cx, cy) = maze.tile_center(col, row);
        let ahead = match dir {
            DIR_RIGHT => cx - x,
            DIR_LEFT => x - cx,
            DIR_UP => cy - y,
            DIR_DOWN => y - cy,
            _ => 0.0,
        };
        let to_next = if ahead > EPS { ahead } else { ahead + TILE };

        let travel = remaining.min(to_next);
        let (dx, dy) = dir_vec(dir);
        x = maze.wrap_x(x + dx as f32 * travel);
        y += dy as f32 * travel;
        remaining -= travel;
        if travel + EPS < to_next {
            break; // stopped mid-tile
        }
        on_center = true; // landed on a centre: decide again
    }
    (x, y, dir)
}
