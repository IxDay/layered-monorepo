#!/usr/bin/env python3
"""Generate a large layered repo for scale tests (deterministic for a seed).

Usage: gen-large.py <out-dir> [--files N] [--layers N] [--seed N]

Layers live at group<g>/l<i>, and every 7th layer is nested in the one
before it. Each layer includes 1-3 lower layers (a DAG), some read-only.
Each layer has slots, a drop-in dir and a sealed file, and contributes
slot fills, drop-ins, overrides (some stale) and whiteouts to the layers
it includes. One layer contributes to a target at most, so there is no E6.
"""

import argparse
import hashlib
import random
import subprocess
import sys
from pathlib import Path


def blob_id(data: bytes) -> str:
    return hashlib.sha1(b"blob %d\0" % len(data) + data).hexdigest()


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("out")
    ap.add_argument("--files", type=int, default=100_000)
    ap.add_argument("--layers", type=int, default=50)
    ap.add_argument("--seed", type=int, default=1)
    args = ap.parse_args()
    rnd = random.Random(args.seed)

    ids = []
    for i in range(args.layers):
        if i % 7 == 6:
            ids.append(f"{ids[-1]}/sub{i}")
        else:
            ids.append(f"group{i % 5}/l{i}")

    files: dict[str, bytes] = {}
    per_layer = max(1, args.files // args.layers)
    own: dict[str, list[str]] = {}
    for lid in ids:
        paths = [f"{lid}/src/d{n % 20}/f{n}.txt" for n in range(per_layer)]
        for p in paths:
            files[p] = f"{p}\nline 2\nline 3\n".encode()
        files[f"{lid}/slot.txt"] = b"default\n"
        files[f"{lid}/sealed.txt"] = b"sealed\n"
        files[f"{lid}/conf.d/00-base.conf"] = b"base\n"
        own[lid] = paths

    used: set[str] = set()
    stale: list[str] = []
    for i, lid in enumerate(ids):
        includes = sorted(set(rnd.sample(ids[:i], min(i, rnd.randint(1, 3))))) if i else []
        readonly = [x for x in includes if rnd.random() < 0.3]
        toml = [
            f"include  = {includes!r}".replace("'", '"'),
            f"readonly = {readonly!r}".replace("'", '"'),
            f'owners   = ["@team{i}"]',
            f'slots    = ["{lid}/slot.txt"]',
            f'dropins  = ["{lid}/conf.d"]',
            f'sealed   = ["{lid}/sealed.txt"]',
        ]
        files[f"{lid}/LAYER.toml"] = ("\n".join(toml) + "\n").encode()

        records = []
        for inc in includes:
            if f"{inc}/slot.txt" not in used:
                used.add(f"{inc}/slot.txt")
                files[f"{lid}/.layer/tree/{inc}/slot.txt"] = f"fill from {lid}\n".encode()
            files[f"{lid}/.layer/tree/{inc}/conf.d/50-l{i}.conf"] = f"{lid}\n".encode()
            for target in rnd.sample(own[inc], 5):
                if target in used:
                    continue
                used.add(target)
                if rnd.random() < 0.2:
                    records.append(f'[[whiteout]]\npath = "{target}"\nbase = "{blob_id(files[target])}"\n')
                    continue
                files[f"{lid}/.layer/tree/{target}"] = files[target].replace(b"line 2", f"line 2 {lid}".encode())
                records.append(f'[[override]]\npath = "{target}"\nbase = "{blob_id(files[target])}"\n')
                if rnd.random() < 0.1:
                    stale.append(target)
        if records:
            files[f"{lid}/.layer/contrib.toml"] = "\n".join(records).encode()

    stream = bytearray()

    def commit(msg: str, changes: dict[str, bytes], date: int) -> None:
        stream.extend(f"commit refs/heads/main\ncommitter gen <gen@example.invalid> {date} +0000\n".encode())
        stream.extend(b"data %d\n%s\n" % (len(msg), msg.encode()))
        for path, data in sorted(changes.items()):
            stream.extend(f"M 100644 inline {path}\n".encode())
            stream.extend(b"data %d\n" % len(data) + data + b"\n")

    commit("gen: layers", files, 1767225600)
    # Second commit: lower files change under some overrides -> W1.
    commit("gen: change lower files", {p: files[p].replace(b"line 3", b"line 3 v2") for p in stale}, 1767312000)

    out = Path(args.out)
    out.mkdir(parents=True)
    subprocess.run(["git", "init", "-q", "-b", "main", str(out)], check=True)
    subprocess.run(["git", "-C", str(out), "fast-import", "--quiet"], input=bytes(stream), check=True)
    print(f"{out}: {len(files)} files, {len(ids)} layers, {len(stale)} stale overrides", file=sys.stderr)


if __name__ == "__main__":
    main()
