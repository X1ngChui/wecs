//! Mod loadout menu: engine-native UI for choosing which mods run.
//!
//! `M` opens/closes the menu. Up/Down moves, Space toggles, Enter applies:
//! the chosen set is written through [`wecs_host::set_mod_enabled`] (which
//! despawns a disabled mod's entities and re-runs an enabled mod's Startup
//! systems), persisted to `<mods-dir>/loadout.txt`, and a RESTART press is
//! injected so the surviving game mods begin a fresh round.
//!
//! Toggles are taken literally — nothing is silently cascaded. Applying a
//! loadout that breaks a manifest dependency is refused outright: a popup
//! names every missing dependency and the loadout stays unapplied until the
//! player fixes it.

use std::collections::HashMap;
use std::path::PathBuf;

use bevy::prelude::*;
use bevy::sprite::Anchor;
use wecs_host::{mod_manifests, mod_states, set_mod_enabled, SimPaused};

use crate::{buttons, EngineOptions, InjectedInput};

/// One row in the menu.
struct Entry {
    id: String,
    title: String,
    pending: bool,
    quarantined: bool,
}

#[derive(Resource, Default)]
pub(crate) struct MenuState {
    pub(crate) open: bool,
    cursor: usize,
    entries: Vec<Entry>,
    /// `id -> direct dependencies` from the manifests.
    deps: HashMap<String, Vec<String>>,
    /// An "invalid loadout" popup is showing; input dismisses it.
    error: bool,
}

/// Marker for every UI entity the menu spawns (bulk despawn on close).
#[derive(Component)]
struct MenuUi;

/// Marker for the invalid-loadout popup's entities.
#[derive(Component)]
struct ErrorUi;

#[derive(Component)]
struct MenuLine(usize);

#[derive(Component)]
struct MenuHint;

const MENU_BG: Color = Color::srgba(0.01, 0.01, 0.045, 0.985);
const MENU_ON: Color = Color::srgb(1.0, 0.88, 0.0);
const MENU_OFF: Color = Color::srgb(0.45, 0.45, 0.55);
const MENU_BAD: Color = Color::srgb(1.0, 0.35, 0.35);
const MENU_DIM: Color = Color::srgb(0.75, 0.75, 0.8);

/// Where the loadout is persisted, next to the mod packages.
pub(crate) fn loadout_path(mods_dir: &str) -> PathBuf {
    PathBuf::from(mods_dir).join("loadout.txt")
}

/// Apply a previously saved loadout right after install, before the first
/// frame — a disabled mod's Startup systems then never run at all.
pub(crate) fn apply_saved_loadout(world: &mut World, mods_dir: &str) {
    let Ok(text) = std::fs::read_to_string(loadout_path(mods_dir)) else { return };
    for line in text.lines() {
        let Some((id, flag)) = line.split_once('=') else { continue };
        if flag.trim() == "0"
            && let Err(e) = set_mod_enabled(world, id.trim(), false)
        {
            eprintln!("[wecs] loadout: cannot disable `{}`: {e}", id.trim());
        }
    }
}

fn save_loadout(mods_dir: &str, entries: &[Entry]) {
    let text: String =
        entries.iter().map(|e| format!("{}={}\n", e.id, if e.pending { 1 } else { 0 })).collect();
    if let Err(e) = std::fs::write(loadout_path(mods_dir), text) {
        eprintln!("[wecs] loadout: cannot save: {e}");
    }
}

/// Every dependency broken by the pending loadout, as human-readable lines.
/// Direct dependencies suffice: a missing transitive dependency is always
/// some enabled mod's missing direct one.
fn loadout_violations(entries: &[Entry], deps: &HashMap<String, Vec<String>>) -> Vec<String> {
    let on = |id: &str| entries.iter().any(|e| e.id == id && e.pending);
    entries
        .iter()
        .filter(|e| e.pending)
        .flat_map(|e| {
            deps.get(&e.id)
                .into_iter()
                .flatten()
                .filter(|d| !on(d))
                .map(|d| format!("`{}` needs `{}` enabled", e.id, d))
                .collect::<Vec<_>>()
        })
        .collect()
}

