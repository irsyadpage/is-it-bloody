#!/usr/bin/env python3
"""Generate the cli-suite-corpus-v3 files used by the Blood CLI benchmark.

The generator is a direct port of Blood's corpus recipe. It writes the files
used by the whole ten-tool suite, not only bgrep. After writing the files it
checks the published size and SHA-256 pins for log50m.txt and tree/.
"""
from __future__ import annotations

import hashlib
import json
import os
import sys
from pathlib import Path

LOG_SHA = "5cd8bb327d8124c941add4ff761722957628528ea7ac02b142b62b2ff62663a4"
TREE_SHA = "5457079e17fd4337223bab4da202b6309663d9680e91a705afcc7aac8115fbe3"


def lcg_next(g: list[int]) -> int:
    g[0] = (g[0] * 251 + 11) % 32749
    g[1] = (g[1] * 241 + 7) % 32719
    return g[0] * 32719 + g[1]


def pad(x: int, width: int) -> str:
    return str(x).zfill(width)


def gen_log() -> bytes:
    words = [
        "alpha",
        "beta",
        "gamma",
        "delta",
        "epsilon",
        "zeta",
        "eta",
        "theta",
        "iota",
        "kappa",
        "lambda",
        "mu",
    ]
    g = [7, 11]
    parts: list[str] = []
    for i in range(500000):
        r = lcg_next(g)
        m = r % 20
        lvl = "ERROR" if m == 0 else "WARN" if m == 1 else "DEBUG" if m == 2 else "INFO"
        line = (
            "2026-12-10T12:"
            + pad((i // 60) % 60, 2)
            + ":"
            + pad(i % 60, 2)
            + "Z level="
            + lvl
            + " svc=svc-"
            + pad(r % 32, 2)
            + " host=node-"
            + pad(r % 128, 3)
            + " req="
            + pad(i % 10000000, 7)
            + " ms="
            + pad((r % 900) + 1, 3)
            + " trace="
            + format(r, "08x")
            + " msg="
            + words[r % 12]
        )
        if i % 997 == 0:
            line += " NEEDLE_A"
        parts.append(line)
    return ("\n".join(parts) + "\n").encode("utf-8")


def gen_events() -> tuple[bytes, bytes]:
    levels = ["info", "warn", "error", "debug"]
    g = [23, 17]
    nd: list[str] = []
    arr: list[str] = ["["]
    for i in range(1, 100001):
        r = lcg_next(g)
        status = 500 if r % 10 == 0 else 404 if r % 5 == 0 else 200
        line = (
            '{"id":'
            + str(i)
            + ',"level":"'
            + levels[r % 4]
            + '","status":'
            + str(status)
            + ',"ms":'
            + str((r % 900) + 1)
            + ',"user":"u'
            + pad(r % 99999, 5)
            + '","path":"/api/v1/items/'
            + str(r % 5000)
            + '","shard":'
            + str(r % 64)
            + ',"ok":'
            + ("true" if status == 200 else "false")
            + ',"message":"request '
            + str(i)
            + ' completed"}'
        )
        if i > 1:
            arr.append(",")
        arr.append(line)
        nd.append(line)
    arr.append("]\n")
    return ("\n".join(nd) + "\n").encode("utf-8"), "".join(arr).encode("utf-8")


def gen_rows() -> tuple[bytes, bytes]:
    regions = ["us-east", "us-west", "eu-west", "eu-central", "ap-south"]
    g = [41, 29]
    tsv: list[str] = []
    csv: list[str] = ["id,region,bytes,ms,status"]
    for i in range(1, 500001):
        r = lcg_next(g)
        reg = regions[r % 5]
        st = 500 if r % 10 == 0 else 200
        tsv.append("\t".join([str(i), reg, str(r % 100000), str(r % 2000), str(st)]))
        csv.append(",".join([str(i), reg, str(r % 100000), str(r % 2000), str(st)]))
    return ("\n".join(tsv) + "\n").encode("utf-8"), ("\n".join(csv) + "\n").encode("utf-8")


def tree_ext(idx: int) -> str:
    m = idx % 10
    if m <= 3:
        return "log"
    if m <= 6:
        return "txt"
    if m <= 8:
        return "blood"
    return "json"


def tree_body(idx: int) -> str:
    if idx % 37 == 0:
        return f"alpha beta gamma\nNEEDLE_A file {idx}\n"
    return f"alpha beta gamma delta {idx}\n"


def tree_rel(d: int, f: int) -> str:
    return f"tree/d{pad(d, 2)}/file_{pad(f, 3)}.{tree_ext(d * 100 + f)}"


def gen_diff() -> tuple[bytes, bytes]:
    old: list[str] = []
    neu: list[str] = []
    for i in range(1, 50001):
        line = f"base line {pad(i, 6)} value={(i * 37) % 1000}"
        old.append(line)
        if i % 97 == 0:
            neu.append(line + " CHANGED")
        elif i % 4999 != 0:
            neu.append(line)
        if i % 1000 == 0:
            neu.append(f"inserted line {pad(i, 6)}")
    return ("\n".join(old) + "\n").encode("utf-8"), ("\n".join(neu) + "\n").encode("utf-8")


def gen_nums() -> bytes:
    g = [53, 31]
    out: list[str] = []
    for _ in range(500000):
        r = lcg_next(g)
        out.append(str((r % 100001) - 50000))
    return ("\n".join(out) + "\n").encode("utf-8")


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def walk_files(root: Path, rel: str, out: list[str]) -> None:
    directory = root / rel
    for name in os.listdir(directory):
        child_rel = f"{rel}/{name}" if rel else name
        path = root / child_rel
        if path.is_dir():
            walk_files(root, child_rel, out)
        elif path.is_file():
            out.append(child_rel.replace("\\", "/"))


def main() -> int:
    if len(sys.argv) != 2:
        print("usage: gen_corpus.py <corpus-dir>", file=sys.stderr)
        return 2
    corpus = Path(sys.argv[1])
    corpus.mkdir(parents=True, exist_ok=True)
    (corpus / ".blood-bench-corpus").write_text("cli-suite-corpus-v3\n", encoding="utf-8")

    log = gen_log()
    (corpus / "log50m.txt").write_bytes(log)
    nd, arr = gen_events()
    (corpus / "events.ndjson").write_bytes(nd)
    (corpus / "array15m.json").write_bytes(arr)
    tsv, csv = gen_rows()
    (corpus / "rows500k.tsv").write_bytes(tsv)
    (corpus / "rows500k.csv").write_bytes(csv)

    for d in range(100):
        (corpus / f"tree/d{pad(d, 2)}").mkdir(parents=True, exist_ok=True)
        for f in range(100):
            (corpus / tree_rel(d, f)).write_text(tree_body(d * 100 + f), encoding="utf-8")

    old, neu = gen_diff()
    (corpus / "old50k.txt").write_bytes(old)
    (corpus / "new50k.txt").write_bytes(neu)
    (corpus / "nums500k.txt").write_bytes(gen_nums())
    (corpus / ".complete").write_text("cli-suite-corpus-v3\n", encoding="utf-8")

    names: list[str] = []
    walk_files(corpus, "tree", names)
    names.sort()
    names_text = "".join(n + "\n" for n in names)
    report = {
        "log50m_bytes": len(log),
        "log50m_sha256": sha256_bytes(log),
        "tree_files": len(names),
        "tree_names_sha256": sha256_bytes(names_text.encode("utf-8")),
    }
    print(json.dumps(report, indent=2))
    ok_log = report["log50m_bytes"] == 50347177 and report["log50m_sha256"] == LOG_SHA
    ok_tree = report["tree_files"] == 10000 and report["tree_names_sha256"] == TREE_SHA
    if not ok_log or not ok_tree:
        print("CORPUS PIN MISMATCH", file=sys.stderr)
        return 1
    print("CORPUS PINS OK")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
