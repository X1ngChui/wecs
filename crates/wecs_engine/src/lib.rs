//! WECS engine shell: runs mods inside a full Bevy app and gives them a screen.
//!
//! The engine defines a handful of **builtin components** that mods import and
//! attach to their own entities:
//!
//! | component | fields | meaning |
//! |---|---|---|
//! | `engine::Transform2D` | `x, y, rot, scale: f32` | world position (pixels, y up), rotation (radians), uniform scale |
//! | `engine::Sprite` | `kind, color: u32`, `size, layer: f32` | which generated sprite, RGBA tint, pixel size, draw order |
//! | `engine::Input` | `dir_x, dir_y: f32`, `held, pressed: u32` | written by the engine into **every** entity that carries it |
//! | `engine::Label` | `slot, kind: u32`, `value: i32`, `color: u32` | HUD text: which screen slot, which template, the number to show |
//!
//! Mods never see Bevy: they write component bytes, the engine mirrors those
//! into sprites and text each frame.

use bevy::ecs::component::ComponentId;
use bevy::ecs::prelude::QueryBuilder;
use bevy::ecs::query::QueryState;
use bevy::prelude::*;
use bevy::sprite::Anchor;
use wecs_host::{BuiltinComponent, FrameClock, SharedRegistry, WecsTick};

pub mod art;
mod menu;

use art::Art;

// ---------------- builtin component layouts ----------------

/// `engine::Transform2D`
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Transform2D {
    pub x: f32,
    pub y: f32,
    pub rot: f32,
    pub scale: f32,
}

/// `engine::Sprite`
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SpriteData {
    pub kind: u32,
    /// Packed `0xRRGGBBAA`.
    pub color: u32,
    pub size: f32,
    pub layer: f32,
}

/// `engine::Input`
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct InputData {
    pub dir_x: f32,
    pub dir_y: f32,
    /// Bitmask of buttons currently held (see [`buttons`]).
    pub held: u32,
    /// Bitmask of buttons pressed this frame.
    pub pressed: u32,
}

/// `engine::Label`
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct LabelData {
    pub slot: u32,
    pub kind: u32,
    pub value: i32,
    pub color: u32,
}

/// Button bits used in [`InputData::held`] / [`InputData::pressed`].
pub mod buttons {
    pub const UP: u32 = 1 << 0;
    pub const DOWN: u32 = 1 << 1;
    pub const LEFT: u32 = 1 << 2;
    pub const RIGHT: u32 = 1 << 3;
    pub const ACTION: u32 = 1 << 4;
    pub const RESTART: u32 = 1 << 5;
    pub const PAUSE: u32 = 1 << 6;
}

/// The builtin components to register with the mod host.
pub fn builtin_components() -> Vec<BuiltinComponent> {
    vec![
        BuiltinComponent::new("engine::Transform2D", 16),
        BuiltinComponent::new("engine::Sprite", 16),
        BuiltinComponent::new("engine::Input", 16),
        BuiltinComponent::new("engine::Label", 16),
    ]
}

/// Read a POD value out of a dynamic component's raw bytes.
///
/// # Safety
/// `ptr` must point to at least `size_of::<T>()` initialized bytes of a
/// component registered with that size.
unsafe fn read_pod<T: Copy>(ptr: bevy::ptr::Ptr<'_>) -> T {
    unsafe { std::ptr::read_unaligned(ptr.as_ptr() as *const T) }
}

// ---------------- engine resources ----------------

#[derive(Resource, Clone, Copy)]
struct BuiltinIds {
    transform: ComponentId,
    sprite: ComponentId,
    input: ComponentId,
    label: ComponentId,
}

#[derive(Resource)]
struct EngineQueries {
    sprites: QueryState<Entity, ()>,
    inputs: QueryState<Entity, ()>,
    labels: QueryState<Entity, ()>,
}

/// Pooled render entities, reused frame to frame.
#[derive(Resource, Default)]
struct SpritePool {
    entities: Vec<Entity>,
}

#[derive(Resource, Default)]
struct LabelPool {
    entities: Vec<Entity>,
}

/// One-shot button presses injected by engine chrome (the mod menu) into the
/// next frame's `engine::Input`.
#[derive(Resource, Default)]
pub struct InjectedInput {
    pub pressed: u32,
}

