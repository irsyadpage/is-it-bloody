"""Summary statistics for repeated benchmark measurements."""
from __future__ import annotations

import math
import statistics


def summarize(values: list[float]) -> dict[str, float | int | None]:
    if not values:
        return {
            "n": 0,
            "mean": None,
            "stdev": None,
            "min": None,
            "max": None,
        }
    mean = statistics.fmean(values)
    stdev = statistics.stdev(values) if len(values) >= 2 else 0.0
    return {
        "n": len(values),
        "mean": mean,
        "stdev": stdev,
        "min": min(values),
        "max": max(values),
    }


def format_mean_stdev(summary: dict[str, float | int | None], digits: int = 3) -> str:
    mean = summary.get("mean")
    stdev = summary.get("stdev")
    if mean is None or stdev is None:
        return ""
    if isinstance(mean, float) and (math.isnan(mean) or math.isnan(float(stdev))):
        return ""
    return f"{float(mean):.{digits}f} ± {float(stdev):.{digits}f}"
