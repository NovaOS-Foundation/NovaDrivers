#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Inventory observations separately from literal references (which may be conditional)."""
import argparse
import json
import os
from pathlib import Path
import re
import sys
import tomllib

sys.path.insert(0, str(Path(__file__).resolve().parent))
import assemble as a


def graph(root, models, reference, report, host, manager):
    inventory = json.loads((a.META / "inventory.json").read_bytes())
    inputs = a.inputs_tree(root)
    sdk, kernel = (json.loads((root / ("components/nova" + n + ".lock.json")).read_bytes())["files"]
                   for n in ("sdk", "kernel"))
    rows = {n: dict(role=r["role"], observed=[], readers=[]) for n, r in inventory.items()}
    dependencies = {}
    literal = set()

    def owner(n):
        if n in sdk:
            return "NovaSDK"
        if n in kernel:
            return "NovaKernel"
        if n in inventory:
            return "NovaDrivers"
        if n.startswith("novaFS/"):
            return "NovaFS"
        return "NovaOS"

    def note(n):
        if n not in inputs:
            raise ValueError(n)
        if n not in rows:
            dependencies[n] = dict(owner=owner(n), sha256=inputs[n][1])

    def observed(product, names):
        for n in names:
            if n in rows:
                rows[n]["observed"].append(product)

    for target, row in report["ordinary"]["targets"].items():
        observed(target + "/novaos.d", row["inputs"])
    for target, products in report["witness"].items():
        for product, row in products.items():
            observed(target + "/" + product, row["inputs"])
            for name in row["inputs"]:
                note(name)
    observed("x86_64-unknown-uefi/standard.d", report["efi"]["inputs"])
    for product, names in host.items():
        observed("dep-info-only/" + product, names)
        for name in names:
            note(name)
    for target, row in manager.items():
        for product, info in row["products"].items():
            observed(target + "/4D/" + product, info["inputs"])
            for name in info["inputs"]:
                note(name)
    cargo = {}
    crates = dict(catalogue="libs/catalogue-pilotes", manager="libs/gestionnaire-pilotes",
                  e2400="tests/killer_e2400")
    for n in report["host_test_binaries"]:
        _, label, *_ = n.split("/")
        manifest = root / "novaOS" / crates[label]
        rel = Path(n).with_suffix(".d")
        data = (models / rel).read_bytes()
        if data != (reference / rel).read_bytes():
            raise ValueError(str(rel))
        names = sorted({Path(os.path.normpath(manifest / w)).relative_to(root).as_posix()
                        for w in data.decode().splitlines()[0].split()[1:]})
        cargo[n] = names
        observed(n, names)
        for name in names:
            note(name)
    for isa, row in report["models"]["targets"].items():
        for n in row["sha256"]:
            if "/release/libnovaos_" not in n:
                continue
            rel = (Path(isa) / n).with_suffix(".d")
            data = (models / rel).read_bytes()
            if data != (reference / rel).read_bytes():
                raise ValueError(str(rel))
            names = set()
            for word in data.decode().splitlines()[0].split()[1:]:
                path = Path(os.path.normpath(word))
                if path.is_relative_to(root):
                    names.add(path.relative_to(root).as_posix())
            cargo[isa + "/" + n] = sorted(names)
            observed(isa + "/" + n, names)
            for name in names:
                note(name)

    def edge(reader, name, line, kind):
        if name not in inputs or not (name in rows or reader in rows):
            return
        note(reader)
        note(name)
        literal.add((reader, name, line, kind))

    for n in sorted(inputs):
        if not n.startswith("novaOS/") or not n.endswith((".rs", "/Cargo.toml")):
            continue
        path = root / n
        text = path.read_text()
        if n.endswith("/Cargo.toml"):
            def visit(table):
                if not isinstance(table, dict):
                    return
                if isinstance(table.get("path"), str):
                    p = path.parent / table["path"]
                    if p.is_dir():
                        p = p / "Cargo.toml"
                    edge(n, p.resolve().relative_to(root).as_posix(), None, "Cargo path")
                for child in table.values():
                    visit(child)
            visit(tomllib.loads(text))
            continue
        for line, text_line in enumerate(text.splitlines(), 1):
            for value in re.findall(r'(?:\bpath\s*=\s*|include(?:_str|_bytes)?!\(\s*)"([^"]+)"', text_line):
                p = (path.parent / value).resolve()
                if p.is_relative_to(root):
                    edge(n, p.relative_to(root).as_posix(), line, "Rust literal")
            match = re.match(r"\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+(\w+)\s*;", text_line)
            if match:
                for p in (path.parent / (match[1] + ".rs"), path.with_suffix("") / (match[1] + ".rs"),
                          path.parent / match[1] / "mod.rs"):
                    if p.is_file():
                        edge(n, p.relative_to(root).as_posix(), line, "module candidate")
    for reader, name, line, kind in sorted(literal):
        if name in rows:
            rows[name]["readers"].append(dict(reader=reader, line=line, kind=kind))
    for row in rows.values():
        row["observed"].sort()
    for name in ("novaOS/user/novaauth/service/paquet_lab.py", "novaOS/user/novaauth/Cargo.toml",
                 "novaOS/user/novaauth/Cargo.lock", "novaOS/user/heap.rs", "novaOS/kernel/build.rs",
                 "novaOS/boot/diagnostic-5w/Cargo.lock", "novaOS/user/demo.ld", "novaOS/user/novafs/service.ld",
                 "novaOS/tests/ethernet_v1/lib.rs", "novaOS/docs/gestionnaire-pilotes/cycle-et-ipc.md"):
        note(name)
    return dict(files=rows, external=dependencies, cargo_project_inputs=cargo,
                literal_candidates=[dict(reader=r, path=p, line=l, kind=k) for r, p, l, k in sorted(literal)])


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    for name in ("assembly", "models", "reference", "report", "host", "manager"):
        cli.add_argument(name, type=Path)
    opt = cli.parse_args()
    print(json.dumps(graph(opt.assembly.resolve(), opt.models, opt.reference, json.loads(opt.report.read_bytes()),
                           json.loads(opt.host.read_bytes()), json.loads(opt.manager.read_bytes())),
                     sort_keys=True, indent=2))
