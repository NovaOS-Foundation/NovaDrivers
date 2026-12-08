#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Compare the two verified builds, their CPU models and their input sets."""
import argparse
import importlib.util
import json
import os
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
import assemble as a

check = a.require


def load(path):
    return json.loads(path.read_bytes())


def same(left, right, name, expected):
    data = (right / name).read_bytes()
    check(data == (left / name).read_bytes() and a.digest(data) == expected, str(name))
    return expected


def runs(path):
    return {p.relative_to(path) for p in path.glob("*/*/*-apple-darwin/release/deps/*")
            if p.is_file() and not p.suffix and os.access(p, os.X_OK)}


def measure(args):
    before, after = args.before, args.after
    args.drivers = a.ROOT
    state = a.inputs(args)
    lock = state[0]
    a.verify(after, state)
    check(not (before / a.RECEIPT).exists(), "reference contains driver receipt")
    same(before, after, a.SYSTEM, lock["receipt_sha256"])
    check(a.inputs_tree(before) == a.inputs_tree(after), "assembled input sets")
    # Use the byte-verified integration comparator from the pinned system.
    directory = after / "components/raccordement/novakernel"
    spec = importlib.util.spec_from_file_location("prior", directory / "compare.py")
    prior = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(prior)
    old = directory / "retrait/comparison.json"
    baseline = load(old)
    ordinary = prior.compare(before, after, after)
    check(ordinary["features"] == baseline["features"] and ordinary["inputs"] == baseline["inputs"],
          "configuration drift")
    changes = {}
    for isa, row in ordinary["targets"].items():
        old_row = baseline["targets"][isa]
        check(row["inputs"] == old_row["inputs"], isa + " historical kernel inputs")
        changes[isa] = [n for n, value in row["sha256"].items() if old_row["sha256"].get(n) != value]
    name, = [n for n in baseline["extra"] if n.endswith("/standard.efi")]
    dep = (after / name).with_suffix(".d").read_text().splitlines()[0].split()
    check(dep[0] == str(after / name) + ":", "EFI path")
    paths = sorted({Path(os.path.normpath(w)).relative_to(after).as_posix() for w in dep[1:]})
    check(paths == baseline["extra"][name]["inputs"], "EFI inputs")
    efi = a.digest((after / name).read_bytes())
    reports = {}
    for label in ("witness", "models"):
        original, candidate = [load(p) for p in getattr(args, label)]
        check(original == candidate, label + " reports differ")
        reports[label] = candidate
    for isa, group in reports["witness"].items():
        for product, row in group.items():
            same(*args.witness_dirs, Path(isa) / product, row["sha256"])
    for isa, group in reports["models"]["targets"].items():
        for product, digest in group["sha256"].items():
            same(*args.model_dirs, Path(isa) / product, digest)
    left, right = args.model_dirs
    binaries = runs(right)
    check(binaries == runs(left) and binaries, "host test inventory")
    tests = {str(n): same(left, right, n, a.digest((right / n).read_bytes())) for n in sorted(binaries)}
    return dict(revision=lock["revision"], projection=lock["projection"], inputs=lock["assembled_inputs"],
                historical_comparison=a.digest(old.read_bytes()), differences_vs_04C=changes,
                ordinary=ordinary, host_test_binaries=tests, **reports,
                efi=dict(path=name, sha256=efi, matches_04C=efi == baseline["extra"][name]["sha256"],
                         inputs=paths, drivers=sorted(set(paths).intersection(state[2]))))


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    for name in ("os", "before", "after"):
        cli.add_argument(name, type=lambda s: Path(s).resolve(strict=True))
    for name in ("witness", "models", "witness-dirs", "model-dirs"):
        cli.add_argument("--" + name, type=Path, nargs=2, required=True)
    print(json.dumps(measure(cli.parse_args()), indent=2, sort_keys=True))