/// Options for the engine shell.
#[derive(Resource, Clone, Debug)]
pub struct EngineOptions {
    pub title: String,
    pub width: f32,
    pub height: f32,
    /// Solid background colour behind everything.
    pub clear_color: Color,
    /// Take a screenshot at this frame and exit shortly after (headless CI).
    pub screenshot: Option<(u64, String)>,
    /// Synthetic key presses for scripted/demo runs: `(frame, button bits)`.
    pub scripted_input: Vec<(u64, u32)>,
    /// Directory the mod packages were loaded from (loadout persistence).
    pub mods_dir: String,
    /// Open the mod menu automatically at this frame (verification runs).
    pub open_menu_at: Option<u64>,
    /// Scripted menu actions for recorded demos: `(frame, action)` with
    /// 1 = open, 2 = cursor down, 3 = toggle, 4 = apply.
    pub menu_script: Vec<(u64, u8)>,
    /// Record a PNG frame sequence: `(directory, every_n_frames, until_frame)`.
    pub record: Option<(String, u64, u64)>,
    /// Force a constant simulation dt (recording stays smooth even when
    /// screenshot readbacks slow the app below real time).
    pub fixed_dt: Option<f32>,
}

impl Default for EngineOptions {
    fn default() -> Self {
        Self {
            title: "WECS".into(),
            width: 760.0,
            height: 900.0,
            clear_color: Color::srgb(0.02, 0.02, 0.06),
            screenshot: None,
            scripted_input: Vec::new(),
            mods_dir: "game".into(),
            open_menu_at: None,
            menu_script: Vec::new(),
            record: None,
            fixed_dt: None,
        }
    }
}

/// Screen anchor for each `engine::Label` slot, as a fraction of the window
/// half-extent plus the text alignment to use.
fn label_slot(slot: u32, w: f32, h: f32) -> (Vec3, Anchor, f32) {
    let m = 24.0;
    match slot {
        0 => (Vec3::new(-w / 2.0 + m, h / 2.0 - m, 100.0), Anchor::TOP_LEFT, 26.0),
        1 => (Vec3::new(w / 2.0 - m, h / 2.0 - m, 100.0), Anchor::TOP_RIGHT, 26.0),
        2 => (Vec3::new(0.0, 40.0, 100.0), Anchor::CENTER, 44.0),
        3 => (Vec3::new(0.0, -20.0, 100.0), Anchor::CENTER, 22.0),
        4 => (Vec3::new(-w / 2.0 + m, -h / 2.0 + m, 100.0), Anchor::BOTTOM_LEFT, 24.0),
        6 => (Vec3::new(0.0, h / 2.0 - m, 100.0), Anchor::TOP_CENTER, 24.0),
        _ => (Vec3::new(w / 2.0 - m, -h / 2.0 + m, 100.0), Anchor::BOTTOM_RIGHT, 24.0),
    }
}

/// Text templates addressable from `engine::Label::kind`.
fn label_text(kind: u32, value: i32) -> String {
    match kind {
        0 => format!("{value}"),
        1 => format!("SCORE  {value}"),
        2 => format!("LIVES  {value}"),
        3 => format!("LEVEL  {value}"),
        5 => format!("HIGH  {value}"),
        6 => format!("x{value}"),
        7 => format!("FRUIT  {value}"),
        8 => format!("BRICK  {value}"),
        // 4: message table
        4 => match value {
            1 => "READY!".into(),
            2 => "GAME OVER".into(),
            3 => "YOU WIN!".into(),
            4 => "PAUSED".into(),
            5 => "PRESS SPACE TO START".into(),
            6 => "PRESS R TO RESTART".into(),
            7 => "LEVEL CLEAR".into(),
            8 => "BONUS!".into(),
            _ => String::new(),
        },
        _ => String::new(),
    }
}

fn unpack_color(rgba: u32) -> Color {
    Color::srgba_u8(
        (rgba >> 24) as u8,
        (rgba >> 16) as u8,
        (rgba >> 8) as u8,
        rgba as u8,
    )
}

// ---------------- installation ----------------

