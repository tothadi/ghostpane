#!/usr/bin/env python3
"""Prints the signals that differ between fingerprint reports, baseline first.

Usage: python3 bench/fingerprint/compare.py BASELINE.json OTHER.json [OTHER.json ...]
"""

import json
import sys
from pathlib import Path

paths = [Path(p) for p in sys.argv[1:]]
reports = [json.loads(p.read_text()) for p in paths]
names = [p.stem for p in paths]
keys = sorted(set().union(*reports))
ignore = {"header.host", "header.referer"}

same = 0
for key in keys:
    if key in ignore:
        continue
    values = [str(r.get(key, "—")) for r in reports]
    if len(set(values)) == 1:
        same += 1
        continue
    print(f"## {key}")
    for name, value in zip(names, values):
        print(f"  {name:>16}: {value}")
print(f"\n{same} signals identical across all reports")
