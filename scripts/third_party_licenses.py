#!/usr/bin/env python3
"""Generate THIRD_PARTY_LICENSES.md from the ACTUAL build graph.

Uses `cargo tree --workspace` (the dependencies really compiled for this
target — not the whole multi-platform Cargo.lock), resolves each crate's
license from its unpacked registry source or cached .crate tarball, and
writes a grouped attribution file at the repo root. Re-run after any
dependency change:

    python scripts\third_party_licenses.py
"""

from __future__ import annotations

import re
import subprocess
import sys
import tomllib
from collections import defaultdict
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
REGISTRY = Path.home() / ".cargo" / "registry" / "src"
CACHE = Path.home() / ".cargo" / "registry" / "cache" 


def build_graph() -> list[tuple[str, str]]:
    """The crates cargo actually compiles for this workspace/target."""
    out = subprocess.run(
        ["cargo", "tree", "--workspace", "--prefix", "none"],
        cwd=REPO,
        capture_output=True,
        text=True,
        check=True,
    ).stdout
    seen: dict[tuple[str, str], None] = {}
    for line in out.splitlines():
        line = line.strip().replace("(*)", "").strip()
        m = re.match(r"^(\S+) v(\S+)$", line)
        if m:
            seen[(m.group(1), m.group(2))] = None
    return sorted(seen)


def find_manifest(name: str, version: str) -> Path | None:
    """Locate an unpacked crate's Cargo.toml in the registry source cache."""
    if REGISTRY.is_dir():
        # Registry dirs are like index.crates.io-<hash>; match any.
        for idx in REGISTRY.iterdir():
            candidate = idx / f"{name}-{version}" / "Cargo.toml"
            if candidate.is_file():
                return candidate
    return None


def manifest_from_crate(name: str, version: str) -> str | None:
    """Fallback: read Cargo.toml straight out of the cached .crate (tar.gz)."""
    if not CACHE.is_dir():
        return None
    for idx in CACHE.iterdir():
        crate = idx / f"{name}-{version}.crate"
        if not crate.is_file():
            continue
        try:
            import tarfile

            prefix = f"{name}-{version}/"
            with tarfile.open(crate, "r:gz") as tf:
                member = tf.extractfile(f"{prefix}Cargo.toml")
                if member is not None:
                    return member.read().decode("utf-8", errors="replace")
        except Exception:
            return None
    return None


def license_of_manifest_text(text: str) -> str:
    try:
        data = tomllib.loads(text)
    except Exception:
        return "UNKNOWN"
    pkg = data.get("package", data.get("workspace", {}))
    lic = pkg.get("license")
    if isinstance(lic, str) and lic.strip():
        return lic.strip()
    files = pkg.get("license-files")
    if isinstance(files, list) and files:
        return "see license files"
    return "UNKNOWN"


def license_of(manifest: Path) -> str:
    try:
        return license_of_manifest_text(manifest.read_text(encoding="utf-8", errors="replace"))
    except Exception:
        return "UNKNOWN"


def main() -> int:
    packages = build_graph()

    by_license: dict[str, list[str]] = defaultdict(list)
    unknown: list[str] = []
    for (name, version) in packages:
        manifest = find_manifest(name, version)
        if manifest is not None:
            lic = license_of(manifest)
        else:
            text = manifest_from_crate(name, version)
            lic = license_of_manifest_text(text) if text is not None else "UNKNOWN (source not cached locally)"
        by_license[lic].append(f"{name} {version}")
        if lic.startswith("UNKNOWN"):
            unknown.append(name)

    lines: list[str] = []
    lines.append("# Third-Party Licenses")
    lines.append("")
    lines.append(
        "NGTM is an MIT-licensed clean-room build. This file attributes every "
        "dependency compiled into the Windows binary (`cargo tree --workspace`: the "
        "real build graph, not the multi-platform lockfile)."
    )
    lines.append("")
    lines.append(
        "Regenerate with `python scripts\\third_party_licenses.py` after dependency changes."
    )
    lines.append("")
    total = sum(len(v) for v in by_license.values())
    lines.append(f"{total} crates across {len(by_license)} license groups.")
    lines.append("")
    for lic in sorted(by_license):
        crates = by_license[lic]
        lines.append(f"## {lic} ({len(crates)})")
        lines.append("")
        for c in crates:
            lines.append(f"- {c}")
        lines.append("")
    out = REPO / "THIRD_PARTY_LICENSES.md"
    out.write_text("\n".join(lines), encoding="utf-8")
    print(f"wrote {out} ({total} crates)")
    if unknown:
        print(f"note: {len(unknown)} crate(s) without cached source — marked UNKNOWN")
    return 0


if __name__ == "__main__":
    sys.exit(main())
