#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Check a reviewed delivery and its evidence against the local immutable source history."""
import argparse
import json
from pathlib import Path
import subprocess as sp
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "tools"))
import assemble as a


def verify(source):
    check = a.require
    root, here = a.ROOT, a.META
    manifest = here / "SHA256SUMS"
    expected = {}
    for line in manifest.read_text().splitlines():
        digest, name = line.split("  ", 1)
        check(name not in expected, name)
        expected[name] = digest
    tracked = set(a.git(root, "ls-tree", "-r", "--name-only", "-z", "HEAD").decode().split("\0")) - {""}
    check(set(expected) == tracked - {"migration/SHA256SUMS"}, "manifest coverage")
    for name in sorted(tracked):
        data, mode = a.safe(root, name)
        entry = a.git(root, "ls-tree", "HEAD", "--", name).decode().split()
        check(entry[0] == mode and a.git(root, "cat-file", "blob", entry[2]) == data, name)
        if name in expected:
            check(a.digest(data) == expected[name], name)
    args = argparse.Namespace(os=source, drivers=root)
    lock, inventory, objects, _, _ = a.inputs(args)
    check(len(inventory) == 166 and len(objects) == 165, "scope")
    check({n for n in tracked if n.startswith("novaOS/")} == set(inventory), "release scope")
    for n, row in inventory.items():
        data, mode = a.safe(root, n)
        check(mode == row["mode"] and a.digest(data) == row["sha256"], n)
    sp.run([sys.executable, "-IB", here / "verify_history.py", source], check=True)

    def proof(name):
        return json.loads((here / "evidence" / (name + ".json")).read_bytes())

    r, negative, graph = proof("comparison"), proof("negative"), proof("consumers")
    check(r["revision"] == lock["revision"] and r["projection"] == lock["projection"], "revision")
    check(r["inputs"] == lock["assembled_inputs"] and set(graph["files"]) == set(inventory), "inputs")
    check(not any(r["differences_vs_04C"].values()) and r["efi"]["matches_04C"], "04C")
    path = "components/raccordement/novakernel/retrait/comparison.json"
    old = a.git(source, "show", lock["revision"] + ":" + path)
    check(a.digest(old) == r["historical_comparison"], "prior evidence")
    baseline = json.loads(old)
    check(baseline["extra"][r["efi"]["path"]]["sha256"] == r["efi"]["sha256"], "5W")
    for target, row in r["ordinary"]["targets"].items():
        for key in ("sha256", "inputs", "machine"):
            check(row[key] == baseline["targets"][target][key], target)
    check(len(negative) == 25 and sum(x["expected"] != "accept" for x in negative) == 22,
          "negative tests")
    check(all(not x["invoked_make"] for x in negative if x["expected"] != "accept"), "early refusal")
    for isa, row in r["models"]["targets"].items():
        check(sum(t["passed"] for t in row["tests"].values()) == 152, isa)
        check(sum(t["ignored"] for t in row["tests"].values()) == 1, isa)
    witness = r["witness"]
    for target, row in proof("manager").items():
        check(row["virtio"] == witness[target]["virtio.elf"]["sha256"], target)
        check(set(row["products"]) == {"gestionnaire", "pair"}, target)
    pkg, prefix = proof("provenance"), proof("prefix")
    check(pkg["payload"] == pkg["rebuilt"] == prefix["package"]["sha256"], "archive")
    check(prefix["witness"]["sha256"] == witness["x86_64-unknown-none"]["killer-e2400.elf"]["sha256"],
          "prefix")
    check(pkg["pci_check"] and len(pkg["crates"]) == 70, "provenance")
    print("verified", len(expected), a.digest(manifest.read_bytes()))


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("source", type=Path)
    verify(cli.parse_args().source.resolve(strict=True))
