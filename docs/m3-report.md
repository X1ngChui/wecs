# M3 Report: Sandbox, Quarantine & Hot Reload

> Date: 2026-08-14 · Builds on M2 ([m2-report.md](m2-report.md))
> Verdict: **M3 acceptance met** — a hostile mod (infinite loop, unbounded
> allocation, panic, capability violation) is quarantined without affecting
> the engine or other mods, and hot reload completes in ~32 ms with all world
> state preserved.

## 1. What was built

### Time budgets (epoch interruption)

- `Config::epoch_interruption(true)`; a `wecs-epoch` watchdog thread ticks the
  engine epoch at `budget / 4` intervals; every guest call gets a deadline of
  4 ticks, so a runaway call traps within `budget..2*budget` wall-clock
  (default budget 200 ms, configurable via `ModHostConfig::call_budget_ms`).
  `init` gets 100x the per-call budget for load-time work.
- Measured: the infinite-loop mod traps in ~128 ms with a 100 ms budget.

### Memory caps

- `Store::limiter` + `StoreLimitsBuilder::memory_size` per mod (default
  256 MiB, configurable). Denied growth surfaces as a guest allocation
  failure -> abort -> `unreachable` trap. Measured: a 1 MiB/iteration hoarder
  traps in ~40 ms at a 64 MiB cap.

### Capability enforcement

- `[capabilities] filesystem` now gates `read-asset`:
  `none` (default) -> no reads at all; `"own-assets"` -> the mod's own assets
  **plus its direct dependencies'** (the addon reading its base mod's data
  files is the expected pattern). Violations trap with a clear message and
  quarantine the offender.
- Network was already unreachable (no WASI sockets are linked); `network` in
  the manifest remains declarative until a networking API exists.

### Quarantine

- Any failure attributable to a mod — a trap (epoch timeout, memory abort,
  panic, capability violation) or an invalid mutation buffer (write-access
  violation, bad ids/sizes, malformed protocol) — marks the owning mod
  quarantined with a reason. All of its systems are skipped from then on; the
  frame in progress and all other mods continue normally. World state is
  never touched by a failed system run (the mutation buffer is validated
  before any of it is applied... and a trap means no buffer at all).
- `ModHost::quarantined()` exposes `(mod id, reason)` for UI; reasons carry
  the full cause chain (`wasm trap: interrupt`, etc.).
- Recovery: a hot reload re-instantiates everything and clears quarantines.

### Hot reload

- `ModHost::reload()`: drops every wasm instance, re-runs each mod's `init`
  against the *existing* registry (re-registration of a known component/event
  with a matching size returns the existing id — a size change is an error
  requiring restart), rebuilds system run states and replaces the bevy
  schedules wholesale (`Schedules::insert(Schedule::new(label))`), then
  re-instantiates. Because all mod state lives in the World (M1's rule),
  nothing else needs migrating.
- Event cursors restart at "now" (no replay); `changed` baselines restart at
  the current world tick.
- `wecs_host dev`: real-time loop polling wasm mtimes (500 ms) and reloading
  on change.
- Measured: **~32 ms** per reload for three mods (target was sub-second).

## 2. Verification (`wecs_host demo`)

All M2 assertions still pass (cross-mod gameplay model, ordering, events,
fixed timestep), plus:

- benign run: no quarantines ✅
- hot reload mid-run: kill tally identical across the reload, systems keep
  running after, population accounting still holds, < 1 s ✅
- four sandbox cases (fresh host each, chaos mod in modes 1–4):
  chaos quarantined with the right root cause, healthy mods demonstrably keep
  running afterwards ✅

| Chaos mode | Quarantined in | Root cause |
| --- | --- | --- |
| infinite loop | ~128 ms (100 ms budget) | `wasm trap: interrupt` |
| unbounded allocation | ~40 ms (64 MiB cap) | `wasm trap: unreachable` (alloc abort) |
| panic | ~32 ms | `wasm trap: unreachable` |
| asset read w/o capability | ~30 ms | `capability violation: mod chaos may not read assets of example` |

## 3. Benchmark impact

Epoch interruption is not free — the compiler inserts epoch checks into guest
loops. At 10k entities the call phase rose ~30% (e.g. movement 127 -> 164 µs),
totals 253 -> 315 µs worst-system. **Still PASS** against the 500 µs target.

| System | M2 total | M3 total (sandboxed) |
| --- | --- | --- |
| example::movement | 253 µs | 313 µs |
| example::poison | 249 µs | 315 µs |
| regen-addon::regen | 204 µs | 243 µs |

If that tax ever matters, wasmtime's fuel-free alternative is to disable epoch
checks for trusted mods per-store — a policy knob for later.

## 4. Known limitations (recorded)

- A failed `reload()` (e.g. a guest wasm that no longer compiles) currently
  leaves the runtimes dropped; `dev` mode reports it but the session should be
  restarted. A transactional reload (build new runtimes fully before swapping)
  is a straightforward M4 improvement.
- Quarantine is per-mod, permanent until reload; no automatic retry/backoff.
- Startup systems of mods added *after* first launch never run (bevy Startup
  runs once); adding mods at runtime is out of scope for now.
- WASI is linked but capability-empty (no preopens, no sockets); the
  `filesystem` capability currently scopes only `read-asset`.

## 5. M4 scope (next)

Ecosystem: save/load with schema hashes + migration hooks, multi-language
guest proof (C/Zig or JS component), transactional reload, docs & templates
for mod authors.
