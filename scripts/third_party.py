#!/usr/bin/env python3
"""Third-party notices for the shipped binaries (pal, pal-settings).

Takes the normal (non-dev, non-build) dependency graph of the given workspace packages for
one target from `cargo tree` (which applies the feature resolver; `cargo metadata`'s resolve
graph over-approximates optional dependencies), licence data and sources from
`cargo metadata`, then writes:

  <out>/THIRD-PARTY.md            one row per crate: name, version, licence, source
  <out>/THIRD-PARTY-LICENSES.txt  every LICENSE*/COPYING*/NOTICE* file those crates ship

and fails when a crate's licence is not on the allow-list (GPL/AGPL/unknown would make the
MIT `pal` undistributable; ADR 0002). Offline: needs the crates already fetched.

Usage: scripts/third_party.py <out-dir> [package ...]   (default packages: pal pal-settings)
"""

import json
import os
import re
import subprocess
import sys

TARGET = "x86_64-unknown-linux-gnu"
# SPDX identifiers compatible with shipping an MIT application that links them.
ALLOWED = {
    "MIT", "MIT-0", "Apache-2.0", "Apache-2.0 WITH LLVM-exception", "BSD-2-Clause",
    "BSD-3-Clause", "ISC", "Zlib", "0BSD", "Unlicense", "CC0-1.0", "BSL-1.0", "MPL-2.0",
    "Unicode-3.0", "Unicode-DFS-2016", "CDLA-Permissive-2.0", "OFL-1.1", "LicenseRef-UFL-1.0",
    "NCSA", "bzip2-1.0.6", "Ubuntu-font-1.0",
}
# Git crates that do not declare `license` in their manifest: SPDX id taken from the
# licence file at the root of their repository (checked by hand at the pinned revisions).
OVERRIDES = {
    # pop-os/libcosmic: LICENSE = Mozilla Public License 2.0.
    "libcosmic": "MPL-2.0", "cosmic-config": "MPL-2.0", "cosmic-config-derive": "MPL-2.0",
    "cosmic-theme": "MPL-2.0", "iced_accessibility": "MPL-2.0", "cosmic-launch": "MPL-2.0",
    # pop-os/window_clipboard: LICENSE = MIT (workspace `license = "MIT"`).
    "dnd": "MIT", "mime": "MIT",
    # crates.io `apply` 0.3.0: License.md is the Unlicense.
    "apply": "Unlicense",
}
TREE_LINE = re.compile(r"^(\S+) v(\S+)")
LICENSE_FILE = re.compile(r"^(LICEN[CS]E|COPYING|NOTICE|UNLICENSE)", re.IGNORECASE)


def terms(expr):
    """SPDX terms of an expression (keeps `X WITH Y` together)."""
    expr = expr.replace("/", " OR ")
    expr = re.sub(r"[()]", " ", expr)
    parts = re.split(r"\s+(?:OR|AND)\s+", expr.strip())
    return [p.strip() for p in parts if p.strip()]


def acceptable(expr):
    """At least one OR-branch made only of allowed terms (coarse but conservative)."""
    for branch in re.split(r"\s+OR\s+|/", expr.replace("(", " ").replace(")", " ")):
        ids = [t.strip() for t in re.split(r"\s+AND\s+", branch) if t.strip()]
        if ids and all(i in ALLOWED for i in ids):
            return True
    return False


def license_files(pkg):
    """Licence files of a crate; git crates without their own fall back to the repo root."""
    d = os.path.dirname(pkg["manifest_path"])
    while True:
        try:
            names = sorted(n for n in os.listdir(d) if LICENSE_FILE.match(n))
        except OSError:
            names = []
        files = [os.path.join(d, n) for n in names if os.path.isfile(os.path.join(d, n))]
        if files:
            return files
        parent = os.path.dirname(d)
        # Only climb inside git checkouts (registry crates are self-contained).
        if "/git/checkouts/" not in d or parent == d or os.path.exists(os.path.join(d, ".git")):
            return []
        d = parent


def main():
    if len(sys.argv) < 2:
        print(__doc__, file=sys.stderr)
        return 2
    out = sys.argv[1]
    roots = sys.argv[2:] or ["pal", "pal-settings"]
    cargo = os.environ.get("CARGO", "cargo")
    meta = json.loads(subprocess.check_output(
        [cargo, "metadata", "--format-version", "1", "--locked", "--offline",
         "--filter-platform", TARGET]))
    members = {pid for pid in meta["workspace_members"]}
    by_nv = {}
    for p in meta["packages"]:
        if p["id"] not in members:
            by_nv.setdefault((p["name"], p["version"]), p)
    member_names = {p["name"] for p in meta["packages"] if p["id"] in members}

    tree = subprocess.check_output(
        [cargo, "tree", "--offline", "--locked", "-e", "normal", "--target", TARGET,
         "--prefix", "none", "-f", "{p}"] + [a for r in roots for a in ("-p", r)], text=True)
    wanted = set()
    for line in tree.splitlines():
        m = TREE_LINE.match(line.strip())
        if m and m.group(1) not in member_names:
            wanted.add((m.group(1), m.group(2)))
    missing = [nv for nv in wanted if nv not in by_nv]
    if missing:
        print(f"not in cargo metadata: {sorted(missing)}", file=sys.stderr)
        return 1
    third = sorted((by_nv[nv] for nv in wanted), key=lambda p: (p["name"], p["version"]))
    bad = []
    os.makedirs(out, exist_ok=True)
    with open(os.path.join(out, "THIRD-PARTY.md"), "w") as md:
        md.write("# Third-party software in Pando Pal\n\n")
        md.write(f"Rust crates linked into `{'`, `'.join(roots)}` ({TARGET}), generated by "
                 "`scripts/third_party.py` from `Cargo.lock`. Full licence texts: "
                 "`THIRD-PARTY-LICENSES.txt`.\n\n")
        md.write("The voice workers `pando-stt` / `pando-tts` are NOT part of Pando Pal: they "
                 "come from the separate `pando-assistant` package and run as separate "
                 "processes.\n\n")
        md.write("| Crate | Version | Licence | Source |\n|---|---|---|---|\n")
        for p in third:
            lic = p.get("license") or OVERRIDES.get(p["name"])
            shown = lic or ("file: " + p["license_file"] if p.get("license_file") else "UNKNOWN")
            src = p.get("repository") or (p.get("source") or "").split("?")[0].split("#")[0]
            md.write(f"| {p['name']} | {p['version']} | {shown} | {src} |\n")
            if not lic or not acceptable(lic):
                bad.append((p["name"], p["version"], shown))
    with open(os.path.join(out, "THIRD-PARTY-LICENSES.txt"), "w") as txt:
        for p in third:
            files = license_files(p)
            txt.write("=" * 78 + "\n")
            lic = p.get("license") or OVERRIDES.get(p["name"]) or "see files"
            txt.write(f"{p['name']} {p['version']} ({lic})\n")
            txt.write("=" * 78 + "\n\n")
            if not files:
                txt.write(f"No licence file shipped by the crate; licence: "
                          f"{p.get('license') or 'unknown'}.\n\n")
            for f in files:
                with open(f, encoding="utf-8", errors="replace") as fh:
                    txt.write(f"--- {os.path.basename(f)} ---\n{fh.read().rstrip()}\n\n")
    print(f"{len(third)} third-party crates -> {out}")
    if bad:
        print("licences not on the allow-list (review before shipping):", file=sys.stderr)
        for b in bad:
            print(f"  {b[0]} {b[1]}: {b[2]}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
