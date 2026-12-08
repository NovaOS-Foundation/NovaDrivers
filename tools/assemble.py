#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
# Adapted from NovaKernel f3efc891 tools/assemble.py, MIT, NaviStorm.
"""Offline qualification overlay. The reviewed tool and lock are the trust anchor."""
import argparse
import hashlib
import types
import io
import json
import os
from pathlib import Path
import stat
import subprocess as sp
import sys
import tarfile
import tempfile

sys.dont_write_bytecode = True
ROOT = Path(__file__).resolve().parents[1]
META = ROOT / "migration"
LOCK_SHA256 = "d62057c503d712a97a580e52bc0658e7f690150a32a0ac0ac077ce677347e964"
ENV = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
ENV.update(GIT_ALLOW_PROTOCOL="", GIT_NO_REPLACE_OBJECTS="1", GIT_NO_LAZY_FETCH="1",
           GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1", GIT_OPTIONAL_LOCKS="0",
           GIT_TERMINAL_PROMPT="0", CARGO_NET_OFFLINE="true", CARGO_INCREMENTAL="0",
           PYTHONDONTWRITEBYTECODE="1")
RECEIPT = "components/.novadrivers.json"
SYSTEM = "components/.novacoreutils.json"


def require(ok, reason):
    if not ok:
        raise ValueError(reason)


def digest(data):
    return hashlib.sha256(data).hexdigest()


def read(path, expected=None):
    require(path.resolve(strict=True) == path and path.is_file(), f"unsafe file {path}")
    raw = path.read_bytes()
    require(expected is None or digest(raw) == expected, f"digest mismatch {path.name}")
    return json.loads(raw)


def git(repo, *args):
    return sp.check_output(["git", "-C", repo, *args], env=ENV)


def verify_graph(repo, commit, tree):
    # Rehash the commit and every directory object, including intermediate trees.
    names = [commit, tree]
    for entry in git(repo, "ls-tree", "-rdz", tree).split(b"\0"):
        if entry:
            names.append(entry.split(b"\t", 1)[0].split()[2].decode())
    data = io.BytesIO(sp.check_output(["git", "-C", repo, "cat-file", "--batch"],
                                     input=("\n".join(names) + "\n").encode(), env=ENV))
    for index, name in enumerate(names):
        oid, kind, size = data.readline().split()
        require(kind == (b"tree" if index else b"commit") and oid.decode() == name, "graph type")
        raw = data.read(int(size))
        require(len(raw) == int(size) and data.read(1) == b"\n", "short Git object")
        require(hashlib.sha1(kind + b" " + size + b"\0" + raw).hexdigest() == name, "graph hash")
        if not index:
            require(raw.startswith(b"tree " + tree.encode() + b"\n"), "commit root")
    require(not data.read(), "trailing Git data")


def listing(repo, commit, tree):
    require(git(repo, "rev-parse", "--show-prefix") == b"\n", "use repository root")
    require(sp.run(["git", "-C", repo, "cat-file", "-e", commit + "^{commit}"],
                   env=ENV, stderr=sp.DEVNULL).returncode == 0,
            f"missing locked revision {commit}")
    verify_graph(repo, commit, tree)
    require(git(repo, "cat-file", "-t", commit) == b"commit\n", "expected commit")
    require(git(repo, "rev-parse", commit + "^{tree}").decode().strip() == tree, "wrong tree")
    rows = {}
    for entry in git(repo, "ls-tree", "-rz", commit).split(b"\0"):
        if not entry:
            continue
        spec, name = entry.decode().split("\t", 1)
        mode, kind, oid = spec.split()
        require(kind == "blob" and mode in ("100644", "100755"), name)
        require(all(p not in ("", ".", "..", ".git") for p in name.split("/")), name)
        require(name not in rows, "duplicate Git path")
        rows[name] = (mode, oid)
    return rows


def owned(name):
    # Applied only to members of the exact reviewed projection.
    return name != "novaOS/LICENSE"


def safe(root, name):
    p = root / name
    require(p.resolve() == p, f"linked path {name}")
    st = p.lstat()
    require(stat.S_ISREG(st.st_mode) and st.st_nlink == 1, f"unsafe type {name}")
    require(not st.st_mode & 0o7000, f"special bits {name}")
    execute = st.st_mode & 0o111
    require(execute in (0, 0o111), f"partial executable mode {name}")
    return p.read_bytes(), "100755" if execute else "100644"


