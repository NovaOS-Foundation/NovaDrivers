#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Écrit N entrées de départ dans un dossier : surtout honnêtes, pour atteindre d'emblée les
parties profondes. Usage : graines.py DOSSIER [N]"""
import pathlib, random, sys
d = pathlib.Path(sys.argv[1])
d.mkdir(parents=True, exist_ok=True)
r = random.Random(1)
for i in range(int(sys.argv[2]) if len(sys.argv) > 2 else 300):
    sage = r.random()
    n = r.randrange(20, 700)
    b = bytes(r.randrange(200) if k % 2 == 0 and r.random() < sage else r.randrange(256) for k in range(n))
    (d / f"graine-{i:04}").write_bytes(b)
