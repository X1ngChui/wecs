#!/usr/bin/env python3
"""Build the distributable WECS Pac-Man mod pack.

Assembles a self-contained folder (game binary + every mod's manifest, wasm
component, and assets) and zips it. Mod manifests are rewritten so the wasm
path points at the file sitting next to them instead of a cargo target dir.

Usage (from the repo root):
    python scripts/package.py [--skip-build]
"""

import argparse
import re
import shutil
import subprocess
import sys
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DIST_NAME = "wecs-pacman-modpack"
VERSION = "0.2.0"

# Mod directory name -> wasm artifact name (crate name).
MODS = {
    "pacman": "pacman",
    "pacman_autopilot": "pacman_autopilot",
    "pacman_bonus": "pacman_bonus",
    "pacman_bricks": "pacman_bricks",
    "pacman_fever": "pacman_fever",
    "pacman_portals": "pacman_portals",
    "pacman_shadow": "pacman_shadow",
    "pacman_trail": "pacman_trail",
}

# What a fresh install plays like: the full experience minus the two
# "spectator" toggles (autopilot demo, extra-ghost hard mode).
DEFAULT_LOADOUT = """\
pacman=1
pacman-autopilot=0
pacman-bonus=1
pacman-bricks=1
pacman-fever=1
pacman-portals=1
pacman-shadow=0
pacman-trail=1
"""

README = """\
# WECS Pac-Man Mod Pack

A complete Pac-Man built on the WECS engine, where **every piece of gameplay
is a WASM mod** -- including the base game itself. The maze is **procedurally
generated**: every run, restart, and level is a fresh layout, validated to be
fully clearable before it is used. Toggle mods off and on in the in-game
menu to recombine the experience.

## Run

Windows: double-click `wecs-pacman.bat` (or run `wecs_game.exe game`).

## Controls

| Key | Action |
| --- | --- |
| Arrows / WASD | steer |
| Space / Enter | start the round; while playing (with Bricks): drop a wall behind you |
| P / Esc | pause |
| R | restart the run (rerolls the maze) |
| M | open the **mod loadout menu** (pauses the game) |

Rounds never start on their own -- the game waits for Space, exactly as the
screen says.

## The mods

| Mod | What it adds |
| --- | --- |
| **Pac-Man** | the base game: generated maze, pellets, four ghosts (BFS AI), lives, levels |
| **Bonus Fruit** | a cherry appears after enough pellets: 300 points, blinks before expiring; fruit counter |
| **Bricks** | pick up bricks around the maze (counter bottom right); Space drops a timed wall behind you that blocks everyone |
| **Fever Chain** | chain pellets without pausing: 12+ ignites a fever -- faster Pac-Man, rainbow skin, +20/pellet |
| **Portals** | two linked pads teleport Pac-Man across the maze; ghosts can't follow |
| **Shadow Ghosts** | an extra ghost, driven by the base game's own AI (hard mode) |
| **Neon Trail** | a fading rainbow wake behind Pac-Man (pure eye candy) |
| **Autopilot** | an AI that plays for you -- flip it on to watch a demo of whatever mod combo you picked |

The loadout menu validates your selection: a combination with missing
dependencies is refused with a popup -- nothing is silently changed.

Every mod is an isolated WASM component talking to the engine over a typed
snapshot/mutation protocol. Positions are never hardcoded: mods derive
geometry (portal pads, the fruit spot, brick locations) from the same maze
seed the base game publishes. Delete any mod folder (except `pacman`) and
the rest keep working.

## Tinkering

Mods read their tuning from plain text files in `game/<mod>/assets/data/` --
cherry timing and points, shadow-ghost count. Edit and restart.
"""

RUN_BAT = "@echo off\r\nstart \"\" \"%~dp0wecs_game.exe\" game\r\n"


def run(cmd: list[str], cwd: Path) -> None:
    print("  $", " ".join(cmd), f"[{cwd.relative_to(ROOT) if cwd != ROOT else '.'}]")
    subprocess.run(cmd, cwd=cwd, check=True)


def build(skip: bool) -> None:
    if skip:
        return
    for mod in MODS:
        run(["cargo", "build", "--release", "--target", "wasm32-wasip2"], ROOT / "game" / mod)
    run(["cargo", "build", "--release", "-p", "wecs_engine"], ROOT)


def assemble() -> Path:
    out = ROOT / "dist" / DIST_NAME
    if out.exists():
        shutil.rmtree(out)
    (out / "game").mkdir(parents=True)

    exe = ROOT / "target" / "release" / "wecs_game.exe"
    if not exe.exists():
        sys.exit("wecs_game.exe not built — run without --skip-build")
    shutil.copy2(exe, out / "wecs_game.exe")
    (out / "wecs-pacman.bat").write_text(RUN_BAT, newline="")
    (out / "README.md").write_text(README, encoding="utf8")
    (out / "game" / "loadout.txt").write_text(DEFAULT_LOADOUT, encoding="utf8")

    for mod, crate in MODS.items():
        src = ROOT / "game" / mod
        dst = out / "game" / mod
        dst.mkdir()

        wasm = src / "target" / "wasm32-wasip2" / "release" / f"{crate}.wasm"
        if not wasm.exists():
            sys.exit(f"{wasm} missing — build first")
        shutil.copy2(wasm, dst / f"{crate}.wasm")

        manifest = (src / "mod.toml").read_text(encoding="utf8")
        manifest, n = re.subn(
            r'^wasm\s*=\s*".*"$', f'wasm = "{crate}.wasm"', manifest, flags=re.M
        )
        if n != 1:
            sys.exit(f"could not rewrite wasm path in {src / 'mod.toml'}")
        (dst / "mod.toml").write_text(manifest, encoding="utf8")

        assets = src / "assets"
        if assets.is_dir():
            shutil.copytree(assets, dst / "assets")
    return out


def zip_up(folder: Path) -> Path:
    zip_path = folder.parent / f"{DIST_NAME}-v{VERSION}.zip"
    if zip_path.exists():
        zip_path.unlink()
    with zipfile.ZipFile(zip_path, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as z:
        for f in sorted(folder.rglob("*")):
            if f.is_file():
                z.write(f, f.relative_to(folder.parent))
    return zip_path


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--skip-build", action="store_true", help="package existing artifacts")
    args = ap.parse_args()

    build(args.skip_build)
    folder = assemble()
    zip_path = zip_up(folder)
    size = zip_path.stat().st_size / (1024 * 1024)
    print(f"\npacked {zip_path.relative_to(ROOT)}  ({size:.1f} MiB)")


if __name__ == "__main__":
    main()