/// Add the rendering/input shell to an app that already has mods installed.
pub fn install_engine(app: &mut App, options: EngineOptions) {
    let ids = {
        let shared = app.world().resource::<SharedRegistry>().clone();
        let reg = shared.0.lock().expect("registry mutex poisoned");
        let lookup = |name: &str| {
            reg.component_by_name(name)
                .and_then(|id| reg.component(id).ok().map(|d| d.id))
                .unwrap_or_else(|| panic!("builtin component `{name}` not registered"))
        };
        BuiltinIds {
            transform: lookup("engine::Transform2D"),
            sprite: lookup("engine::Sprite"),
            input: lookup("engine::Input"),
            label: lookup("engine::Label"),
        }
    };

    let queries = {
        let world = app.world_mut();
        let build = |world: &mut World, a: ComponentId, b: Option<ComponentId>| {
            let mut qb = QueryBuilder::<Entity>::new(world);
            qb.with_id(a);
            if let Some(b) = b {
                qb.with_id(b);
            }
            qb.build()
        };
        EngineQueries {
            sprites: build(world, ids.transform, Some(ids.sprite)),
            inputs: build(world, ids.input, None),
            labels: build(world, ids.label, None),
        }
    };

    let mods_dir = options.mods_dir.clone();
    app.insert_resource(ids)
        .insert_resource(queries)
        .insert_resource(options)
        .init_resource::<SpritePool>()
        .init_resource::<LabelPool>()
        .init_resource::<InjectedInput>()
        .init_resource::<menu::MenuState>()
        .init_resource::<EngineFrames>()
        .add_systems(Startup, setup_scene)
        .add_systems(First, drive_clock.before(WecsTick))
        .add_systems(PreUpdate, sync_input.after(bevy::input::InputSystems))
        .add_systems(Update, menu::menu_controller)
        .add_systems(PostUpdate, (sync_sprites, sync_labels))
        .add_systems(Update, (screenshot_driver, recorder));

    // A saved loadout applies before the first frame, so a disabled mod's
    // Startup systems never run.
    menu::apply_saved_loadout(app.world_mut(), &mods_dir);
}

fn setup_scene(mut commands: Commands, mut images: ResMut<Assets<Image>>, opts: Res<EngineOptions>) {
    commands.spawn(Camera2d);
    commands.insert_resource(ClearColor(opts.clear_color));
    let art = Art::generate(&mut images);
    commands.insert_resource(art);
}

/// Engine-shell frame counter. Unlike [`FrameClock::frame`] this keeps
/// counting while the simulation is paused (menu open), so shell timelines —
/// scripted input, menu scripts, the recorder — never stall on a freeze.
#[derive(Resource, Default, Clone, Copy)]
pub struct EngineFrames(pub u64);

/// Feed frame time to the mod host: real time, or a constant when recording.
fn drive_clock(
    time: Res<Time>,
    opts: Res<EngineOptions>,
    mut clock: ResMut<FrameClock>,
    mut frames: ResMut<EngineFrames>,
) {
    // Clamp so a stalled frame (window drag, breakpoint) cannot teleport
    // gameplay; mods see a sane dt.
    clock.dt = opts.fixed_dt.unwrap_or_else(|| time.delta_secs().min(0.1));
    frames.0 += 1;
}

