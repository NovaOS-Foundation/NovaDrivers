#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Change only the Rust source prefix in an isolated E2400 build. No package signing."""
import argparse
import hashlib
import json
from pathlib import Path
import subprocess as sp
import sys
import tempfile


def measure(root, work, history):
    sp.run([sys.executable, "-IB", Path(__file__).with_name("assemble.py"), "check", root,
            "--os", history], check=True, stdout=sys.stderr)
    src = root / "novaOS"
    result = {}
    with tempfile.TemporaryDirectory(dir=work) as tmp:
        lib = Path(tmp) / "libethernet_v1.rlib"
        elf = Path(tmp) / "killer-e2400.elf"
        for label, prefix in (("package", "novaOS"), ("witness", "/nova/novaOS")):
            rust = ["rustup", "run", "stable", "rustc", "--edition=2024", "--target=x86_64-unknown-none",
                    "-Cpanic=abort", "-Copt-level=s", "-Coverflow-checks=yes", "-Crelocation-model=static",
                    "-Ccodegen-units=1", "-Cno-redzone=yes", "--remap-path-prefix", f"{src}={prefix}"]
            sp.run([*rust, "--crate-name=ethernet_v1", "--crate-type=rlib", src / "tests/ethernet_v1/lib.rs",
                    "-o", lib], check=True, cwd=root)
            sp.run([*rust, "--crate-name=killer_e2400", "--extern", f"ethernet_v1={lib}", "-Cstrip=symbols",
                    "-Clink-arg=-zmax-page-size=4096", f"-Clink-arg=-T{src}/user/gestionnaire-4d/acteur.ld",
                    src / "user/killer-e2400/acteur.rs", "-o", elf], check=True, cwd=root)
            result[label] = dict(prefix=prefix, sha256=hashlib.sha256(elf.read_bytes()).hexdigest())
    return result


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    for name in ("assembly", "work", "history"):
        cli.add_argument(name, type=Path)
    opt = cli.parse_args()
    print(json.dumps(measure(opt.assembly.resolve(), opt.work.resolve(), opt.history.resolve()),
                     sort_keys=True, indent=2))
