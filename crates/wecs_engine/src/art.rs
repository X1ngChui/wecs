//! Procedurally drawn sprite art.
//!
//! Every sprite is generated at startup into an RGBA texture — no external art
//! assets, nothing to license, and the shapes stay crisp at any tile size.
//! Sprites are drawn white-on-transparent where they are meant to be tinted by
//! the mod's `engine::Sprite::color`.

use bevy::asset::RenderAssetUsages;
use bevy::image::Image;
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};

/// Sprite kinds addressable from mods via `engine::Sprite::kind`.
pub const KIND_COUNT: usize = 16;
pub const KIND_PAC_WIDE: u32 = 0;
pub const KIND_PAC_MID: u32 = 1;
pub const KIND_PAC_CLOSED: u32 = 2;
pub const KIND_GHOST: u32 = 3;
pub const KIND_GHOST_SCARED: u32 = 4;
pub const KIND_GHOST_EYES: u32 = 5;
pub const KIND_PELLET: u32 = 6;
pub const KIND_POWER: u32 = 7;
pub const KIND_WALL: u32 = 8;
pub const KIND_DOOR: u32 = 9;
pub const KIND_CHERRY: u32 = 10;
pub const KIND_HEART: u32 = 11;
pub const KIND_GHOST_SCARED_BLINK: u32 = 12;
pub const KIND_PORTAL: u32 = 13;
pub const KIND_BRICK_WALL: u32 = 14;
pub const KIND_BRICK_ITEM: u32 = 15;

const TEX: usize = 64;

/// A simple RGBA canvas with anti-aliased primitive drawing.
struct Canvas {
    px: Vec<[f32; 4]>,
}

impl Canvas {
    fn new() -> Self {
        Self { px: vec![[0.0; 4]; TEX * TEX] }
    }

    /// Alpha-blend `color` (linear, premultiplied by `a`) onto pixel `(x, y)`.
    fn blend(&mut self, x: usize, y: usize, color: [f32; 3], a: f32) {
        if a <= 0.0 {
            return;
        }
        let a = a.min(1.0);
        let p = &mut self.px[y * TEX + x];
        let inv = 1.0 - a;
        p[0] = p[0] * inv + color[0] * a;
        p[1] = p[1] * inv + color[1] * a;
        p[2] = p[2] * inv + color[2] * a;
        p[3] = p[3] * inv + a;
    }

    /// Supersampled fill: `f(u, v) -> coverage in 0..1` sampled 3x3 per pixel.
    fn fill(&mut self, color: [f32; 3], f: impl Fn(f32, f32) -> f32) {
        const S: usize = 3;
        for y in 0..TEX {
            for x in 0..TEX {
                let mut acc = 0.0;
                for sy in 0..S {
                    for sx in 0..S {
                        let u = (x as f32 + (sx as f32 + 0.5) / S as f32) / TEX as f32;
                        let v = (y as f32 + (sy as f32 + 0.5) / S as f32) / TEX as f32;
                        acc += f(u, v);
                    }
                }
                self.blend(x, y, color, acc / (S * S) as f32);
            }
        }
    }

    fn into_image(self) -> Image {
        let mut data = Vec::with_capacity(TEX * TEX * 4);
        for p in &self.px {
            // Un-premultiply so the sampler blends correctly.
            let a = p[3];
            let (r, g, b) = if a > 0.0001 {
                (p[0] / a, p[1] / a, p[2] / a)
            } else {
                (0.0, 0.0, 0.0)
            };
            for c in [r, g, b, a] {
                data.push((c.clamp(0.0, 1.0) * 255.0).round() as u8);
            }
        }
        Image::new(
            Extent3d { width: TEX as u32, height: TEX as u32, depth_or_array_layers: 1 },
            TextureDimension::D2,
            data,
            TextureFormat::Rgba8UnormSrgb,
            RenderAssetUsages::MAIN_WORLD | RenderAssetUsages::RENDER_WORLD,
        )
    }
}

const WHITE: [f32; 3] = [1.0, 1.0, 1.0];
const BLACK: [f32; 3] = [0.0, 0.0, 0.0];
const SCARED_BLUE: [f32; 3] = [0.13, 0.16, 0.85];
const SCARED_RED: [f32; 3] = [0.9, 0.15, 0.15];

/// Signed-distance helpers, all in 0..1 uv space; coverage is derived with a
/// one-pixel smooth step so edges stay clean at any display size.
fn cover(sd: f32) -> f32 {
    let w = 1.0 / TEX as f32;
    (0.5 - sd / w).clamp(0.0, 1.0)
}

fn circle_sd(u: f32, v: f32, cx: f32, cy: f32, r: f32) -> f32 {
    ((u - cx).powi(2) + (v - cy).powi(2)).sqrt() - r
}

fn box_sd(u: f32, v: f32, cx: f32, cy: f32, hw: f32, hh: f32, round: f32) -> f32 {
    let dx = (u - cx).abs() - (hw - round);
    let dy = (v - cy).abs() - (hh - round);
    let outside = (dx.max(0.0).powi(2) + dy.max(0.0).powi(2)).sqrt();
    outside + dx.max(dy).min(0.0) - round
}

