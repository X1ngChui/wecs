//! Sandbox-test mod: misbehaves on purpose, selected by the first byte of the
//! host config blob. Used by the demo to verify that a hostile or broken mod
//! is quarantined without affecting the engine or other mods.
//!
//! Modes: 0 = benign no-op (default), 1 = infinite loop (epoch trap),
//! 2 = unbounded allocation (memory-cap trap), 3 = panic (wasm trap),
//! 4 = capability violation (reads another mod's asset with no filesystem
//! capability declared).

use wecs_guest::prelude::*;

fn setup(app: &mut ModApp) {
    let mode = app.config().first().copied().unwrap_or(0);

    app.add_system("chaos", Schedule::Update).run(move |_ctx| match mode {
        1 => loop {
            std::hint::black_box(0u32);
        },
        2 => {
            let mut hoard: Vec<Vec<u8>> = Vec::new();
            loop {
                hoard.push(vec![1u8; 1 << 20]);
                std::hint::black_box(&hoard);
            }
        }
        3 => panic!("chaos mode: deliberate panic"),
        4 => {
            std::hint::black_box(read_asset("mod://example/data/drain.txt"));
        }
        _ => {}
    });
}

wecs_guest::register_mod!(setup);
