#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Compile device libraries and run existing CPU-only fixtures in an offline assembly."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess as sp
import sys


def require(ok, message):
    if not ok:
        raise ValueError(message)


def measure(root, out, source, reference):
    require(not out.exists() and not out.is_relative_to(root), "fresh sibling required")
    require(root == root.resolve(strict=True) and out.parent.resolve(strict=True) == out.parent, "real paths")
    require(shutil.disk_usage(out.parent).free > 36 * 2**30, "disk reserve")
    env = dict(os.environ, CARGO_NET_OFFLINE="true", CARGO_INCREMENTAL="0",
               GIT_ALLOW_PROTOCOL="", RUSTUP_TOOLCHAIN="stable", PYTHONDONTWRITEBYTECODE="1")
    if reference:
        require(not (root / "components/.novadrivers.json").exists(), "unexpected overlay")
        check = [sys.executable, "-B", root / "components/novacoreutils.py", "check"]
    else:
        check = [sys.executable, "-IB", Path(__file__).with_name("assemble.py"), "check", root, "--os", source]
    sp.run(check, cwd=root, env=env, check=True, stdout=sys.stderr)
    out.mkdir(mode=0o700)
    rust = ["rustup", "run", "stable"]
    for name in ("rustc", "rustdoc"):
        env[name.upper()] = sp.check_output(["rustup", "which", "--toolchain", "stable", name],
                                            text=True, env=env).strip()
    src = root / "novaOS"
    report = {"compiler": sp.check_output([env["RUSTC"], "-Vv"], text=True, env=env),
              "cargo": sp.check_output(rust + ["cargo", "-V"], text=True, env=env), "targets": {}}

    for isa, darwin in (("aarch64", "arm64"), ("x86_64", "x86_64")):
        arch = ["/usr/bin/arch", "-" + darwin]
        require(sp.check_output(arch + ["uname", "-m"], text=True).strip() == darwin, "host ISA")
        translated = sp.check_output(arch + ["/usr/sbin/sysctl", "-in", "sysctl.proc_translated"],
                                     text=True).strip()
        require(translated in (("", "0") if darwin == "arm64" else ("1",)), "translation")
        host = isa + "-apple-darwin"
        native = isa + ("-unknown-none-softfloat" if isa == "aarch64" else "-unknown-none")
        dst = out / isa
        dst.mkdir()
        result = report["targets"][isa] = dict(translated=translated, tests={}, sha256={})

        def record(p):
            result["sha256"][p.relative_to(dst).as_posix()] = hashlib.sha256(p.read_bytes()).hexdigest()

        def run(name, args, test=False):
            print(isa, name, file=sys.stderr, flush=True)
            cp = sp.run(list(map(str, args)), cwd=root, env=env, stdout=sp.PIPE, stderr=sp.STDOUT)
            (dst / (name + ".log")).write_bytes(cp.stdout)
            if cp.returncode:
                raise RuntimeError(cp.stdout.decode(errors="replace")[-2000:])
            if test:
                counts = re.findall(rb"test result: ok\. (\d+) passed; 0 failed; (\d+) ignored", cp.stdout)
                require(sum(int(a) for a, _ in counts) > 0, name)
                result["tests"][name] = dict(passed=sum(int(a) for a, _ in counts),
                                             ignored=sum(int(b) for _, b in counts))

        for label, path, lib in (("catalogue", "libs/catalogue-pilotes", "novaos_catalogue"),
                                 ("manager", "libs/gestionnaire-pilotes", "novaos_gestionnaire_sim"),
                                 ("e2400", "tests/killer_e2400", None)):
            build = dst / label
            env["CARGO_TARGET_DIR"] = str(build)
            common = ["--locked", "--offline", "--release", "--manifest-path", src / path / "Cargo.toml"]
            cargo = rust + ["cargo"]
            if lib:
                # Use the same freestanding flags as both library qualifiers.
                env["RUSTFLAGS"] = ('-C relocation-model=static --cfg sha2_backend="soft" --cfg sha2_force_soft '
                                    '--cfg chacha20_backend="soft" --cfg poly1305_backend="soft" '
                                    '--cfg curve25519_dalek_backend="serial"')
                if isa == "x86_64":
                    env["RUSTFLAGS"] += " -C no-redzone=yes"
                run(label + "-native", cargo + ["build", "--lib", "--target", native, *common])
                del env["RUSTFLAGS"]
                record(build / native / "release" / ("lib" + lib + ".rlib"))
            run(label, cargo + ["test", "--target", host, *common, "--", "--test-threads=1"], True)

        compiler = [env["RUSTC"], "--edition=2024", "-O", "-Coverflow-checks=yes", "--target", host]
        libs = []
        for label, path in (("ethernet_v1", "tests/ethernet_v1/lib.rs"), ("ethernet_pci", "user/ethernet-pci/lib.rs")):
            lib = dst / ("lib" + label + ".rlib")
            run(label, [*compiler, "--crate-name", label, "--crate-type=rlib", *libs, src / path, "-o", lib])
            record(lib)
            libs.extend(["--extern", label + "=" + str(lib)])
        for label, path in (("pci", "tests/ethernet_pci/validation.rs"), ("nvme", "tests/nvme_diagnostic.rs"),
                            ("input", "tests/input_6d/host.rs"), ("virtio", "user/virtio_net/mod.rs")):
            exe = dst / label
            flags = ["-L", dst, *libs] if label == "pci" else []
            run(label + "-build", [*compiler, "--crate-name", label, *flags, "--test", src / path, "-o", exe])
            record(exe)
            run(label, [*arch, exe, "--test-threads=1"], True)
    return report


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("assembly", type=Path)
    cli.add_argument("output", type=Path)
    cli.add_argument("--os", type=Path, required=True)
    cli.add_argument("--reference", action="store_true", help="measure ordinary NovaOS export before overlay")
    a = cli.parse_args()
    print(json.dumps(measure(a.assembly.absolute(), a.output.absolute(), a.os.resolve(strict=True), a.reference),
                     indent=2, sort_keys=True))