/// Exclusive system: owns the whole menu lifecycle.
pub(crate) fn menu_controller(world: &mut World) {
    #[allow(unused_mut)]
    let (mut open_pressed, up_key, mut down, mut toggle, mut apply) = {
        let keys = world.resource::<ButtonInput<KeyCode>>();
        (
            keys.just_pressed(KeyCode::KeyM),
            keys.just_pressed(KeyCode::ArrowUp) || keys.just_pressed(KeyCode::KeyW),
            keys.just_pressed(KeyCode::ArrowDown) || keys.just_pressed(KeyCode::KeyS),
            keys.just_pressed(KeyCode::Space),
            keys.just_pressed(KeyCode::Enter),
        )
    };
    let up = up_key;
    // Scripted actions for automated verification and recorded demos.
    let mut scripted_open;
    {
        // Shell timeline: still advances while the menu (pause) is open.
        let frame = world.resource::<crate::EngineFrames>().0;
        let opts = world.resource::<EngineOptions>();
        scripted_open = opts.open_menu_at == Some(frame);
        for &(f, action) in &opts.menu_script {
            if f != frame {
                continue;
            }
            match action {
                1 => scripted_open = true,
                2 => down = true,
                3 => toggle = true,
                4 => apply = true,
                5 => open_pressed = true, // close
                _ => {}
            }
        }
    }

    let is_open = world.resource::<MenuState>().open;
    if !is_open {
        if open_pressed || scripted_open {
            open_menu(world);
        }
        return;
    }

    if open_pressed {
        close_menu(world);
        return;
    }

    let mut state = world.remove_resource::<MenuState>().expect("menu state");

    // While the invalid-loadout popup is up, the first key only dismisses it.
    if state.error {
        if up || down || toggle || apply {
            let doomed: Vec<Entity> = {
                let mut q = world.query_filtered::<Entity, With<ErrorUi>>();
                q.iter(world).collect()
            };
            for e in doomed {
                world.despawn(e);
            }
            state.error = false;
        }
        world.insert_resource(state);
        return;
    }

    if !state.entries.is_empty() {
        if up {
            state.cursor = state.cursor.checked_sub(1).unwrap_or(state.entries.len() - 1);
        }
        if down {
            state.cursor = (state.cursor + 1) % state.entries.len();
        }
        if toggle {
            // Exactly what the player asked for — validation happens on
            // apply, and an invalid combination is refused, not repaired.
            let e = &mut state.entries[state.cursor];
            e.pending = !e.pending;
        }
    }

    if apply {
        let violations = loadout_violations(&state.entries, &state.deps);
        if !violations.is_empty() {
            spawn_error_popup(world, &violations);
            state.error = true;
            world.insert_resource(state);
            return;
        }
        let mods_dir = world.resource::<EngineOptions>().mods_dir.clone();
        for e in &state.entries {
            if let Err(err) = set_mod_enabled(world, &e.id, e.pending) {
                eprintln!("[wecs] loadout: `{}`: {err}", e.id);
            }
        }
        save_loadout(&mods_dir, &state.entries);
        // Fresh round for whatever remains enabled.
        world.resource_mut::<InjectedInput>().pressed |= buttons::RESTART;
        world.insert_resource(state);
        close_menu(world);
        return;
    }

    redraw(world, &state);
    world.insert_resource(state);
}

