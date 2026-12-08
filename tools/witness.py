#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Compile selected user entries without starting an OS, signing a package or activating a profile."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess as sp
import sys


def measure(root, out, os_repo, reference):
    env = dict(os.environ, GIT_ALLOW_PROTOCOL="", CARGO_NET_OFFLINE="true",
               PYTHONDONTWRITEBYTECODE="1", RUSTUP_TOOLCHAIN="stable")
    if reference:
        if (root / "components/.novadrivers.json").exists():
            raise ValueError("unexpected projection")
        cmd = [sys.executable, "-B", root / "components/novacoreutils.py", "check"]
    else:
        cmd = [sys.executable, "-IB", Path(__file__).with_name("assemble.py"), "check", root, "--os", os_repo]
    sp.run(cmd, check=True, env=env, cwd=root, stdout=sys.stderr)
    out.mkdir(mode=0o700)
    rustc = sp.check_output(["rustup", "which", "--toolchain", "stable", "rustc"], text=True).strip()
    user = root / "novaOS/user"
    tests = root / "novaOS/tests"
    results = {}
    for isa in ("aarch64-unknown-none-softfloat", "x86_64-unknown-none"):
        target = out / isa
        target.mkdir()
        rust = [rustc, "--edition=2024", "--target", isa, "-Cpanic=abort", "-Crelocation-model=static"]
        results[isa] = {}

        def build(name, source, flags):
            result = target / name
            dep = result.with_suffix(".d")
            sp.run([*rust, *flags, "--emit=link,dep-info=" + str(dep), source, "-o", result],
                   cwd=root, env=env, check=True)
            words = dep.read_text().splitlines()[0].split()[1:]
            paths = sorted({Path(os.path.normpath(w)).relative_to(root).as_posix() for w in words})
            if source.relative_to(root).as_posix() not in paths:
                raise ValueError(name)
            results[isa][name] = dict(sha256=hashlib.sha256(result.read_bytes()).hexdigest(), inputs=paths)
            return result

        raw = ["-Clto=fat", "-Ccodegen-units=1", "-Cstrip=symbols", "-Clink-arg=--oformat=binary",
               "-Copt-level=z", "-Clink-arg=-T" + str(user / "demo.ld")]
        elf = ["-Cstrip=symbols", "-Copt-level=s", "-Clink-arg=-zmax-page-size=4096",
               "-Clink-arg=-T" + str(user / "novafs/service.ld")]
        devices = build("devices.bin", user / "devices.rs", raw)
        ordinary, = (root / "novaOS/target" / isa / "release/build").glob("novaos-*/out/devices.bin")
        if devices.read_bytes() != ordinary.read_bytes():
            raise ValueError("ordinary devices.bin")
        build("keyboard.elf", user / "input/driver.rs", elf)
        build("virtio.elf", user / "net_preparation.rs",
              ["-Clto=fat", "-Ccodegen-units=1", "-Copt-level=z", elf[0], *elf[2:], "--cfg", "net_ethernet_lab", "--cfg", "ethernet_v1_port"])
        if not isa.startswith("x86"):
            continue
        for role in ("edu", "edu_dma", "nvme_manager", "nvme_driver"):
            build(role + ".bin", user / (role + ".rs"), raw)
        flags = ["-Copt-level=s", "-Coverflow-checks=yes", "-Ccodegen-units=1", "-Cno-redzone=yes",
                 "--remap-path-prefix", str(root) + "=/nova", "--remap-path-prefix", str(target) + "=/build"]
        libs = []
        for label, src in (("ethernet_v1", tests / "ethernet_v1/lib.rs"), ("ethernet_pci", user / "ethernet-pci/lib.rs")):
            lib = build("lib" + label + ".rlib", src, [*flags, "--crate-name", label, "--crate-type=rlib", *libs])
            libs.extend(["--extern", label + "=" + str(lib)])
        link = ["-Cstrip=symbols", "-Clink-arg=-zmax-page-size=4096",
                "-Clink-arg=-T" + str(user / "gestionnaire-4d/acteur.ld")]
        for family in ("alx", "e1000e"):
            build(family + ".elf", user / "ethernet-pci/acteur.rs",
                  [*flags, "--crate-name", family, "--cfg", "famille_" + family, *link, "-L", target, *libs])
        build("killer-e2400.elf", user / "killer-e2400/acteur.rs",
              [*flags, "--crate-name", "killer_e2400", *link, *libs[:2]])
    return results


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("assembly", type=Path)
    cli.add_argument("output", type=Path)
    cli.add_argument("--os", type=Path, required=True)
    cli.add_argument("--reference", action="store_true")
    a = cli.parse_args()
    print(json.dumps(measure(a.assembly.resolve(strict=True), a.output.absolute(), a.os.resolve(strict=True),
                             a.reference), sort_keys=True, indent=2))