/// Pac-Man facing +x, with a wedge mouth of the given half-angle (radians).
fn pacman(half_mouth: f32) -> Image {
    let mut c = Canvas::new();
    c.fill(WHITE, |u, v| {
        let body = cover(circle_sd(u, v, 0.5, 0.5, 0.46));
        if body <= 0.0 || half_mouth <= 0.001 {
            return body;
        }
        // Mouth: cut a wedge symmetric about +x (v is flipped for image space).
        let dx = u - 0.5;
        let dy = 0.5 - v;
        let ang = dy.atan2(dx).abs();
        let inside_mouth = ang < half_mouth;
        if inside_mouth { 0.0 } else { body }
    });
    c.into_image()
}

/// Ghost silhouette: dome + skirt with three scallops.
///
/// `body_color` is baked in: pass white for ghosts the mod tints itself, or a
/// real colour for the frightened ghosts whose face must stay readable (a tint
/// multiplies every texel, so a white face would take the body's colour).
fn ghost(body_color: Option<[f32; 3]>, face: Option<([f32; 3], bool)>) -> Image {
    let mut c = Canvas::new();
    if let Some(body_color) = body_color {
        c.fill(body_color, |u, v| {
            let dome = circle_sd(u, v, 0.5, 0.44, 0.42);
            let torso = box_sd(u, v, 0.5, 0.6, 0.42, 0.26, 0.02);
            let mut sd = dome.min(torso);
            // Scalloped hem: subtract three half-circles from the bottom.
            if v > 0.78 {
                for i in 0..3 {
                    let cx = 0.19 + i as f32 * 0.31;
                    let notch = -circle_sd(u, v, cx, 0.88, 0.105);
                    sd = sd.max(notch);
                }
            }
            cover(sd)
        });
    }
    match face {
        // Normal face: eye whites with dark pupils looking ahead.
        Some((color, false)) => {
            c.fill(color, |u, v| {
                cover(circle_sd(u, v, 0.35, 0.42, 0.13).min(circle_sd(u, v, 0.65, 0.42, 0.13)))
            });
            c.fill([0.05, 0.08, 0.45], |u, v| {
                cover(circle_sd(u, v, 0.38, 0.44, 0.062).min(circle_sd(u, v, 0.68, 0.44, 0.062)))
            });
        }
        // Frightened face: two square eyes and a zigzag mouth.
        Some((color, true)) => {
            c.fill(color, |u, v| {
                cover(
                    box_sd(u, v, 0.35, 0.42, 0.07, 0.07, 0.01)
                        .min(box_sd(u, v, 0.65, 0.42, 0.07, 0.07, 0.01)),
                )
            });
            c.fill(color, |u, v| {
                if !(0.60..0.78).contains(&v) {
                    return 0.0;
                }
                let t = ((u - 0.2) / 0.6).clamp(0.0, 1.0);
                let zig = ((t * 4.0).fract() - 0.5).abs() * 2.0;
                let center = 0.66 + zig * 0.055;
                cover((v - center).abs() - 0.024)
            });
        }
        None => {}
    }
    c.into_image()
}

/// A round dot of the given radius.
fn dot(r: f32) -> Image {
    let mut c = Canvas::new();
    c.fill(WHITE, |u, v| cover(circle_sd(u, v, 0.5, 0.5, r)));
    c.into_image()
}

/// Maze wall block: a rounded rectangle with a darker inner cut, so adjacent
/// blocks read as the classic double-line corridor walls.
fn wall() -> Image {
    let mut c = Canvas::new();
    c.fill(WHITE, |u, v| cover(box_sd(u, v, 0.5, 0.5, 0.5, 0.5, 0.12)));
    c.fill(BLACK, |u, v| cover(box_sd(u, v, 0.5, 0.5, 0.36, 0.36, 0.08)) * 0.55);
    c.into_image()
}

/// Ghost-house door: a flat horizontal bar.
fn door() -> Image {
    let mut c = Canvas::new();
    c.fill(WHITE, |u, v| cover(box_sd(u, v, 0.5, 0.5, 0.5, 0.09, 0.02)));
    c.into_image()
}

/// Cherry: two berries plus stems (used by the bonus-fruit addon mod).
fn cherry() -> Image {
    let mut c = Canvas::new();
    c.fill([0.85, 0.1, 0.15], |u, v| {
        cover(circle_sd(u, v, 0.34, 0.68, 0.22).min(circle_sd(u, v, 0.68, 0.72, 0.19)))
    });
    c.fill([1.0, 0.55, 0.55], |u, v| cover(circle_sd(u, v, 0.28, 0.62, 0.055)));
    c.fill([0.2, 0.7, 0.25], |u, v| {
        // Two stems arcing up to a leaf.
        let s1 = (v - (0.68 - (u - 0.34) * 1.6)).abs() - 0.022;
        let s2 = (v - (0.72 - (0.68 - u) * 1.1)).abs() - 0.022;
        let stems = if (0.18..0.72).contains(&v) { s1.min(s2) } else { 1.0 };
        let leaf = circle_sd(u, v, 0.72, 0.24, 0.13).max(-circle_sd(u, v, 0.84, 0.14, 0.15));
        cover(stems.min(leaf))
    });
    c.into_image()
}

