//! WECS host binary:
//! - `demo`  — loads the mods directory, asserts gameplay correctness across
//!   mods, then exercises the M3 sandbox (quarantine) and hot reload.
//! - `bench` — measures per-system roundtrip cost.
//! - `dev`   — runs the mods and hot-reloads whenever a wasm file changes.

use std::collections::HashMap;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{bail, Context, Result};
use bevy_ecs::component::ComponentId;
use bevy_ecs::entity::Entity;
use bevy_ecs::prelude::QueryBuilder;
use bevy_ecs::world::World;
use wecs_host::{ModHost, ModHostConfig};

const DEFAULT_MODS_DIR: &str = "mods";

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let mode = args.get(1).map(String::as_str).unwrap_or("bench");
    match mode {
        "demo" => demo(args.get(2).map_or(DEFAULT_MODS_DIR, String::as_str)),
        "bench" => {
            let dir = args.get(2).map_or(DEFAULT_MODS_DIR, String::as_str);
            let entities: u32 = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(10_000);
            let frames: usize = args.get(4).and_then(|s| s.parse().ok()).unwrap_or(500);
            bench(dir, entities, frames)
        }
        "dev" => dev(args.get(2).map_or(DEFAULT_MODS_DIR, String::as_str)),
        other => bail!("unknown mode `{other}` (expected `demo`, `bench` or `dev`)"),
    }
}

fn config_for(entities: u32) -> ModHostConfig {
    ModHostConfig {
        init_blobs: HashMap::from([("example".to_string(), entities.to_le_bytes().to_vec())]),
        ..Default::default()
    }
}

/// Look up a mod component by its full registered name.
fn find_component(host: &ModHost, name: &str) -> Result<(ComponentId, u32)> {
    host.with_registry(|r| {
        r.components
            .iter()
            .find(|c| c.name == name)
            .map(|c| (c.id, c.size))
    })
    .with_context(|| format!("component `{name}` not registered"))
}

/// Collect `(entity, raw bytes)` for every entity holding `comp`.
fn read_all(world: &mut World, comp: ComponentId, size: u32) -> Vec<(Entity, Vec<u8>)> {
    let mut qb = QueryBuilder::<Entity>::new(world);
    qb.with_id(comp);
    let mut state = qb.build();
    let entities: Vec<Entity> = state.iter(world).collect();
    entities
        .into_iter()
        .map(|e| {
            let ptr = world.entity(e).get_by_id(comp).expect("query guarantees presence");
            // SAFETY: dynamic components are raw byte storage of `size` bytes.
            let bytes = unsafe {
                std::slice::from_raw_parts(ptr.as_ptr(), size as usize).to_vec()
            };
            (e, bytes)
        })
        .collect()
}

fn read_singleton_u32(host: &mut ModHost, comp: ComponentId, size: u32) -> Result<u32> {
    let rows = read_all(host.world_mut(), comp, size);
    anyhow::ensure!(rows.len() == 1, "expected exactly one singleton entity");
    Ok(u32::from_le_bytes(rows[0].1[0..4].try_into().unwrap()))
}

/// Read a numeric data asset the same way the mods do (for the analytic model).
fn asset_f32(path: &str) -> Result<f32> {
    let text = std::fs::read_to_string(path).with_context(|| format!("reading {path}"))?;
    text.trim().parse::<f32>().with_context(|| format!("parsing {path}"))
}

