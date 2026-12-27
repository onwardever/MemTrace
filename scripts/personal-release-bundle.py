#!/usr/bin/env python3
"""Collect, name and checksum MemTrace Personal release artifacts (cross-platform stdlib only).

Two modes:
  1. Per-build collection (called inside each CI matrix runner):
     python scripts/personal-release-bundle.py --mode pack --bin <path-to-binary> \
       --plat <windows|macos|linux> --arch <x64|arm64> [--bundle-dir <tauri-bundle-dir>] \
       [--version 0.1.0] [--out-dir dist-personal-release] [--smoke]
  2. Aggregated checksum across downloaded matrix artifacts (called on release job):
     python scripts/personal-release-bundle.py --mode sum --in-dir dist-all --out-dir release-files

Tauri bundles are renamed to space-free canonical ASCII names (GitHub Releases rewrites spaces and
certain punctuation to '.', which would break `sha256sum -c SHA256SUMS.txt` on downloaded files).
sum mode only aggregates files whose names start with `memtrace-personal` so smoke screenshots/logs
never leak into release assets. With --no-cli, pack mode only packages Tauri bundles (running CLI
smoke on --bin if --smoke is set) so portable CLIs from portable-cli and tauri-desktop jobs never
collide on identical filenames.

Writes standard `<sha256-hex>  <filename>` lines to SHA256SUMS.txt and re-verifies every entry
before exiting 0.
"""
from __future__ import annotations

import argparse
import hashlib
import re
import shutil
import subprocess
import sys
from pathlib import Path

BUNDLE_SPECS = {
    "windows": (("nsis",), (".exe",)),
    "macos": (("dmg",), (".dmg",)),
    "linux": (("deb", "appimage"), (".deb", ".appimage")),
}


def canonical_bundle_name(src_name: str, ver: str, plat: str, arch: str) -> str:
    low = src_name.lower()
    stem = f"memtrace-personal-desktop-{ver}-{plat}-{arch}"
    if low.endswith(".exe"):
        return f"{stem}-setup.exe"
    if low.endswith(".msi"):
        return f"{stem}.msi"
    if low.endswith(".dmg"):
        return f"{stem}.dmg"
    if low.endswith(".appimage"):
        return f"{stem}.AppImage"
    if low.endswith(".deb"):
        return f"{stem}.deb"
    safe = re.sub(r"[^A-Za-z0-9._-]", "-", src_name)
    return f"{stem}-{safe}"


