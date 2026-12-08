#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Compile the two default 4D actors with temporary public laboratory fixtures only."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess as sp
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
import assemble as a


def build(root, witness, out, history, reference):
    lock = a.read(a.META / "source.lock.json", a.LOCK_SHA256)
    if reference:
        a.require(not (root / a.RECEIPT).exists(), "unexpected overlay")
        a.require(a.source_identity(root) == lock["assembled_inputs"], "wrong reference")
        sp.run([sys.executable, "-B", root / "components/novacoreutils.py", "check"], cwd=root, check=True)
    else:
        sp.run([sys.executable, "-IB", Path(__file__).with_name("assemble.py"), "check", root,
                "--os", history], check=True, stdout=sys.stderr)
    out.mkdir(mode=0o700)
    src = root / "novaOS/user/gestionnaire-4d"
    result = {}
    for isa, target in (("aarch64", "aarch64-unknown-none-softfloat"), ("x86_64", "x86_64-unknown-none")):
        dest = out / target
        objects = dest / "fixtures"
        objects.mkdir(parents=True)
        elf = witness / target / "virtio.elf"
        flags = ["-Crelocation-model=static", "-Cno-redzone=yes", "--cfg", 'sha2_backend="soft"',
                 "--cfg", 'chacha20_backend="soft"', "--cfg", 'poly1305_backend="soft"',
                 "-Clink-arg=-zmax-page-size=4096", "-Clink-arg=-T" + str(src / "acteur.ld"),
                 "--cfg", "novaos_mesure_tas_4d", "--cfg", 'curve25519_dalek_backend="serial"']
        env = dict(os.environ, GIT_ALLOW_PROTOCOL="", CARGO_NET_OFFLINE="true", CARGO_INCREMENTAL="0",
                   RUSTC=sp.check_output(["rustup", "which", "--toolchain", "stable", "rustc"], text=True).strip(),
                   RUSTUP_TOOLCHAIN="stable", CARGO_TARGET_DIR=str(dest), CARGO_PROFILE_RELEASE_STRIP="symbols",
                   CARGO_ENCODED_RUSTFLAGS="\x1f".join(flags), NOVA_4D_OBJETS=str(objects),
                   PYTHONDONTWRITEBYTECODE="1")
        sp.run([sys.executable, "-IB", src / "preparer.py", elf, objects, isa], cwd=src, env=env, check=True)
        sp.run(["rustup", "run", "stable", "cargo", "build", "--release", "--offline", "--locked",
                "--target", target, "--bin", "gestionnaire", "--bin", "pair"], cwd=src, env=env, check=True)
        products = {}
        for role in ("gestionnaire", "pair"):
            binary = dest / target / "release" / role
            words = binary.with_suffix(".d").read_text().splitlines()[0].split()[1:]
            paths = [Path(os.path.normpath(w)) for w in words]
            products[role] = dict(sha256=a.digest(binary.read_bytes()),
                                  inputs=sorted({p.relative_to(root).as_posix() for p in paths if p.is_relative_to(root)}))
        result[target] = dict(virtio=a.digest(elf.read_bytes()), products=products,
                              fixtures={p.name: a.digest(p.read_bytes()) for p in sorted(objects.iterdir())})
    return result


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    for name in ("assembly", "witness", "out", "history"):
        cli.add_argument(name, type=Path)
    cli.add_argument("--reference", action="store_true")
    args = cli.parse_args()
    print(json.dumps(build(args.assembly.resolve(), args.witness.resolve(), args.out.absolute(),
                           args.history.resolve(), args.reference), sort_keys=True, indent=2))