fn demo(mods_dir: &str) -> Result<()> {
    const N: u32 = 90;
    const FRAMES: u32 = 200;
    const DT: f32 = 0.1;

    println!("== WECS M3 demo ==");
    println!("mods dir: {mods_dir}\npopulation: {N}, frames: {FRAMES}, dt: {DT}\n");

    let mut host = ModHost::load_dir(mods_dir, config_for(N))?;

    // --- package/dependency assertions ---
    let manifests = host.manifests();
    let load_order: Vec<&str> = manifests.iter().map(|m| m.id.as_str()).collect();
    println!("load order: {load_order:?}");
    anyhow::ensure!(
        load_order == ["chaos", "example", "regen-addon"],
        "dependency resolution must load `example` before `regen-addon`"
    );
    host.with_registry(|r| -> Result<()> {
        let health = r
            .component_by_name("example::Health")
            .context("example::Health must be registered")?;
        anyhow::ensure!(r.component(health)?.owner == 1, "Health is owned by `example`");
        anyhow::ensure!(
            r.systems.iter().any(|s| s.name == "regen-addon::regen"),
            "addon system must be registered under its namespace"
        );
        Ok(())
    })?;

    let (pos_id, pos_size) = find_component(&host, "example::Position")?;
    let (health_id, health_size) = find_component(&host, "example::Health")?;
    let (kills_id, kills_size) = find_component(&host, "example::KillCount")?;
    let (ticks_id, ticks_size) = find_component(&host, "example::TickCounter")?;

    for _ in 0..FRAMES {
        host.update(DT);
    }
    anyhow::ensure!(
        host.quarantined().is_empty(),
        "no mod should be quarantined in the benign run"
    );

    // --- gameplay assertions (cross-mod: addon regen changes the death rate) ---
    let drain = asset_f32(&format!("{mods_dir}/example_mod/assets/data/drain.txt"))?;
    let factor = asset_f32(&format!("{mods_dir}/addon_regen/assets/data/regen_factor.txt"))?;
    let net = drain - drain * factor;

    let alive = read_all(host.world_mut(), health_id, health_size).len() as u32;
    let kills = read_singleton_u32(&mut host, kills_id, kills_size)?;

    let drained = (FRAMES - 1) as f32 * net * DT + drain * DT;
    let start_hp = |i: u32| 10.0 + (i % 90) as f32;
    let dead_at_most = (0..N).filter(|&i| start_hp(i) <= drained + 0.6).count() as u32;
    let dead_at_least = (0..N).filter(|&i| start_hp(i) <= drained - 0.6).count() as u32;

    println!(
        "alive: {alive}, kills: {kills}, expected dead: {dead_at_least}..={dead_at_most} \
         (net drain {net}/s with addon)"
    );
    anyhow::ensure!(alive + kills == N, "every entity is either alive or tallied");
    anyhow::ensure!(
        (dead_at_least..=dead_at_most).contains(&kills),
        "kill count must match the analytic model INCLUDING the addon's regen"
    );

    let moved = read_all(host.world_mut(), pos_id, pos_size)
        .iter()
        .all(|(_, bytes)| f32::from_le_bytes(bytes[0..4].try_into().unwrap()) > 0.0);
    anyhow::ensure!(moved, "movement system must have advanced every position");

    // Singleton (global component) path: a query-less system counted frames.
    let (gticks_id, gticks_size) = find_component(&host, "example::GlobalTicks")?;
    let global_ticks = read_singleton_u32(&mut host, gticks_id, gticks_size)?;
    println!("global-only system ticks: {global_ticks} (expected {FRAMES})");
    anyhow::ensure!(
        global_ticks == FRAMES,
        "a system with no query must still run once per frame and see its globals"
    );

    let ticks = read_singleton_u32(&mut host, ticks_id, ticks_size)?;
    let expected_ticks = (FRAMES as f32 * DT * 60.0) as u32;
    println!("fixed ticks: {ticks} (expected ~{expected_ticks})");
    anyhow::ensure!(
        ticks.abs_diff(expected_ticks) <= expected_ticks / 100 + 2,
        "fixed-update tick count must match the accumulator model"
    );

    // --- hot reload: world state survives, systems keep running ---
    let reload_time = host.reload()?;
    println!("\nhot reload: {reload_time:?} (state preserved, quarantines cleared)");
    let kills_after_reload = read_singleton_u32(&mut host, kills_id, kills_size)?;
    anyhow::ensure!(
        kills_after_reload == kills,
        "kill tally must survive the reload (state lives in the world)"
    );
    let ticks_before = read_singleton_u32(&mut host, ticks_id, ticks_size)?;
    for _ in 0..30 {
        host.update(DT);
    }
    let ticks_after = read_singleton_u32(&mut host, ticks_id, ticks_size)?;
    anyhow::ensure!(
        ticks_after > ticks_before,
        "systems must keep running after the reload"
    );
    let alive2 = read_all(host.world_mut(), health_id, health_size).len() as u32;
    let kills2 = read_singleton_u32(&mut host, kills_id, kills_size)?;
    anyhow::ensure!(alive2 + kills2 == N, "population accounting still holds after reload");
    anyhow::ensure!(reload_time < Duration::from_secs(1), "reload must be sub-second");

    // --- savegame: schema-checked save / restore ---
    let save = host.save();
    anyhow::ensure!(
        wecs_host::SaveFile::decode(&save.encode())? == save,
        "savegame encode/decode roundtrip"
    );
    let kills_at_save = read_singleton_u32(&mut host, kills_id, kills_size)?;
    let alive_at_save = read_all(host.world_mut(), health_id, health_size).len() as u32;

    for _ in 0..50 {
        host.update(DT); // diverge: more entities die
    }
    let kills_later = read_singleton_u32(&mut host, kills_id, kills_size)?;
    anyhow::ensure!(kills_later > kills_at_save, "state must diverge after the save");

    let report = host.restore(&save)?;
    println!(
        "savegame restore: {} entities ({} migrated, {} dropped, {} unknown)",
        report.entities, report.migrated, report.dropped, report.unknown
    );
    anyhow::ensure!(report.entities == alive_at_save as usize + 1, "population + stats entity");
    anyhow::ensure!(report.migrated == 0 && report.dropped == 0 && report.unknown == 0);
    let kills_restored = read_singleton_u32(&mut host, kills_id, kills_size)?;
    let alive_restored = read_all(host.world_mut(), health_id, health_size).len() as u32;
    anyhow::ensure!(
        kills_restored == kills_at_save && alive_restored == alive_at_save,
        "restore must return the world to the saved state"
    );

    // --- serialized (blob) components: content grows, survives save/restore ---
    let journal_bytes = |save: &wecs_host::SaveFile| -> Result<Vec<u8>> {
        let idx = save
            .components
            .iter()
            .position(|(name, _)| name == "example::Journal")
            .context("Journal in save table")?;
        anyhow::ensure!(
            save.components[idx].1 == u32::MAX,
            "Journal must be recorded as a variable-size component"
        );
        let mut found = None;
        for (_, comps) in &save.entities {
            for (ci, bytes) in comps {
                if *ci == idx as u32 {
                    found = Some(bytes.clone());
                }
            }
        }
        found.context("Journal instance in save")
    };
    let j1 = journal_bytes(&save)?;
    anyhow::ensure!(
        !j1.is_empty() && j1.len() > 2,
        "Journal must contain logged deaths (postcard-encoded Vec/Map)"
    );
    // Restore the earlier save, then re-save: the blob must roundtrip
    // byte-identically through the world's Vec<u8> storage.
    host.restore(&save)?;
    let resaved = host.save();
    anyhow::ensure!(
        journal_bytes(&resaved)? == j1,
        "serialized component must survive save -> restore -> save unchanged"
    );
    // And it keeps growing as more deaths happen after the restore.
    for _ in 0..40 {
        host.update(DT);
    }
    let j2 = journal_bytes(&host.save())?;
    anyhow::ensure!(
        j2.len() > j1.len(),
        "Journal must keep growing after restore (got {} -> {})",
        j1.len(),
        j2.len()
    );
    println!("serialized component: journal blob {} -> {} bytes across restore", j1.len(), j2.len());

    // --- savegame migration: replay the save as if Health were the old
    //     4-byte schema; the mod's migrate hook must upgrade every instance ---
    let health_idx = save
        .components
        .iter()
        .position(|(name, _)| name == "example::Health")
        .context("Health in save table")? as u32;
    let mut legacy = save.clone();
    legacy.components[health_idx as usize].1 = 4;
    for (_, comps) in &mut legacy.entities {
        for (idx, bytes) in comps {
            if *idx == health_idx {
                bytes.truncate(4);
            }
        }
    }
    let report = host.restore(&legacy)?;
    println!(
        "legacy-save restore: {} entities ({} migrated, {} dropped, {} unknown)",
        report.entities, report.migrated, report.dropped, report.unknown
    );
    anyhow::ensure!(
        report.migrated == alive_at_save as usize,
        "every Health instance must go through the migration hook"
    );
    let migrated_max_ok = read_all(host.world_mut(), health_id, health_size)
        .iter()
        .all(|(_, bytes)| f32::from_le_bytes(bytes[4..8].try_into().unwrap()) == 77.0);
    anyhow::ensure!(
        migrated_max_ok,
        "migrated Health values must carry the migrator's sentinel max"
    );
    for _ in 0..30 {
        host.update(DT);
    }
    let alive3 = read_all(host.world_mut(), health_id, health_size).len() as u32;
    let kills3 = read_singleton_u32(&mut host, kills_id, kills_size)?;
    anyhow::ensure!(alive3 + kills3 == N, "accounting holds after the migrated restore");

    // --- sandbox: each misbehavior quarantines chaos, engine keeps going ---
    println!("\nsandbox tests (chaos mod):");
    for (mode, label) in [
        (1u8, "infinite loop (epoch budget)"),
        (2u8, "unbounded allocation (memory cap)"),
        (3u8, "deliberate panic"),
        (4u8, "capability violation (asset read)"),
    ] {
        sandbox_case(mods_dir, mode, label)?;
    }

    println!(
        "\ncross-mod gameplay + sub-second hot reload + savegame/migration + \
         quarantine on loop/OOM/panic/capability-violation: all assertions PASS"
    );
    Ok(())
}

