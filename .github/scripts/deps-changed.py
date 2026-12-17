#!/usr/bin/env python3
"""Did the Rust cache's inputs change between BASE and HEAD? Prints what changed and exits 0 if they did, 1 if not.

CI rebuilds development's Rust caches (which new branches start from) only when a push changes them.
Swatinem/rust-cache keys its cache on Cargo.lock and the Cargo.toml files, but leaves the workspace's own crate
versions out: a release's version bump keeps the key (0.3.0 and 0.4.0 restored the same one), so a rebuild for it
saves nothing. This compares the two files with those versions left out too: the `version` of every Cargo.lock
package without a `source` (the workspace's own), and the `version = ...` lines at the start of a line in the
Cargo.toml files (`[package]` and `[workspace.package]`; dependency versions sit inside their own lines). When the
two can't be compared, the answer is "changed", so a cache isn't left stale by mistake.

Usage: python3 .github/scripts/deps-changed.py BASE
"""

from __future__ import annotations

import re
import subprocess
import sys

OWN_VERSION = re.compile(r"^version\s*=.*$", re.MULTILINE)


def git(*args: str) -> str | None:
    result = subprocess.run(["git", *args], capture_output=True, text=True)
    return result.stdout if result.returncode == 0 else None


def lock(rev: str) -> list[str] | None:
    """Cargo.lock's packages, the workspace's own without their version."""
    text = git("show", f"{rev}:Cargo.lock")
    if text is None:
        return None
    packages = []
    for package in text.split("[[package]]")[1:]:
        if "\nsource = " not in package:
            package = OWN_VERSION.sub("", package)
        packages.append(package.strip())
    return packages


def manifests(rev: str) -> dict[str, str] | None:
    """Every Cargo.toml by path, without its own version lines."""
    listing = git("ls-tree", "-r", "--name-only", rev)
    if listing is None:
        return None
    out = {}
    for path in listing.splitlines():
        if path == "Cargo.toml" or path.endswith("/Cargo.toml"):
            text = git("show", f"{rev}:{path}")
            if text is None:
                return None
            out[path] = OWN_VERSION.sub("", text)
    return out


def main() -> int:
    base = sys.argv[1]
    before, after = (lock(base), manifests(base)), (lock("HEAD"), manifests("HEAD"))
    if None in before or None in after:
        print(f"cannot compare with {base}: counted as changed")
        return 0
    changed = []
    if before[0] != after[0]:
        changed.append("Cargo.lock")
    changed += sorted(p for p in set(before[1]) | set(after[1]) if before[1].get(p) != after[1].get(p))
    if changed:
        print("the Rust cache's inputs changed: " + ", ".join(changed))
        return 0
    print("the Rust cache's inputs are unchanged (the workspace's own versions aside)")
    return 1


if __name__ == "__main__":
    sys.exit(main())
