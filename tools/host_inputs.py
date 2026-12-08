#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Request dep-info separately for the four direct rustc test entries. No test execution."""
import argparse
import json
import os
from pathlib import Path
import subprocess as sp
import sys


def trace(root, models, dest, history):
    sp.run([sys.executable, "-IB", Path(__file__).with_name("assemble.py"), "check", root,
            "--os", history], check=True, stdout=sys.stderr)
    rustc = sp.check_output(["rustup", "which", "--toolchain", "stable", "rustc"], text=True).strip()
    dest.mkdir(mode=0o700)
    result = {}
    for isa in ("aarch64", "x86_64"):
        target = isa + "-apple-darwin"
        compiler = [rustc, "--edition=2024", "-O", "-Coverflow-checks=yes", "--target", target]
        libs = ["-L", models / isa]
        for name in ("ethernet_v1", "ethernet_pci"):
            libs.extend(["--extern", name + "=" + str(models / isa / ("lib" + name + ".rlib"))])
        for name, path in (("pci", "tests/ethernet_pci/validation.rs"), ("nvme", "tests/nvme_diagnostic.rs"),
                           ("input", "tests/input_6d/host.rs"), ("virtio", "user/virtio_net/mod.rs")):
            key = target + "-" + name
            dep = dest / (key + ".d")
            flags = libs if name == "pci" else []
            sp.run([*compiler, "--crate-name", name, *flags, "--test", root / "novaOS" / path,
                    "--emit=dep-info=" + str(dep)], cwd=root, check=True)
            result[key] = sorted({Path(os.path.normpath(w)).relative_to(root).as_posix()
                                  for w in dep.read_text().splitlines()[0].split()[1:]})
    return result


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    for name in ("assembly", "models", "destination", "history"):
        cli.add_argument(name, type=Path)
    opt = cli.parse_args()
    print(json.dumps(trace(opt.assembly.resolve(), opt.models.resolve(), opt.destination.absolute(),
                           opt.history.resolve()), sort_keys=True, indent=2))