/// Load the mods with chaos in the given misbehavior mode and assert that
/// chaos is quarantined while the other mods keep working.
fn sandbox_case(mods_dir: &str, mode: u8, label: &str) -> Result<()> {
    let t = Instant::now();
    let config = ModHostConfig {
        init_blobs: HashMap::from([
            ("example".to_string(), 50u32.to_le_bytes().to_vec()),
            ("chaos".to_string(), vec![mode]),
        ]),
        call_budget_ms: Some(100), // keep the infinite-loop case fast
        memory_cap_mb: Some(64),   // keep the allocation case fast
        ..Default::default()
    };
    let mut host = ModHost::load_dir(mods_dir, config)?;
    let (ticks_id, ticks_size) = find_component(&host, "example::TickCounter")?;

    for _ in 0..3 {
        host.update(1.0 / 60.0);
    }

    let quarantined = host.quarantined();
    anyhow::ensure!(
        quarantined.iter().any(|(id, _)| id == "chaos"),
        "chaos must be quarantined in mode {mode} ({label})"
    );

    // The engine and the healthy mods keep running.
    let ticks_before = read_singleton_u32(&mut host, ticks_id, ticks_size)?;
    for _ in 0..10 {
        host.update(1.0 / 60.0);
    }
    let ticks_after = read_singleton_u32(&mut host, ticks_id, ticks_size)?;
    anyhow::ensure!(ticks_after > ticks_before, "healthy mods must keep running");

    let reason = &quarantined.iter().find(|(id, _)| id == "chaos").unwrap().1;
    // The root cause is the last line of the (backtrace-bearing) reason.
    let reason_line = reason.lines().last().unwrap_or(reason).trim();
    println!("  mode {mode} ({label}): quarantined in {:?} — {reason_line}", t.elapsed());
    Ok(())
}