/// Heart, used as the life icon.
fn heart() -> Image {
    let mut c = Canvas::new();
    c.fill(WHITE, |u, v| {
        let lobes = circle_sd(u, v, 0.33, 0.38, 0.22).min(circle_sd(u, v, 0.67, 0.38, 0.22));
        // Triangle tip below the lobes.
        let dx = (u - 0.5).abs();
        let tri = (dx * 1.25 + v - 0.92).max(0.36 - v);
        cover(lobes.min(tri))
    });
    c.into_image()
}

/// 13: portal pad — a ring with an inner core and four diagonal ticks; a
/// device, not a pellet.
fn portal() -> Image {
    let mut c = Canvas::new();
    c.fill(WHITE, |u, v| {
        let d = ((u - 0.5).powi(2) + (v - 0.5).powi(2)).sqrt();
        let ring = (d - 0.32).abs() - 0.055;
        let core = circle_sd(u, v, 0.5, 0.5, 0.10);
        // Four ticks on the diagonals, just outside the ring.
        let (du, dv) = ((u - 0.5).abs(), (v - 0.5).abs());
        let ticks = ((du - dv).abs() / 1.414 - 0.035).max((d - 0.45).abs() - 0.04);
        cover(ring.min(core).min(ticks))
    });
    c.into_image()
}

/// 14: a placed brick wall — running-bond masonry with dark mortar, clearly
/// different from the maze's rounded wall blocks.
fn brick_wall() -> Image {
    let mut c = Canvas::new();
    c.fill(WHITE, |u, v| cover(box_sd(u, v, 0.5, 0.5, 0.5, 0.5, 0.04)));
    c.fill(BLACK, |u, v| {
        // Horizontal mortar lines between three courses.
        let h = (v - 1.0 / 3.0).abs().min((v - 2.0 / 3.0).abs()) - 0.03;
        // Vertical joints, offset half a brick per course (running bond).
        let shift = if (1.0 / 3.0..2.0 / 3.0).contains(&v) { 0.0 } else { 0.5 };
        let uu = (u + shift).fract();
        let vjoint = (uu - 0.5).abs() - 0.03;
        cover(h.min(vjoint)) * 0.75
    });
    c.into_image()
}

/// 15: a brick pickup — two loose bricks in a little pile; an item lying on
/// the floor, not a wall tile.
fn brick_item() -> Image {
    let mut c = Canvas::new();
    c.fill(WHITE, |u, v| {
        let a = box_sd(u, v, 0.40, 0.64, 0.30, 0.14, 0.05);
        let b = box_sd(u, v, 0.58, 0.34, 0.30, 0.14, 0.05);
        cover(a.min(b))
    });
    // Mortar-dark seam where the two bricks meet, for depth.
    c.fill(BLACK, |u, v| {
        let a = box_sd(u, v, 0.40, 0.64, 0.30, 0.14, 0.05);
        let b = box_sd(u, v, 0.58, 0.34, 0.30, 0.14, 0.05);
        cover(a.max(b)) * 0.5
    });
    c.into_image()
}

/// All generated sprite textures, indexed by `engine::Sprite::kind`.
#[derive(Resource)]
pub struct Art {
    pub textures: Vec<Handle<Image>>,
}

impl Art {
    pub fn generate(images: &mut Assets<Image>) -> Self {
        let mut make = |img: Image| images.add(img);
        let textures = vec![
            make(pacman(0.62)),          // 0 wide
            make(pacman(0.30)),          // 1 mid
            make(pacman(0.0)),           // 2 closed
            // 3: body + eyes in white, tinted per ghost by the mod.
            make(ghost(Some(WHITE), Some((WHITE, false)))),
            // 4/12: frightened, self-coloured so the face survives (use a
            // white tint); 12 is the "about to wear off" blink frame.
            make(ghost(Some(SCARED_BLUE), Some((WHITE, true)))),
            // 5: eyes only, for ghosts that have been eaten.
            make(ghost(None, Some((WHITE, false)))),
            make(dot(0.12)),             // 6 pellet
            make(dot(0.30)),             // 7 power pellet
            make(wall()),                // 8 wall
            make(door()),                // 9 ghost-house door
            make(cherry()),              // 10 fruit
            make(heart()),               // 11 life icon
            make(ghost(Some(WHITE), Some((SCARED_RED, true)))), // 12 blink
            make(portal()),              // 13 portal pad
            make(brick_wall()),          // 14 placed brick wall
            make(brick_item()),          // 15 brick pickup
        ];
        assert_eq!(textures.len(), KIND_COUNT);
        Self { textures }
    }

    pub fn get(&self, kind: u32) -> Handle<Image> {
        self.textures[(kind as usize).min(KIND_COUNT - 1)].clone()
    }
}
