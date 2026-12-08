#!/usr/bin/env python3
"""Prints the signals that differ between fingerprint reports, baseline first.

Usage: python3 bench/fingerprint/compare.py BASELINE.json OTHER.json [OTHER.json ...]
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

# Always differ between two runs: the address the page was served from.
IGNORE = {"header.host", "header.referer"}


def differences(reports: list[dict]) -> tuple[dict[str, list[str]], int]:
    """The signals whose values aren't the same in every report (key -> one value per report), and how many are."""
    keys = sorted(set().union(*reports))
    diff, same = {}, 0
    for key in keys:
        if key in IGNORE:
            continue
        values = [str(r.get(key, "—")) for r in reports]
        if len(set(values)) == 1:
            same += 1
        else:
            diff[key] = values
    return diff, same


def show(names: list[str], diff: dict[str, list[str]], same: int) -> None:
    for key, values in diff.items():
        print(f"## {key}")
        for name, value in zip(names, values):
            print(f"  {name:>16}: {value}")
    print(f"\n{same} signals identical across all reports")


if __name__ == "__main__":
    paths = [Path(p) for p in sys.argv[1:]]
    diff, same = differences([json.loads(p.read_text()) for p in paths])
    show([p.stem for p in paths], diff, same)