def check_os(root, expected):
    for name, spec in expected.items():
        data, mode = safe(root, name)
        oid = hashlib.sha1(b"blob " + str(len(data)).encode() + b"\0" + data).hexdigest()
        require((mode, oid) == spec, f"NovaOS input {name}")


def load_exporters(root):
    # Do not let a neighbouring package, extension or bytecode cache shadow a checked exporter.
    for name in ("novafs_source", "novasdk_source", "novakernel_source", "novacoreutils"):
        path = root / "components" / (name + ".py")
        module = types.ModuleType(name)
        module.__file__ = str(path)
        sys.modules[name] = module
        exec(compile(path.read_bytes(), str(path), "exec"), vars(module))
    return sys.modules["novacoreutils"]


def inputs(args):
    lock = read(META / "source.lock.json", LOCK_SHA256)
    inventory = read(META / "inventory.json", lock["inventory_sha256"])
    source = listing(args.os, lock["revision"], lock["source_tree"])
    projection = listing(args.drivers, lock["projection"], lock["tree"])
    require(not any(n.startswith(("novaOS/build/", "novaOS/target/")) for n in source),
            "tracked build output")
    require(projection.keys() == inventory.keys(), "unexpected projection paths")
    require(read(META / "scope.json", lock["scope_sha256"]) == sorted(projection), "scope")
    require("novaOS/LICENSE" in projection, "missing notice")
    objects = {}
    for name, row in inventory.items():
        require(source[name] == projection[name] == (row["mode"], row["blob"]), name)
        require(row["role"] == ("drivers" if owned(name) else "notice"), name)
        data = git(args.drivers, "cat-file", "blob", row["blob"])
        require(len(data) == row["bytes"] and digest(data) == row["sha256"], f"driver object {name}")
        if owned(name):
            objects[name] = data
    external = set()
    for component in ("novasdk", "novakernel"):
        name = "components/" + component + ".lock.json"
        raw = git(args.os, "show", lock["revision"] + ":" + name)
        require(digest(raw) == lock["locks"][name], name)
        paths = json.loads(raw)["files"].keys()
        require(not external.intersection(paths), "overlapping imports")
        external.update(paths)
    require(not objects.keys() & external, "overlapping driver authority")
    require(not any(n.startswith(("components/coreutils/", "components/cut/", "novaFS/"))
                    for n in source), "unexpected legacy source")
    excluded = set(objects) | external
    retained = {n: v for n, v in source.items() if n not in excluded}
    return lock, inventory, objects, retained, excluded


def check_drivers(root, inventory, objects):
    for name, expected in objects.items():
        data, mode = safe(root, name)
        require(mode == inventory[name]["mode"] and data == expected, f"driver input {name}")
    # Mixed directories also contain legitimate integrator files. The full
    # input digest below rejects additions without claiming their ownership.


def inputs_tree(root):
    def fail(error):
        raise error

    rows = {}
    for here, dirs, files in os.walk(root, onerror=fail):
        directory = Path(here)
        for name in list(dirs):
            path = directory / name
            require(not path.is_symlink(), f"linked directory {path}")
            if path.relative_to(root).as_posix() in ("novaOS/target", "novaOS/build"):
                dirs.remove(name)
        for name in files:
            path = directory / name
            rel = path.relative_to(root).as_posix()
            if rel in ("components/.novadrivers.json", "components/.novacoreutils.json"):
                continue
            data, mode = safe(root, rel)
            rows[rel] = [mode, digest(data)]
    return rows


def source_identity(root):
    rows = inputs_tree(root)
    encoded = json.dumps(rows, sort_keys=True, separators=(",", ":")).encode()
    return dict(files=len(rows), sha256=digest(encoded))


def receipts(lock):
    return (lock["assembly"], dict(projection=lock["projection"], tree=lock["tree"],
                                   lock_sha256=LOCK_SHA256, inventory_sha256=lock["inventory_sha256"],
                                   assembled_inputs=lock["assembled_inputs"]))


def verify(root, state):
    lock, inventory, objects, retained, _ = state
    for receipt in (SYSTEM, RECEIPT):
        require(safe(root, receipt)[1] == "100644", "receipt mode")
    require((read(root / SYSTEM), read(root / RECEIPT)) == receipts(lock), "invalid receipt")
    check_os(root, retained)
    check_drivers(root, inventory, objects)
    for name, expected in lock["locks"].items():
        require(digest(safe(root, name)[0]) == expected, name)
    require(digest(safe(root, SYSTEM)[0]) == lock["receipt_sha256"], "system receipt bytes")
    require(source_identity(root) == lock["assembled_inputs"], "system source inventory")
    nc = load_exporters(root)
    nc.verify(root / "components")
    return nc


