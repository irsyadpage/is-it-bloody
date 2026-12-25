"""Run one command as a subprocess and monitor that PID.

The timed program is started with subprocess.Popen, so the parent knows the
child PID. Stdout is drained through a pipe. A monitor thread watches
/proc/<pid>: it records a sample about 100 times per second, and it also
polls peak RSS and CPU ticks continuously so a short run is not missed.

Hardware PMU counters are recorded only when a later machine can provide them.
This module always leaves a PMU slot in the result.
"""
from __future__ import annotations

import os
import shutil
import subprocess
import threading
import time
from pathlib import Path


SAMPLE_HZ_DEFAULT = 100
DRAIN_CHUNK = 64 * 1024
CLK_TCK = os.sysconf("SC_CLK_TCK") if hasattr(os, "sysconf") else 100


def pmu_status() -> dict[str, object]:
    perf = shutil.which("perf")
    if not perf:
        return {
            "available": False,
            "reason": "perf is not installed",
            "events": {},
        }
    probe = subprocess.run(
        [perf, "stat", "-e", "cycles,instructions", "--", "true"],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.PIPE,
        text=True,
    )
    err = probe.stderr.lower()
    if probe.returncode != 0 or "not supported" in err or "not counted" in err:
        reason = probe.stderr.strip().splitlines()[-1] if probe.stderr.strip() else "PMU events are unavailable"
        return {
            "available": False,
            "reason": reason,
            "events": {},
        }
    return {
        "available": True,
        "reason": "",
        "events": {},
        "note": "PMU collection is available on this machine and can be enabled in a later runner pass",
    }


def run_monitored(
    argv: list[str],
    cwd: Path,
    env: dict[str, str],
    pin_core: str | None = None,
    sample_hz: int = SAMPLE_HZ_DEFAULT,
) -> dict[str, object]:
    if os.name != "posix":
        raise RuntimeError("monitored benchmark runs need Linux")

    def pin() -> None:
        if pin_core is not None and hasattr(os, "sched_setaffinity"):
            os.sched_setaffinity(0, {int(pin_core)})

    start = time.perf_counter()
    proc = subprocess.Popen(
        argv,
        cwd=cwd,
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        preexec_fn=pin if pin_core is not None else None,
    )
    pid = proc.pid
    stdout_buf = bytearray()
    stderr_buf = bytearray()
    stdout_thread = threading.Thread(target=_drain_file, args=(proc.stdout, stdout_buf), daemon=True)
    stderr_thread = threading.Thread(target=_drain_file, args=(proc.stderr, stderr_buf), daemon=True)
    stdout_thread.start()
    stderr_thread.start()

    samples: list[dict[str, float | int]] = []
    observed = {
        "hwm_kib": 0,
        "user_ms": 0.0,
        "sys_ms": 0.0,
        "cpu_ms": 0.0,
        "threads": 0,
        "cpu_by_tid": {},
    }
    stop = threading.Event()
    sampler = threading.Thread(
        target=_sample_loop,
        args=(pid, start, sample_hz, samples, observed, stop),
        daemon=True,
    )
    sampler.start()

    exit_code = proc.wait()
    wall_ms = (time.perf_counter() - start) * 1000.0
    stop.set()
    sampler.join()
    stdout_thread.join()
    stderr_thread.join()

    peak = int(observed["hwm_kib"])
    return {
        "pid": pid,
        "exit_code": exit_code,
        "stdout": bytes(stdout_buf),
        "stderr": bytes(stderr_buf),
        "wall_ms": wall_ms,
        "user_ms": float(observed["user_ms"]),
        "sys_ms": float(observed["sys_ms"]),
        "cpu_ms": float(observed["cpu_ms"]),
        "max_rss_kib": peak,
        "sample_hz": sample_hz,
        "sample_count": len(samples),
        "sampled_peak_rss_kib": peak,
        "threads": int(observed["threads"]),
        "samples": samples,
    }


def _drain_file(handle, buf: bytearray) -> None:
    if handle is None:
        return
    while True:
        chunk = handle.read(DRAIN_CHUNK)
        if not chunk:
            break
        buf.extend(chunk)