def sha256_file(p: Path) -> str:
    h = hashlib.sha256()
    with p.open("rb") as f:
        for chunk in iter(lambda: f.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def write_and_verify_sums(directory: Path) -> list[str]:
    sums_path = directory / "SHA256SUMS.txt"
    files = sorted(p for p in directory.iterdir() if p.is_file() and p.name != "SHA256SUMS.txt")
    if not files:
        raise SystemExit(f"no release files found in {directory}")
    lines: list[str] = []
    for p in files:
        lines.append(f"{sha256_file(p)}  {p.name}")
    sums_path.write_text("\n".join(lines) + "\n", encoding="utf-8", newline="\n")

    # Independent re-verification of every entry.
    for line in sums_path.read_text(encoding="utf-8").splitlines():
        expected, name = line.split("  ", 1)
        target = directory / name
        if not target.is_file() or sha256_file(target) != expected:
            raise SystemExit(f"SHA256SUMS verification failed for {name}")
    return lines


def default_version(repo_root: Path) -> str:
    for ct in (repo_root / "crates" / "memtrace-personal" / "Cargo.toml", repo_root / "Cargo.toml"):
        if not ct.is_file():
            continue
        for line in ct.read_text(encoding="utf-8").splitlines():
            s = line.strip()
            if s.startswith("version ="):
                return s.split('"')[1]
    raise SystemExit("cannot determine default version from Cargo.toml; pass --version explicitly")


def main() -> int:
    if hasattr(sys.stdout, "reconfigure"):
        sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    here = Path(__file__).resolve().parent
    repo_root = here.parent
    ap = argparse.ArgumentParser()
    ap.add_argument("--mode", choices=["pack", "sum"], default="pack")
    ap.add_argument("--bin", default=None)
    ap.add_argument("--plat", choices=["windows", "macos", "linux"], default=None)
    ap.add_argument("--arch", choices=["x64", "arm64"], default=None)
    ap.add_argument("--bundle-dir", default=None)
    ap.add_argument("--version", default=None)
    ap.add_argument("--out-dir", default="dist-personal-release")
    ap.add_argument("--in-dir", default="dist-all")
    ap.add_argument("--smoke", action="store_true")
    ap.add_argument("--no-cli", action="store_true", help="pack mode: collect only Tauri bundles (still smoke-test --bin if --smoke)")
    args = ap.parse_args()

    out_dir = Path(args.out_dir).resolve()

    if args.mode == "pack":
        if not args.bin or not args.plat or not args.arch:
            raise SystemExit("--bin, --plat and --arch are required for pack mode")
        src_bin = Path(args.bin).resolve()
        if not src_bin.is_file():
            raise SystemExit(f"binary not found: {src_bin}")
        ver = args.version or default_version(repo_root)
        out_dir.mkdir(parents=True, exist_ok=True)

        smoke_target = src_bin
        dest_name = f"memtrace-personal-{ver}-{args.plat}-{args.arch}{'.exe' if args.plat == 'windows' else '.tar.gz'}"
        if not args.no_cli:
            if args.plat == "windows":
                dest_name = f"memtrace-personal-{ver}-{args.plat}-{args.arch}.exe"
                dest = out_dir / dest_name
                shutil.copy2(src_bin, dest)
            else:
                import tarfile
                dest_name = f"memtrace-personal-{ver}-{args.plat}-{args.arch}.tar.gz"
                dest = out_dir / dest_name
                with tarfile.open(dest, "w:gz") as tf:
                    info = tarfile.TarInfo("memtrace-personal")
                    info.size = src_bin.stat().st_size
                    info.mode = 0o755
                    info.mtime = 0
                    with src_bin.open("rb") as fh:
                        tf.addfile(info, fh)
                src_bin.chmod(0o755)
            smoke_target = src_bin

        if args.bundle_dir:
            bdir = Path(args.bundle_dir)
            if bdir.is_dir():
                subdirs, exts = BUNDLE_SPECS[args.plat]
                search_dirs = [bdir] + [bdir / sub for sub in subdirs if (bdir / sub).is_dir()]
                candidates: set[Path] = set()
                for d in search_dirs:
                    for p in d.iterdir():
                        if p.is_file():
                            candidates.add(p)
                seen_bundle_names: dict[str, Path] = {}
                for cand in sorted(candidates):
                    norm = str(cand).replace(chr(92), "/")
                    if ".app/" in norm:
                        continue
                    low = cand.name.lower()
                    if "/tools/" in norm or low.startswith("linuxdeploy") or low.startswith("apprun"):
                        continue
                    keep = any(low.endswith(e) for e in exts)
                    if not keep:
                        continue
                    target_name = canonical_bundle_name(cand.name, ver, args.plat, args.arch)
                    if not args.no_cli and target_name == dest_name:
                        continue
                    if not args.no_cli and args.plat != "windows" and target_name.endswith((".exe",)) and target_name == f"memtrace-personal-{ver}-{args.plat}-{args.arch}.exe":
                        continue
                    if target_name in seen_bundle_names:
                        prev = seen_bundle_names[target_name]
                        if sha256_file(prev) == sha256_file(cand):
                            continue
                        raise SystemExit(f"refusing to map two distinct bundle files to same canonical name {target_name}: {prev} and {cand}")
                    seen_bundle_names[target_name] = cand
                    target = out_dir / target_name
                    shutil.copy2(cand, target)
                    if args.plat != "windows" and not target_name.endswith((".dmg", ".deb")):
                        target.chmod(0o755)

        if args.smoke:
            smoke_script = here / "personal-stdio-smoke.py"
            cmd = [sys.executable, str(smoke_script), "--bin", str(smoke_target)]
            subprocess.run(cmd, check=True, timeout=180)

        sums = write_and_verify_sums(out_dir)
        print(f"[bundle] wrote {len(sums)} artifacts and verified SHA256SUMS.txt in {out_dir}")
        for line in sums:
            print(" ", line)
        return 0

    # sum mode: gather unique-named files from nested downloaded artifact dirs.
    in_dir = Path(args.in_dir).resolve()
    out_dir.mkdir(parents=True, exist_ok=True)
    seen: dict[str, str] = {}
    for p in sorted(in_dir.rglob("*")):
        if not p.is_file() or p.name == "SHA256SUMS.txt":
            continue
        if not p.name.startswith("memtrace-personal"):
            print(f"[bundle] skipping non-release companion file in sum mode: {p.name}")
            continue
        h = sha256_file(p)
        if p.name in seen:
            if seen[p.name] != h:
                raise SystemExit(f"conflicting distinct files named {p.name} in {in_dir}")
            continue
        dest = out_dir / p.name
        shutil.copy2(p, dest)
        seen[p.name] = h

    sums = write_and_verify_sums(out_dir)
    print(f"[bundle] aggregated {len(sums)} unique artifacts in {out_dir} with verified SHA256SUMS.txt")
    return 0


if __name__ == "__main__":
    sys.exit(main())
