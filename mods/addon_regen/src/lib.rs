//! Engine test addon: extends the `example` mod without touching its code.
//!
//! - Imports `example::Health` / `example::Poisoned` via derive attributes;
//! - Orders itself after `example::poison` by full name;
//! - Reads assets across mod boundaries (its own factor and the dependency's
//!   drain rate).

use wecs_guest::prelude::*;

/// Mirror of `example::Health` (layout contract checked on import).
#[derive(Component, Clone, Copy)]
#[component(pod, import = "example::Health")]
#[repr(C)]
struct Health {
    current: f32,
    max: f32,
}

#[derive(Component, Clone, Copy)]
#[component(pod, import = "example::Poisoned")]
#[repr(C)]
struct Poisoned {
    dps: f32,
}

fn setup(app: &mut ModApp) {
    app.component::<Health>();
    app.component::<Poisoned>();

    let factor: f32 = read_asset_string("mod://regen-addon/data/regen_factor.txt")
        .and_then(|s| s.parse().ok())
        .unwrap_or(0.0);
    let drain: f32 = read_asset_string("mod://example/data/drain.txt")
        .and_then(|s| s.parse().ok())
        .unwrap_or(0.0);
    let regen = drain * factor;

    // Heals poisoned entities a fraction of the drain rate. Runs after the
    // poison system of the base mod; dead entities (hp == 0) are left alone so
    // the base mod's death accounting stays intact.
    app.add_system("regen", Schedule::Update)
        .writes::<Health>()
        .with::<Poisoned>()
        .after("example::poison")
        .run(move |ctx| {
            let dt = ctx.dt();
            ctx.for_each(|row| {
                let mut hp: Health = row.get();
                if hp.current > 0.0 && hp.current < hp.max {
                    hp.current = (hp.current + regen * dt).min(hp.max);
                    row.set(hp);
                }
            });
        });
}

wecs_guest::register_mod!(setup);
