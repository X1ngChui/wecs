# M4 Report: Savegames, Transactional Reload & Author Docs

> Date: 2026-08-14 · Builds on M3 ([m3-report.md](m3-report.md))
> Verdict: savegames with schema checks and guest-side migration hooks work
> end-to-end; hot reload is now transactional; mod-author documentation
> shipped. The multi-language guest proof is deferred with a concrete plan
> (toolchain not present on this machine).

## 1. Savegames (WIT 0.4)

### Format & API ([savegame.rs](../crates/wecs_host/src/savegame.rs))

- `SaveFile` = component table `(full name, size)` + entities as
  `(old id, [(table index, bytes)])`; binary encode/decode with the same
  bounds-checked style as the wire protocol (unit-tested, garbage rejected).
- `ModHost::save()` dumps every dynamic component in the world;
  `ModHost::restore(&SaveFile)` despawns all mod-component entities and
  respawns from the save, returning a `RestoreReport
  { entities, migrated, dropped, unknown }`.
- The component table doubles as the schema record (name + size — a real
  field-level schema hash can slot in behind the same table later).

### Migration hook

- New WIT export `migrate-component(full-name, old-size, data) -> option<bytes>`
  (world bumped to `wecs:host@0.4.0`; all manifests now require `^0.4`).
  The SDK provides a default (`None`) and `ModApp::on_migrate(closure)` to
  install a real one; the host calls the *owning* mod, under the usual epoch
  budget, skipping quarantined owners.
- Restore semantics per saved component: size match → direct; mismatch →
  migrate (result must match the new size) or drop; unregistered name (mod
  removed) → skip with a warning.

### Verified in the demo

- Roundtrip: save → 50 frames of divergence (kills increase) → restore →
  kill tally and population **exactly** back to save-time values; simulation
  continues consistently. Encode/decode roundtrip equality.
- Migration: the same save rewritten as a "legacy" file (Health shrunk to the
  old 4-byte layout) restores with **72/72 instances migrated** through the
  example mod's `on_migrate` (sentinel `max = 77.0` proves the guest hook ran,
  not a host-side default).
- Documented limitation: entity ids are not preserved across restore — mods
  must not persist entity ids inside components (guide covers this).

## 2. Transactional hot reload

`ModHost::reload()` now builds the entire new generation first — all
components compiled, instantiated and `init`ed, registry validated — and only
then drops the old runtimes and rewires schedules. On any failure it rolls
back: registry restored from a pre-reload clone, old instances reinserted,
schedules and run states untouched — the session keeps running the previous
code (M3's known limitation closed). Leftovers from a failed init (extra bevy
component ids / event queues) are inert orphans by construction.

## 3. Author documentation

[writing-mods.md](writing-mods.md): package layout, mod.toml reference, SDK
tour (components/events/systems/ordering), cross-mod imports, asset access
and capabilities, the survival rules (state-in-world, no entity ids in saves,
budgets), migration hooks, and the dev loop.

## 4. Multi-language guests — deferred, with a plan

Checked on this machine: only Node.js is available — no `jco`/
`componentize-js` (JS→component), no wasi-sysroot clang (C), no TinyGo/Zig.
Nothing architectural blocks it: the boundary is a versioned WIT world plus
two byte-buffer formats with no Rust-isms (the guest SDK is convenience, not
contract). Plan for the proof:

1. `npm i @bytecodealliance/componentize-js` and implement `init` /
   `run-system` / `migrate-component` against `wit/world.wit` in JS;
   a `DataView`-based reader/writer for the snapshot/mutation formats is
   ~100 lines (spec in `wecs_protocol`'s module docs).
2. Acceptance stays as designed: the JS mod passes the same demo scenario the
   Rust example does.

## 5. Bench & tests

- Worst single system at 10k entities: **288 µs** (PASS < 500 µs); savegame
  machinery adds nothing to the per-frame path.
- 13 unit tests green (protocol, manifest resolution, asset routing, event
  cursors, savegame codec); clippy clean.

## 6. Status: design-doc milestones

M0 (perf validation) ✅ · M1 (systems/scheduling/events) ✅ ·
M2 (packaging/multi-mod/assets) ✅ · M3 (sandbox/quarantine/hot reload) ✅ ·
M4 savegames+migration ✅, transactional reload ✅, author docs ✅,
multi-language proof ⏳ (plan above).

Natural next steps beyond the original roadmap: columnar snapshot iteration
(the standing perf lever), engine-side `bevy_asset` source once real loaders
exist, field-level schema hashes, and the JS guest proof.