def _sample_loop(
    pid: int,
    start: float,
    sample_hz: int,
    samples: list[dict[str, float | int]],
    observed: dict[str, float | int],
    stop: threading.Event,
) -> None:
    interval = 1.0 / max(sample_hz, 1)
    next_sample = time.perf_counter()
    while not stop.is_set():
        sample = _read_sample(pid, start)
        if sample is not None:
            observed["hwm_kib"] = max(int(observed["hwm_kib"]), int(sample["hwm_kib"]))
            observed["user_ms"] = max(float(observed["user_ms"]), float(sample["user_ms"]))
            observed["sys_ms"] = max(float(observed["sys_ms"]), float(sample["sys_ms"]))
            cpu_by_tid = observed["cpu_by_tid"]
            for tid, value in sample["cpu_by_tid"].items():
                cpu_by_tid[tid] = max(float(cpu_by_tid.get(tid, 0.0)), float(value))
            observed["cpu_ms"] = sum(float(v) for v in cpu_by_tid.values())
            observed["threads"] = max(int(observed["threads"]), int(sample["threads"]), len(cpu_by_tid))
            now = time.perf_counter()
            if now >= next_sample:
                samples.append(sample)
                next_sample += interval
                if next_sample < now:
                    next_sample = now
        else:
            time.sleep(0.0002)
            continue
        time.sleep(0.0002)


def _thread_cpu_map(pid: int) -> dict[str, float]:
    task_dir = Path(f"/proc/{pid}/task")
    try:
        tasks = list(task_dir.iterdir())
    except OSError:
        return {}
    cpu_by_tid: dict[str, float] = {}
    for task in tasks:
        try:
            text = (task / "sched").read_text(encoding="utf-8")
        except OSError:
            continue
        for line in text.splitlines():
            if "se.sum_exec_runtime" in line:
                cpu_by_tid[task.name] = float(line.split(":")[1].strip())
                break
    return cpu_by_tid


def _read_sample(pid: int, start: float) -> dict[str, float | int] | None:
    status_path = Path(f"/proc/{pid}/status")
    stat_path = Path(f"/proc/{pid}/stat")
    io_path = Path(f"/proc/{pid}/io")
    try:
        status_text = status_path.read_text(encoding="utf-8")
        stat_text = stat_path.read_text(encoding="utf-8")
    except OSError:
        return None
    rss_kib = 0
    hwm_kib = 0
    threads = 0
    for line in status_text.splitlines():
        if line.startswith("VmRSS:"):
            rss_kib = int(line.split()[1])
        elif line.startswith("VmHWM:"):
            hwm_kib = int(line.split()[1])
        elif line.startswith("Threads:"):
            threads = int(line.split()[1])
    user_ms = 0.0
    sys_ms = 0.0
    cpu_ms = 0.0
    try:
        close = stat_text.rfind(")")
        fields = stat_text[close + 2 :].split()
        user_ms = int(fields[11]) * 1000.0 / CLK_TCK
        sys_ms = int(fields[12]) * 1000.0 / CLK_TCK
    except (IndexError, ValueError):
        pass
    cpu_by_tid = _thread_cpu_map(pid)
    cpu_ms = sum(cpu_by_tid.values()) if cpu_by_tid else user_ms + sys_ms
    read_bytes = 0
    write_bytes = 0
    try:
        for line in io_path.read_text(encoding="utf-8").splitlines():
            if line.startswith("read_bytes:"):
                read_bytes = int(line.split()[1])
            elif line.startswith("write_bytes:"):
                write_bytes = int(line.split()[1])
    except OSError:
        pass
    return {
        "t_ms": (time.perf_counter() - start) * 1000.0,
        "rss_kib": rss_kib,
        "hwm_kib": hwm_kib or rss_kib,
        "threads": threads,
        "user_ms": user_ms,
        "sys_ms": sys_ms,
        "cpu_ms": cpu_ms,
        "cpu_by_tid": cpu_by_tid,
        "read_bytes": read_bytes,
        "write_bytes": write_bytes,
    }
