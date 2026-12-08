#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Offline verification of crate provenance, PCI ID generation and the archived lab payload."""
import argparse
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import struct
import subprocess as sp
import sys
import tarfile
import tomllib

sys.path.insert(0, str(Path(__file__).resolve().parent))
import assemble as a


def crates(root, cache):
    packages = {}
    for n in a.read(a.META / "scope.json"):
        if not n.endswith("/Cargo.lock"):
            continue
        for p in tomllib.loads((root / n).read_text())["package"]:
            if "source" not in p:
                continue
            key = p["name"] + "-" + p["version"]
            if key not in packages:
                candidates = [f for f in cache.glob("*/" + key + ".crate")
                              if a.digest(f.read_bytes()) == p["checksum"]]
                a.require(candidates, "missing or altered crate " + key)
                with tarfile.open(candidates[0]) as tf:
                    meta = tomllib.loads(tf.extractfile(key + "/Cargo.toml").read().decode())["package"]
                    notices = {m.name.removeprefix(key + "/"): a.digest(tf.extractfile(m).read())
                               for m in tf if m.isfile() and m.name.split("/")[-1].upper().startswith(
                                   ("LICENSE", "LICENCE", "NOTICE", "COPYING"))}
                a.require((meta["name"], meta["version"]) == (p["name"], p["version"]), key)
                packages[key] = dict(sha256=p["checksum"], source=p["source"], locks=[],
                                     license=meta.get("license"), license_file=meta.get("license-file"),
                                     notices=notices)
            row = packages[key]
            a.require((row["sha256"], row["source"]) == (p["checksum"], p["source"]), key)
            row["locks"].append(n)
    return packages


def inspect(root, dest, linux, cache):
    src = root / "novaOS"
    env = dict(os.environ, GIT_ALLOW_PROTOCOL="", GIT_NO_REPLACE_OBJECTS="1", GIT_NO_LAZY_FETCH="1",
               GIT_OPTIONAL_LOCKS="0", PYTHONDONTWRITEBYTECODE="1", CARGO_NET_OFFLINE="true")
    sp.run([sys.executable, "-IB", src / "tests/ethernet_pci/identifiants.py", linux, "--check"],
           cwd=root, env=env, check=True)
    package = src / "tests/killer_e2400/paquet"
    manifest = tomllib.loads((package / "pilote.toml").read_text())
    raw = (package / "pilote.pkg01").read_bytes()
    size, = struct.unpack_from("<I", raw)
    payload = raw[4 + size + 64:]
    a.require(raw[4:].startswith(b"NovaOS/ELF/pkg01") and payload.startswith(b"\x7fELF"), "package")
    a.require(manifest["image"][0]["package_sha256"] == a.digest(raw), "package digest")
    a.require(manifest["image"][0]["elf_sha256"] == a.digest(payload), "payload digest")
    # Only compile. Never call signer(), regenerate signatures, install or run the actor.
    spec = importlib.util.spec_from_file_location("builder", package.parent / "construire.py")
    builder = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(builder)
    dest.mkdir(mode=0o700)
    elf = builder.construire(dest)
    return dict(crates=crates(root, cache), linux="97d73c8251226cf27cc6656b4c542869bb8c69fa",
                pci_check=True, package=a.digest(raw), payload=a.digest(payload), rebuilt=a.digest(elf.read_bytes()),
                matches_archived_payload=elf.read_bytes() == payload)


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    for name in ("assembly", "destination", "linux", "cache"):
        cli.add_argument(name, type=Path)
    cli.add_argument("--os", type=Path, required=True)
    opt = cli.parse_args()
    sp.run([sys.executable, "-IB", Path(__file__).with_name("assemble.py"), "check", opt.assembly,
            "--os", opt.os], check=True, stdout=sys.stderr)
    print(json.dumps(inspect(opt.assembly.resolve(), opt.destination.absolute(), opt.linux.resolve(),
                             opt.cache.resolve()), sort_keys=True, indent=2))