/// Write the current input state into every entity carrying `engine::Input`.
fn sync_input(world: &mut World) {
    let (dir, held, pressed) = {
        let keys = world.resource::<ButtonInput<KeyCode>>();
        let mut held = 0u32;
        let mut pressed = 0u32;
        let mut mark = |bit: u32, codes: &[KeyCode]| {
            if codes.iter().any(|k| keys.pressed(*k)) {
                held |= bit;
            }
            if codes.iter().any(|k| keys.just_pressed(*k)) {
                pressed |= bit;
            }
        };
        mark(buttons::UP, &[KeyCode::ArrowUp, KeyCode::KeyW]);
        mark(buttons::DOWN, &[KeyCode::ArrowDown, KeyCode::KeyS]);
        mark(buttons::LEFT, &[KeyCode::ArrowLeft, KeyCode::KeyA]);
        mark(buttons::RIGHT, &[KeyCode::ArrowRight, KeyCode::KeyD]);
        mark(buttons::ACTION, &[KeyCode::Space, KeyCode::Enter]);
        mark(buttons::RESTART, &[KeyCode::KeyR]);
        mark(buttons::PAUSE, &[KeyCode::KeyP, KeyCode::Escape]);

        // Scripted input for screenshot/demo runs, on the shell timeline
        // (keeps running while the sim is paused).
        let frame = world.resource::<EngineFrames>().0;
        let opts = world.resource::<EngineOptions>();
        if let Some((_, bits)) = opts.scripted_input.iter().rev().find(|(f, _)| *f <= frame) {
            let prev = opts
                .scripted_input
                .iter()
                .rev()
                .find(|(f, _)| *f <= frame.saturating_sub(1))
                .map(|(_, b)| *b)
                .unwrap_or(0);
            held |= bits;
            pressed |= bits & !prev;
        }

        // Engine chrome (mod menu) swallows gameplay input while open and can
        // inject one-shot presses (e.g. RESTART after applying a loadout).
        if world.resource::<menu::MenuState>().open {
            held = 0;
            pressed = 0;
        }
        pressed |= std::mem::take(&mut world.resource_mut::<InjectedInput>().pressed);

        let dir = Vec2::new(
            ((held & buttons::RIGHT != 0) as i32 - (held & buttons::LEFT != 0) as i32) as f32,
            ((held & buttons::UP != 0) as i32 - (held & buttons::DOWN != 0) as i32) as f32,
        );
        (dir, held, pressed)
    };

    let ids = *world.resource::<BuiltinIds>();
    let mut queries = world.remove_resource::<EngineQueries>().expect("engine queries");
    let targets: Vec<Entity> = queries.inputs.iter(world).collect();
    world.insert_resource(queries);

    let data = InputData { dir_x: dir.x, dir_y: dir.y, held, pressed };
    for e in targets {
        if let Ok(mut entity) = world.get_entity_mut(e)
            && let Ok(mut dst) = entity.get_mut_by_id(ids.input)
        {
            // SAFETY: `engine::Input` is registered as 16 raw bytes with
            // exactly this layout.
            unsafe {
                std::ptr::write_unaligned(dst.as_mut().as_ptr() as *mut InputData, data);
            }
        }
    }
}

/// Mirror every `(Transform2D, Sprite)` entity into a pooled Bevy sprite.
fn sync_sprites(world: &mut World) {
    let ids = *world.resource::<BuiltinIds>();
    let mut queries = world.remove_resource::<EngineQueries>().expect("engine queries");
    let entities: Vec<Entity> = queries.sprites.iter(world).collect();
    world.insert_resource(queries);

    let mut wanted: Vec<(Transform2D, SpriteData)> = Vec::with_capacity(entities.len());
    for e in entities {
        let entity = world.entity(e);
        let (Ok(t), Ok(s)) = (entity.get_by_id(ids.transform), entity.get_by_id(ids.sprite))
        else {
            continue;
        };
        // SAFETY: both builtins are registered as 16 raw bytes with these layouts.
        unsafe {
            wanted.push((read_pod::<Transform2D>(t), read_pod::<SpriteData>(s)));
        }
    }

    if std::env::var_os("WECS_DEBUG").is_some() {
        let frame = world.resource::<FrameClock>().frame;
        if frame.is_multiple_of(30) {
            let sample: Vec<String> = wanted
                .iter()
                .take(4)
                .map(|(t, s)| format!("({:.0},{:.0} k{} sz{:.0})", t.x, t.y, s.kind, s.size))
                .collect();
            println!("[dbg] frame {frame}: {} sprites {}", wanted.len(), sample.join(" "));
        }
    }

    let art = world.resource::<Art>().textures.clone();
    let mut pool = world.remove_resource::<SpritePool>().unwrap_or_default();

    for (i, (t, s)) in wanted.iter().enumerate() {
        let handle = art[(s.kind as usize).min(art.len() - 1)].clone();
        let size = if s.size > 0.0 { s.size } else { 16.0 };
        let scale = if t.scale > 0.0 { t.scale } else { 1.0 };
        let transform = Transform {
            translation: Vec3::new(t.x, t.y, s.layer),
            rotation: Quat::from_rotation_z(t.rot),
            scale: Vec3::splat(scale),
        };
        let sprite = Sprite {
            image: handle,
            color: unpack_color(s.color),
            custom_size: Some(Vec2::splat(size)),
            ..default()
        };
        match pool.entities.get(i) {
            Some(&e) if world.get_entity(e).is_ok() => {
                world.entity_mut(e).insert((sprite, transform, Visibility::Visible));
            }
            _ => {
                let e = world.spawn((sprite, transform, Visibility::Visible)).id();
                if i < pool.entities.len() {
                    pool.entities[i] = e;
                } else {
                    pool.entities.push(e);
                }
            }
        }
    }
    // Park the unused tail instead of despawning: pooling keeps archetype
    // churn out of the frame loop.
    for i in wanted.len()..pool.entities.len() {
        let e = pool.entities[i];
        if let Ok(mut entity) = world.get_entity_mut(e) {
            entity.insert(Visibility::Hidden);
        }
    }
    world.insert_resource(pool);
}