fn bench(mods_dir: &str, entities: u32, frames: usize) -> Result<()> {
    const WARMUP: usize = 50;
    let dt = 1.0 / 60.0;

    println!("== WECS M3 bench ==");
    println!("mods dir: {mods_dir}\nentities: {entities}, frames: {frames} (+{WARMUP} warmup)\n");

    let t = Instant::now();
    let mut host = ModHost::load_dir(mods_dir, config_for(entities))?;
    println!("load + init ({} mods): {:?}", host.manifests().len(), t.elapsed());

    for _ in 0..WARMUP {
        host.update(dt);
    }
    let baseline = host.stats();

    let bench_start = Instant::now();
    for _ in 0..frames {
        host.update(dt);
    }
    let elapsed = bench_start.elapsed();

    println!("\n== results ({frames} frames, {entities} entities) ==");
    let mut mod_total_us = 0.0;
    let mut worst_us = 0.0f64;
    for ((name, stats), (_, base)) in host.stats().iter().zip(baseline.iter()) {
        let runs = stats.runs - base.runs;
        if runs == 0 {
            continue;
        }
        let avg = |now: u64, before: u64| (now - before) as f64 / runs as f64 / 1e3;
        let snapshot = avg(stats.snapshot_ns, base.snapshot_ns);
        let call = avg(stats.call_ns, base.call_ns);
        let apply = avg(stats.apply_ns, base.apply_ns);
        let total = snapshot + call + apply;
        mod_total_us += total;
        worst_us = worst_us.max(total);
        println!(
            "  [{name}] snapshot {snapshot:7.1} us | call {call:7.1} us | apply {apply:7.1} us | total {total:7.1} us"
        );
    }
    println!(
        "\n  all mod systems per frame: {mod_total_us:.1} us   (whole frame avg: {:.1} us)",
        elapsed.as_micros() as f64 / frames as f64
    );

    // Same acceptance criterion as M0: a single full-population system
    // roundtrip at 10k entities stays under 500 us.
    let target = 500.0;
    println!(
        "  target (worst single system at {entities} entities < {target} us): {} ({worst_us:.1} us)",
        if worst_us < target { "PASS" } else { "FAIL" }
    );
    Ok(())
}

