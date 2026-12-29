#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Assemble le banc et compile les cibles, avec et sans vérification de la mémoire.

construire.py --drivers D --noyau N --sdk S BANC
Résultat : BANC/programmes/nu/*, BANC/programmes/asan/* et BANC/programmes/rejouer.
"""
import argparse, os, pathlib, platform, shutil, subprocess, sys
p = argparse.ArgumentParser()
for o in ("drivers", "noyau", "sdk"):
    p.add_argument("--" + o, required=True)
p.add_argument("banc", type=pathlib.Path)
a = p.parse_args()
ici = pathlib.Path(__file__).resolve().parent
subprocess.run([sys.executable, ici / "preparer.py", "--drivers", a.drivers, "--noyau", a.noyau, "--sdk", a.sdk, a.banc], check=True)
NIGHTLY = "+nightly-2026-12-18"
TRIPLET = {"Darwin": "aarch64-apple-darwin", "Linux": "x86_64-unknown-linux-gnu"}[platform.system()]
CIBLES = ["pilote", "controleur", "noyau", "descripteurs", "stockage"]
COUV = ["-Cpasses=sancov-module"] + [f"-Cllvm-args=-sanitizer-coverage-{x}" for x in ("level=3", "inline-8bit-counters", "pc-table")] + ["--cfg", "fuzzing"]
sorties = a.banc.resolve() / "programmes"

def cargo(dossier, drapeaux, *args):
    env = {**os.environ, "RUSTFLAGS": " ".join(drapeaux)}
    subprocess.run(["cargo", NIGHTLY, "build", "--release", "--target", TRIPLET, "--target-dir", str(a.banc.resolve() / "cible" / dossier), *args], cwd=a.banc, env=env, check=True)
    return a.banc.resolve() / "cible" / dossier / TRIPLET / "release"

def garder(src, dst):
    # Un programme en marche n'est jamais réécrit en place.
    dst.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(src, str(dst) + ".neuf")
    os.replace(str(dst) + ".neuf", dst)

garder(cargo("simple", [], "--bin", "rejouer") / "rejouer", sorties / "rejouer")
for nom, plus in (("nu", []), ("asan", ["-Zsanitizer=address"])):
    d = cargo(nom, COUV + plus, "--features", "fuzz", *[x for c in CIBLES for x in ("--bin", c)])
    for c in CIBLES:
        garder(d / c, sorties / nom / c)
print("programmes :", sorties)