fn open_menu(world: &mut World) {
    let manifests = mod_manifests(world);
    let states = mod_states(world);
    let deps: HashMap<String, Vec<String>> = manifests
        .iter()
        .map(|m| (m.id.clone(), m.dependencies.keys().cloned().collect()))
        .collect();
    let entries: Vec<Entry> = manifests
        .iter()
        .map(|m| {
            let st = states.iter().find(|(id, ..)| *id == m.id);
            Entry {
                id: m.id.clone(),
                title: format!("{}  v{}", m.name, m.version),
                pending: st.is_none_or(|(_, enabled, _)| *enabled),
                quarantined: st.is_some_and(|(_, _, q)| q.is_some()),
            }
        })
        .collect();

    let (w, h) = {
        let o = world.resource::<EngineOptions>();
        (o.width, o.height)
    };
    world.spawn((
        MenuUi,
        Sprite::from_color(MENU_BG, Vec2::new(w * 0.96, h * 0.62)),
        Transform::from_translation(Vec3::new(0.0, 0.0, 200.0)),
    ));
    world.spawn((
        MenuUi,
        Text2d::new("MOD LOADOUT"),
        TextFont { font_size: FontSize::Px(40.0), ..default() },
        TextColor(MENU_ON),
        Anchor::CENTER,
        Transform::from_translation(Vec3::new(0.0, h * 0.21, 201.0)),
    ));
    for i in 0..entries.len() {
        world.spawn((
            MenuUi,
            MenuLine(i),
            Text2d::new(""),
            TextFont { font_size: FontSize::Px(26.0), ..default() },
            TextColor(MENU_DIM),
            Anchor::CENTER,
            Transform::from_translation(Vec3::new(0.0, h * 0.21 - 70.0 - i as f32 * 44.0, 201.0)),
        ));
    }
    world.spawn((
        MenuUi,
        MenuHint,
        Text2d::new("UP/DOWN select   SPACE toggle   ENTER apply & restart   M close"),
        TextFont { font_size: FontSize::Px(16.0), ..default() },
        TextColor(MENU_DIM),
        Anchor::CENTER,
        Transform::from_translation(Vec3::new(0.0, -h * 0.24, 201.0)),
    ));

    let state = MenuState { open: true, cursor: 0, entries, deps, error: false };
    redraw(world, &state);
    world.insert_resource(state);
    // A modal menu freezes the simulation: no mod system runs, no event or
    // clock advances, until it closes.
    world.insert_resource(SimPaused(true));
}

fn close_menu(world: &mut World) {
    let doomed: Vec<Entity> = {
        let mut q = world.query_filtered::<Entity, With<MenuUi>>();
        q.iter(world).collect()
    };
    for e in doomed {
        world.despawn(e);
    }
    world.resource_mut::<MenuState>().open = false;
    world.insert_resource(SimPaused(false));
}

/// Modal "INVALID LOADOUT" popup listing every broken dependency.
fn spawn_error_popup(world: &mut World, violations: &[String]) {
    let w = world.resource::<EngineOptions>().width;
    let lines = violations.len().min(6);
    let box_h = 150.0 + lines as f32 * 30.0;
    world.spawn((
        MenuUi,
        ErrorUi,
        Sprite::from_color(Color::srgba(0.14, 0.02, 0.02, 0.99), Vec2::new(w * 0.8, box_h)),
        Transform::from_translation(Vec3::new(0.0, 0.0, 210.0)),
    ));
    world.spawn((
        MenuUi,
        ErrorUi,
        Text2d::new("INVALID LOADOUT"),
        TextFont { font_size: FontSize::Px(30.0), ..default() },
        TextColor(MENU_BAD),
        Anchor::CENTER,
        Transform::from_translation(Vec3::new(0.0, box_h / 2.0 - 40.0, 211.0)),
    ));
    for (i, line) in violations.iter().take(lines).enumerate() {
        world.spawn((
            MenuUi,
            ErrorUi,
            Text2d::new(line.clone()),
            TextFont { font_size: FontSize::Px(20.0), ..default() },
            TextColor(MENU_DIM),
            Anchor::CENTER,
            Transform::from_translation(Vec3::new(
                0.0,
                box_h / 2.0 - 85.0 - i as f32 * 30.0,
                211.0,
            )),
        ));
    }
    world.spawn((
        MenuUi,
        ErrorUi,
        Text2d::new("nothing was applied - press any key"),
        TextFont { font_size: FontSize::Px(16.0), ..default() },
        TextColor(MENU_DIM),
        Anchor::CENTER,
        Transform::from_translation(Vec3::new(0.0, -box_h / 2.0 + 24.0, 211.0)),
    ));
}

fn redraw(world: &mut World, state: &MenuState) {
    let mut q = world.query::<(&MenuLine, &mut Text2d, &mut TextColor)>();
    for (line, mut text, mut color) in q.iter_mut(world) {
        let Some(e) = state.entries.get(line.0) else { continue };
        let cursor = if line.0 == state.cursor { ">" } else { " " };
        let mark = if e.pending { "[ON] " } else { "[OFF]" };
        let tag = if e.quarantined { "  (quarantined)" } else { "" };
        text.0 = format!("{cursor} {mark} {}{tag}", e.title);
        color.0 = if e.quarantined {
            MENU_BAD
        } else if e.pending {
            MENU_ON
        } else {
            MENU_OFF
        };
    }
}