/// Development loop: run the mods in real time and hot-reload whenever any
/// mod's wasm file changes on disk.
fn dev(mods_dir: &str) -> Result<()> {
    println!("== WECS dev mode == (Ctrl+C to quit)");
    let mut host = ModHost::load_dir(mods_dir, config_for(500))?;

    let wasm_paths: Vec<std::path::PathBuf> =
        host.manifests().iter().map(|m| m.wasm.clone()).collect();
    let mtime = |p: &std::path::Path| -> Option<SystemTime> {
        std::fs::metadata(p).and_then(|m| m.modified()).ok()
    };
    let mut mtimes: Vec<Option<SystemTime>> = wasm_paths.iter().map(|p| mtime(p)).collect();

    let frame_dt = 1.0 / 60.0;
    let mut last_watch = Instant::now();
    loop {
        let frame_start = Instant::now();
        host.update(frame_dt);

        if last_watch.elapsed() > Duration::from_millis(500) {
            last_watch = Instant::now();
            let current: Vec<Option<SystemTime>> = wasm_paths.iter().map(|p| mtime(p)).collect();
            if current != mtimes {
                mtimes = current;
                match host.reload() {
                    Ok(d) => println!("[wecs] hot reload in {d:?}"),
                    Err(e) => println!("[wecs] reload failed (keeping old state): {e}"),
                }
                for (id, reason) in host.quarantined() {
                    println!("[wecs] quarantined: {id} — {reason}");
                }
            }
        }

        if let Some(rest) =
            Duration::from_secs_f32(frame_dt).checked_sub(frame_start.elapsed())
        {
            std::thread::sleep(rest);
        }
    }
}