def write_new(path, value):
    with path.open("x") as stream:
        json.dump(value, stream, sort_keys=True)
        stream.write("\n")


def assemble(args, state):
    lock, inventory, objects, retained, excluded = state
    out = args.output
    require(not out.exists() and not out.is_symlink(), "occupied destination")
    require(out.parent.resolve(strict=True) == out.parent, "linked destination parent")
    require(all(not out.is_relative_to(p) for p in (args.os, args.drivers, args.kernel, args.sdk, args.fs, args.utils)),
            "use a fresh directory outside repositories")
    out.mkdir(mode=0o700)
    with tempfile.TemporaryDirectory(dir=out.parent) as tmp:
        stage = Path(tmp) / "tree"
        stage.mkdir()
        # Exclude all three path inventories even when legacy copies still exist.
        cmd = ["git", "-C", args.os, "archive", "--format=tar", lock["revision"], "--", ".",
               *(":(top,exclude,literal)" + n for n in excluded)]
        with sp.Popen(cmd, stdout=sp.PIPE, env=ENV) as proc:
            try:
                with tarfile.open(fileobj=proc.stdout, mode="r|") as archive:
                    for member in archive:
                        if member.isdir():
                            continue
                        require(member.isfile() and member.name in retained, f"unexpected export {member.name}")
                        archive.extract(member, stage, filter="data")
            finally:
                proc.stdout.close()
            require(proc.wait() == 0, "incomplete OS archive")
        check_os(stage, retained)
        nc = load_exporters(stage)
        nc.sdk.export(args.sdk, stage, nc.sdk.pin(), nc.git)
        nc.kernel.export(args.kernel, stage, nc.kernel.pin(), nc.git)
        nc.fs.export(args.fs, stage, nc.fs.pin(), nc.git)
        nc.export(args.utils, stage / "components", "coreutils", nc.pins()["coreutils"])
        for name, data in objects.items():
            dest = stage / name
            require(dest.resolve() == dest, name)
            dest.parent.mkdir(parents=True, exist_ok=True)
            with dest.open("xb") as stream:
                stream.write(data)
            dest.chmod(int(inventory[name]["mode"], 8) & 0o777)
        system, drivers = receipts(lock)
        original = META / "system-receipt.json"
        require(read(original, lock["receipt_sha256"]) == system, "reference receipt")
        raw = original.read_bytes()
        with (stage / SYSTEM).open("xb") as f:
            f.write(raw)
        with (stage / SYSTEM).with_suffix(".sha256").open("xb") as f:
            f.write(nc.receipt_digest(raw))
        write_new(stage / RECEIPT, drivers)
        verify(stage, state)
        # Keep both receipts private until the complete tree is installed.
        for name in (SYSTEM, RECEIPT):
            (stage / name).rename(Path(tmp) / Path(name).name)
        for child in list(stage.iterdir()):
            require(not os.path.lexists(out / child.name), "occupied output entry")
            child.rename(out / child.name)
        for name in (RECEIPT, SYSTEM):
            pending = Path(tmp) / Path(name).name
            os.link(pending, out / name)
            pending.unlink()


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("action", choices=("assemble", "check", "build"))
    cli.add_argument("output", type=lambda p: Path(p).absolute())
    for name in ("os", "drivers", "kernel", "sdk", "fs", "utils"):
        cli.add_argument("--" + name, type=lambda p: Path(p).resolve(strict=True),
                         required=name == "os", default=ROOT if name == "drivers" else None)
    cli.add_argument("--arch", choices=("aarch64", "x86_64"))
    args = cli.parse_args()
    try:
        require(not any(ENV.get(k) for k in ("MAKEFILES", "MAKEFLAGS", "GNUMAKEFLAGS")),
                "unset inherited make overrides")
        require(args.output.resolve() == args.output, "linked output")
        state = inputs(args)
        if args.action == "assemble":
            require(all((args.kernel, args.sdk, args.fs, args.utils)), "supply Kernel, SDK, FS and utilities repositories")
            assemble(args, state)
        else:
            verify(args.output, state)
            if args.action == "build":
                require(args.arch, "supply --arch")
                sp.run(["make", "-j8", "-C", args.output / "novaOS", "ARCH=" + args.arch, "kernel"],
                       env=ENV, check=True)
        print(args.action, state[0]["projection"], len(state[2]))
    except (OSError, KeyError, ValueError, sp.CalledProcessError, tarfile.TarError) as error:
        cli.error(str(error))


if __name__ == "__main__":
    main()
