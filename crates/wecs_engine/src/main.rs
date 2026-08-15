//! `wecs_game` — the graphical shell. Loads mod packages from a directory and
//! renders whatever they put in the world.
//!
//! ```text
//! wecs_game [mods-dir] [--screenshot <frame> <path>] [--script]
//! ```

use bevy::prelude::*;
use bevy::window::{PresentMode, WindowResolution};
use wecs_engine::{buttons, builtin_components, install_engine, EngineOptions};
use wecs_host::{install_mods_from_dir, ModHostConfig};

const DEFAULT_MODS_DIR: &str = "game";

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mods_dir = args
        .first()
        .filter(|a| !a.starts_with("--"))
        .cloned()
        .unwrap_or_else(|| DEFAULT_MODS_DIR.to_string());

    let mut options = EngineOptions {
        title: "WECS — Pac-Man (all gameplay lives in WASM mods)".into(),
        mods_dir: mods_dir.clone(),
        ..Default::default()
    };
    if let Some(i) = args.iter().position(|a| a == "--menu-at") {
        options.open_menu_at = args.get(i + 1).and_then(|s| s.parse().ok());
    }
    if let Some(i) = args.iter().position(|a| a == "--record") {
        let dir = args.get(i + 1).cloned().unwrap_or_else(|| "frames".into());
        let every: u64 = args.get(i + 2).and_then(|s| s.parse().ok()).unwrap_or(3);
        let until: u64 = args.get(i + 3).and_then(|s| s.parse().ok()).unwrap_or(1800);
        options.record = Some((dir, every, until));
        options.fixed_dt = Some(1.0 / 60.0);
    }
    if args.iter().any(|a| a == "--demo-video") {
        // The recorded story: the autopilot plays the vanilla game, the mod
        // menu opens on camera, the bonus mod is toggled on, and the new
        // round shows the extension (fruit, combo meter) in action.
        options.scripted_input = vec![
            (70, buttons::ACTION),
            (75, 0),
            // The applied loadout restarts into READY: start the new round.
            (1040, buttons::ACTION),
        ];
        options.menu_script = vec![
            (700, 1), // open the loadout menu
            (780, 2), // cursor down -> pacman-bonus (loads right after pacman)
            (860, 3), // toggle it ON
            (950, 4), // apply & restart
        ];
    }

    if args.iter().any(|a| a == "--menu-test") {
        // Regression harness for the loadout validator: turn the base game
        // off while addons stay on, then apply — must refuse with a popup.
        options.scripted_input = vec![(70, buttons::ACTION), (75, 0)];
        options.menu_script = vec![
            (300, 1), // open
            (360, 3), // toggle Pac-Man (cursor row 0) OFF
            (420, 4), // apply -> invalid, popup expected
        ];
    }

    if let Some(i) = args.iter().position(|a| a == "--screenshot") {
        let frame: u64 = args.get(i + 1).and_then(|s| s.parse().ok()).unwrap_or(120);
        let path = args
            .get(i + 2)
            .cloned()
            .unwrap_or_else(|| "screenshot.png".to_string());
        options.screenshot = Some((frame, path));
    }
    if args.iter().any(|a| a == "--script") {
        // A short scripted run so an automated screenshot shows real gameplay:
        // start the round, then walk left, up, and left again.
        // A scripted route so automated screenshots show real gameplay:
        // eat west along the bottom row, climb the left corridor, then take
        // the top-left power pellet (which frightens the ghosts).
        options.scripted_input = vec![
            // Rounds start on Space now — pressed after the READY debounce.
            (70, buttons::ACTION),
            (75, 0),
            (85, buttons::LEFT),
            (280, buttons::UP),
            // Periodic Space taps: restart rounds after a death, and (with
            // the bricks mod) drop a wall mid-run.
            (500, buttons::ACTION),
            (505, 0),
            (640, buttons::LEFT),
            (780, buttons::UP),
            (830, buttons::ACTION),
            (835, 0),
            (900, buttons::DOWN),
            // Restart mid-run: the maze rerolls and the score resets.
            (1200, buttons::RESTART),
            (1290, buttons::ACTION),
            (1300, buttons::LEFT),
        ];
    }

    let mut app = App::new();
    app.add_plugins(
        DefaultPlugins
            .set(WindowPlugin {
                primary_window: Some(Window {
                    title: options.title.clone(),
                    resolution: WindowResolution::new(options.width as u32, options.height as u32),
                    present_mode: PresentMode::AutoVsync,
                    resizable: false,
                    ..default()
                }),
                ..default()
            })
            .set(ImagePlugin::default_nearest()),
    );

    let config = ModHostConfig {
        builtins: builtin_components(),
        // Gameplay mods get a generous but finite slice of each frame.
        call_budget_ms: Some(50),
        ..Default::default()
    };
    install_mods_from_dir(&mut app, &mods_dir, config)?;
    install_engine(&mut app, options);

    for m in wecs_host::mod_manifests(app.world()) {
        println!("[wecs] loaded mod {} v{}", m.id, m.version);
    }

    app.run();
    Ok(())
}