/// Mirror every `engine::Label` into a pooled `Text2d`.
fn sync_labels(world: &mut World) {
    let ids = *world.resource::<BuiltinIds>();
    let mut queries = world.remove_resource::<EngineQueries>().expect("engine queries");
    let entities: Vec<Entity> = queries.labels.iter(world).collect();
    world.insert_resource(queries);

    let mut wanted: Vec<LabelData> = Vec::with_capacity(entities.len());
    for e in entities {
        if let Ok(ptr) = world.entity(e).get_by_id(ids.label) {
            // SAFETY: `engine::Label` is registered as 16 raw bytes.
            unsafe { wanted.push(read_pod::<LabelData>(ptr)) }
        }
    }
    wanted.sort_by_key(|l| l.slot);

    let (w, h) = {
        let opts = world.resource::<EngineOptions>();
        (opts.width, opts.height)
    };
    let mut pool = world.remove_resource::<LabelPool>().unwrap_or_default();

    for (i, l) in wanted.iter().enumerate() {
        let (pos, anchor, font_size) = label_slot(l.slot, w, h);
        let text = label_text(l.kind, l.value);
        let bundle = (
            Text2d::new(text),
            TextFont { font_size: FontSize::Px(font_size), ..default() },
            TextColor(unpack_color(l.color)),
            anchor,
            Transform::from_translation(pos),
            Visibility::Visible,
        );
        match pool.entities.get(i) {
            Some(&e) if world.get_entity(e).is_ok() => {
                world.entity_mut(e).insert(bundle);
            }
            _ => {
                let e = world.spawn(bundle).id();
                if i < pool.entities.len() {
                    pool.entities[i] = e;
                } else {
                    pool.entities.push(e);
                }
            }
        }
    }
    for i in wanted.len()..pool.entities.len() {
        let e = pool.entities[i];
        if let Ok(mut entity) = world.get_entity_mut(e) {
            entity.insert(Visibility::Hidden);
        }
    }
    world.insert_resource(pool);
}

/// Frame-sequence recorder: saves every Nth frame as a numbered PNG and exits
/// at the end frame. Assembled into a video offline.
fn recorder(
    mut commands: Commands,
    opts: Res<EngineOptions>,
    frames: Res<EngineFrames>,
    mut exit: MessageWriter<AppExit>,
) {
    let Some((dir, every, until)) = opts.record.clone() else { return };
    if frames.0 <= until && frames.0.is_multiple_of(every.max(1)) {
        let path = format!("{dir}/frame_{:05}.png", frames.0);
        commands
            .spawn(bevy::render::view::screenshot::Screenshot::primary_window())
            .observe(bevy::render::view::screenshot::save_to_disk(path));
    }
    // Slack for the last readbacks to reach disk.
    if frames.0 > until + 30 {
        exit.write(AppExit::Success);
    }
}

/// Screenshot-and-exit driver for scripted runs (used to verify rendering
/// without a human at the keyboard).
fn screenshot_driver(
    mut commands: Commands,
    opts: Res<EngineOptions>,
    frames: Res<EngineFrames>,
    mut exit: MessageWriter<AppExit>,
    mut taken: Local<bool>,
) {
    let Some((at_frame, path)) = opts.screenshot.clone() else { return };
    if !*taken && frames.0 >= at_frame {
        *taken = true;
        commands
            .spawn(bevy::render::view::screenshot::Screenshot::primary_window())
            .observe(bevy::render::view::screenshot::save_to_disk(path.clone()));
        println!("[wecs] screenshot at frame {} -> {path}", frames.0);
    }
    // Give the render app a few frames to flush the capture to disk.
    if *taken && frames.0 >= at_frame + 20 {
        exit.write(AppExit::Success);
    }
}
