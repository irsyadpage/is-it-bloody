#!/usr/bin/env python3
"""Check a completed lane against its rival, then time that lane's workloads.

Only the bgrep lane is implemented today. Later Blood tools will add their
own workloads under bench/<tool>/ and reuse this runner.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import shutil
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BENCH = Path(__file__).resolve().parent


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--tool", default="bgrep", help="CLI-suite lane to run")
    parser.add_argument("--corpus", default=str(ROOT / "bench" / "corpus"))
    parser.add_argument("--compiler", default=str(ROOT / "bench" / "compiler"))
    parser.add_argument("--bgrep-rs", default=str(ROOT / "target" / "release" / "bgrep-rs"))
    parser.add_argument("--rg", default="rg")
    parser.add_argument("--rg-v3", default="")
    parser.add_argument("--bgrep", default="bgrep")
    parser.add_argument("--hyperfine", default="hyperfine")
    parser.add_argument("--runs", type=int, default=10)
    parser.add_argument("--warmup", type=int, default=3)
    parser.add_argument("--out", default=str(ROOT / "bench" / "out"))
    parser.add_argument("--parity-only", action="store_true")
    return parser.parse_args()


def which(name: str) -> str | None:
    path = Path(name)
    if path.exists():
        return str(path)
    return shutil.which(name)


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sort_stdout(data: bytes) -> bytes:
    if not data:
        return data
    trailing = data.endswith(b"\n")
    lines = data.split(b"\n")
    if trailing and lines and lines[-1] == b"":
        lines = lines[:-1]
    lines.sort()
    out = b"\n".join(lines)
    if trailing:
        out += b"\n"
    return out


def run_capture(argv: list[str], cwd: Path) -> tuple[int, bytes, bytes]:
    env = os.environ.copy()
    env["LC_ALL"] = "C"
    env["LANG"] = "C"
    proc = subprocess.run(argv, cwd=cwd, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    return proc.returncode, proc.stdout, proc.stderr


def candidate_argv(binary: str, extra: list[str], args: list[str], pin: str | None) -> list[str]:
    argv = [binary, *extra, *args]
    if pin and shutil.which("taskset"):
        argv = ["taskset", "-c", pin, *argv]
    return argv


def prepare_workdir(corpus: Path, compiler: Path, work: Path) -> None:
    work.mkdir(parents=True, exist_ok=True)
    corpus_link = work / "corpus"
    compiler_link = work / "compiler"
    for link, target in ((corpus_link, corpus), (compiler_link, compiler)):
        if link.exists() or link.is_symlink():
            if link.is_symlink() or link.is_file():
                link.unlink()
            else:
                continue
        try:
            link.symlink_to(target, target_is_directory=True)
        except OSError:
            if target.is_dir():
                shutil.copytree(target, link, dirs_exist_ok=True)


def write_markdown(path: Path, rows: list[dict], binaries: list[str]) -> None:
    header = "| Workload | " + " | ".join(binaries) + " |"
    sep = "|---|" + "|".join(["---:"] * len(binaries)) + "|"
    lines = [
        "# Benchmark results",
        "",
        "Median milliseconds. A row is listed only after stdout matched ripgrep.",
        "",
        header,
        sep,
    ]
    for row in rows:
        cells = []
        for name in binaries:
            value = row["median_ms"].get(name)
            cells.append("" if value is None else f"{value:.3f}")
        lines.append("| " + row["id"] + " | " + " | ".join(cells) + " |")
    path.write_text("\n".join(lines) + "\n", encoding="utf-8")


def main() -> int:
    args = parse_args()
    corpus = Path(args.corpus).resolve()
    compiler = Path(args.compiler).resolve()
    out_dir = Path(args.out).resolve()
    work = out_dir / "work"
    out_dir.mkdir(parents=True, exist_ok=True)

    if args.tool != "bgrep":
        print(
            f"lane {args.tool!r} is not implemented yet; only bgrep can be run",
            file=sys.stderr,
        )
        return 2

    if not (corpus / "log50m.txt").exists() or not (corpus / "tree").exists():
        print(f"corpus is missing under {corpus}; run python3 bench/gen_corpus.py {corpus}", file=sys.stderr)
        return 2
    if not compiler.exists():
        print(f"compiler tree is missing: {compiler}", file=sys.stderr)
        return 2

    binaries: list[tuple[str, str, list[str]]] = []
    rg = which(args.rg)
    bgrep_rs = which(args.bgrep_rs)
    if not rg or not bgrep_rs:
        print("need both rg and bgrep-rs", file=sys.stderr)
        return 2
    binaries.append(("rg", rg, ["--no-config"]))
    binaries.append(("bgrep-rs", bgrep_rs, []))
    if args.rg_v3:
        rg_v3 = which(args.rg_v3)
        if not rg_v3:
            print(f"rg-v3 not found: {args.rg_v3}", file=sys.stderr)
            return 2
        binaries.append(("rg-v3", rg_v3, ["--no-config"]))
    if args.bgrep:
        bgrep = which(args.bgrep)
        if bgrep:
            binaries.append(("bgrep", bgrep, []))
        else:
            print("Blood bgrep not found; continuing without it")

    workloads_path = BENCH / args.tool / "workloads.json"
    if not workloads_path.exists():
        print(f"workloads are missing: {workloads_path}", file=sys.stderr)
        return 2

    prepare_workdir(corpus, compiler, work)
    suite = json.loads(workloads_path.read_text(encoding="utf-8"))
    report = {
        "generated_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "tool": args.tool,
        "corpus": str(corpus),
        "compiler": str(compiler),
        "parity_against": "rg",
        "workloads": [],
    }

    all_ok = True
    for workload in suite["workloads"]:
        print(f"== {workload['id']}: {workload['summary']}")
        baseline = None
        parity_rows = []
        for name, binary, extra in binaries:
            argv = candidate_argv(binary, extra, workload["args"], workload["pin_core"])
            rc, stdout, stderr = run_capture(argv, work)
            compared = sort_stdout(stdout) if workload["verify_sort"] else stdout
            digest = sha256_bytes(compared)
            row = {
                "name": name,
                "exit_code": rc,
                "stdout_sha256": digest,
                "stdout_bytes": len(stdout),
            }
            if baseline is None:
                baseline = row
                row["parity"] = "baseline"
                ok = True
            else:
                ok = rc == baseline["exit_code"] and digest == baseline["stdout_sha256"]
                row["parity"] = "pass" if ok else "fail"
            if not ok:
                all_ok = False
                print(f"  {name}: FAIL exit={rc} sha256={digest}")
                if stderr:
                    print(stderr[:300].decode("utf-8", "replace"))
            else:
                print(f"  {name}: parity ok")
            parity_rows.append(row)

        item = {
            "id": workload["id"],
            "summary": workload["summary"],
            "parity": parity_rows,
            "parity_ok": all(r["parity"] in ("baseline", "pass") for r in parity_rows),
            "median_ms": {},
        }
        if not item["parity_ok"]:
            report["workloads"].append(item)
            continue
        if args.parity_only:
            report["workloads"].append(item)
            continue

        hyperfine = which(args.hyperfine)
        if not hyperfine:
            print("hyperfine not found; parity passed, timings skipped", file=sys.stderr)
            report["workloads"].append(item)
            all_ok = False
            continue

        export = out_dir / f"hyperfine-{workload['id']}.json"
        cmd = [
            hyperfine,
            "--warmup",
            str(args.warmup),
            "--runs",
            str(args.runs),
            "--output",
            "pipe",
            "--style",
            "none",
            "--export-json",
            str(export),
        ]
        for name, binary, extra in binaries:
            argv = candidate_argv(binary, extra, workload["args"], workload["pin_core"])
            cmd.extend(["--command-name", name, " ".join(sh_quote(part) for part in argv)])
        env = os.environ.copy()
        env["LC_ALL"] = "C"
        proc = subprocess.run(cmd, cwd=work, env=env)
        if proc.returncode != 0 or not export.exists():
            print(f"  timing failed for {workload['id']}", file=sys.stderr)
            all_ok = False
            report["workloads"].append(item)
            continue
        data = json.loads(export.read_text(encoding="utf-8"))
        for result in data.get("results", []):
            name = result.get("command_name") or result.get("name")
            median = result.get("median")
            if median is None:
                median = (result.get("summary") or {}).get("time_wall_clock", {}).get("median")
            if name and median is not None:
                item["median_ms"][name] = median * 1000.0
                print(f"  {name}: {median * 1000.0:.3f} ms")
        report["workloads"].append(item)

    report["all_parity_ok"] = all(w["parity_ok"] for w in report["workloads"])
    (out_dir / "results.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    write_markdown(out_dir / "results.md", report["workloads"], [name for name, _, _ in binaries])
    print(f"wrote {out_dir / 'results.json'}")
    return 0 if all_ok and report["all_parity_ok"] else 1


def sh_quote(value: str) -> str:
    return "'" + value.replace("'", "'\"'\"'") + "'"


if __name__ == "__main__":
    raise SystemExit(main())
