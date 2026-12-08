"""Plot KernelInsight exit coverage, receipt timing, and scheduler diagnostics."""

import argparse
from pathlib import Path

import matplotlib

matplotlib.use("Agg")
import matplotlib.pyplot as plt
import numpy as np
import pandas as pd
from matplotlib.ticker import PercentFormatter

from compare_collectors import PHASES, input_paths


HERE = Path(__file__).resolve().parent
KEYS = ["pid", "process_start_time"]
COLUMNS = ["pid", "comm", "cgroup", "time", "process_start_time", "total_cpu_time",
           "runqueue_wait_time", "scheduling_runtime"]


def figure(title, note):
    fig, ax = plt.subplots(figsize=(10, 5.7))
    fig.subplots_adjust(left=0.13, right=0.97, top=0.87, bottom=0.23)
    ax.set_title(title, fontsize=15, pad=14)
    fig.text(0.13, 0.04, note, color="0.3", fontsize=9, linespacing=1.45)
    ax.set_axisbelow(True)
    ax.grid(axis="y", alpha=0.22)
    return fig, ax


def save(fig, directory, name):
    path = directory / f"{name}.png"
    fig.savefig(path, dpi=160)
    plt.close(fig)
    print(f"Wrote {path}")


def coverage(captures, out):
    phases = [(phase, label) for phase, label in PHASES if phase in captures]
    fig, ax = figure("KernelInsight: PID visibility from /proc and TASKSTAT",
                     "PID = distinct numeric ID within one export. Includes background activity.\n"
                     "Exit-only IDs are additional observations, not proof of distinct process lifetimes.")
    x = np.arange(len(phases))
    live_counts, extra_counts = [], []
    for phase, _ in phases:
        rows = captures[phase]
        live_ids = set(rows.loc[~rows["exit"], "pid"])
        exit_ids = set(rows.loc[rows["exit"], "pid"])
        live_counts.append(len(live_ids))
        extra_counts.append(len(exit_ids - live_ids))
    for offset, counts, label, color in [
        (-0.18, live_counts, "Seen in /proc (with or without exit)", "tab:blue"),
        (0.18, extra_counts, "Seen only in TASKSTAT", "tab:orange"),
    ]:
        bars = ax.bar(x + offset, counts, width=0.34, label=label, color=color)
        ax.bar_label(bars, labels=[f"{n:,}" for n in counts], padding=4, fontsize=9)
    ax.set(yscale="symlog", ylabel="Unique PIDs (symlog scale)",
           ylim=(0, max(max(live_counts), max(extra_counts), 1) * 4))
    ax.set_xticks(x, [label for _, label in phases])
    ax.legend(loc="upper left")
    save(fig, out, "01_pid_visibility")


def receipts(exits, capture_origin, command, out):
    times = exits["time"].dropna().to_numpy() - capture_origin
    if not times.size:
        return
    bin_seconds = 0.1
    edges = np.arange(int(np.floor(times.max() / bin_seconds)) + 2) * bin_seconds
    counts, _ = np.histogram(times, bins=edges)
    peak = int(counts.argmax())
    fig, ax = figure(f"KernelInsight: {command} exit receipt burst",
                     "Time comes from the recorded receipt column, not from process start or exact exit time.\n"
                     "Origin is the first PID record in the sudo benchmark export.")
    ax.stairs(counts, edges, fill=True, color="tab:blue", alpha=0.8)
    ax.axvspan(edges[peak], edges[peak + 1], color="tab:orange", alpha=0.35,
               label=f"Peak: {counts[peak]:,} receipts in 100 ms")
    ax.set(xlabel="Seconds since first PID record", ylabel="Exit receipts per 100 ms", xlim=(0, edges[-1]))
    ax.legend()
    save(fig, out, "02_benchmark_receipt_burst")
    print(f"Receipt peak: {counts[peak]:,} in {edges[peak]:.1f}–{edges[peak + 1]:.1f} s")


def distribution(series, divisor, title, xlabel, note, filename, out):
    values = series[series.ge(0) & np.isfinite(series)].to_numpy() / divisor
    if not values.size:
        return
    x, counts = np.unique(values, return_counts=True)
    cdf = counts.cumsum() / values.size
    p50, p95 = np.percentile(values, [50, 95])
    fig, ax = figure(title, note)
    ax.step(np.r_[0, x], np.r_[0, cdf], where="post", color="tab:blue", linewidth=2,
            label=f"{values.size:,} exit records")
    ax.axvline(p50, linestyle="--", color="tab:green", label=f"Median: {p50:.3g} ms")
    ax.axvline(p95, linestyle=":", color="tab:orange", label=f"95th percentile: {p95:.3g} ms")
    ax.set_xscale("symlog", linthresh=0.1)
    ax.set(xlabel=xlabel + " (ms; symlog scale)", ylabel="Share of exit records at or below",
           xlim=(0, max(float(x[-1]) * 1.08, 0.1)), ylim=(0, 1.05))
    ax.yaxis.set_major_formatter(PercentFormatter(1))
    ax.legend(loc="lower right")
    save(fig, out, filename)
    print(f"{xlabel}: median {p50:.3g} ms; p95 {p95:.3g} ms; {counts[0] if x[0] == 0 else 0:,} zero values")


def compile_wait(rows, out):
    live = rows.loc[~rows["exit"]].dropna(subset=["time", "process_start_time"]).copy()
    live = live.sort_values("time").drop_duplicates(KEYS + ["time"], keep="last")
    groups = live.groupby(KEYS, sort=False)
    wait = groups["runqueue_wait_time"].diff()
    runtime = groups["scheduling_runtime"].diff()
    dt = groups["time"].diff()
    # Skip intervals spanning a visible command change or a counter reset.
    valid = (dt.gt(0) & wait.ge(0) & runtime.ge(0) & live["comm"].eq(groups["comm"].shift()))
    totals = (pd.DataFrame({"command": live["comm"], "wait": wait.where(valid),
                            "runtime": runtime.where(valid)})
              .dropna().groupby("command")[["wait", "runtime"]].sum() / 1e9)
    top = totals[totals["wait"].gt(0)].nlargest(10, "wait").iloc[::-1]
    if top.empty:
        return
    fig, ax = figure("KernelInsight: commands with most observed run-queue wait during compilation",
                     "Sudo kernel compilation capture. Sums of /proc schedstat deltas across sampled PID intervals.\n"
                     "Short-lived or unsampled intervals are not represented; background commands may appear.")
    y = np.arange(len(top))
    ax.barh(y - 0.18, top["wait"], height=0.34, label="Runnable, waiting for CPU", color="tab:orange")
    ax.barh(y + 0.18, top["runtime"], height=0.34, label="Running on CPU", color="tab:blue")
    ax.set_yticks(y, top.index)
    ax.set(xlabel="Accumulated seconds across sampled intervals", ylabel="Recorded command")
    ax.legend()
    ax.grid(False, axis="y")
    ax.grid(axis="x", alpha=0.22)
    save(fig, out, "05_compile_scheduler_wait_by_command")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--results", type=Path, default=HERE.parent / "results")
    parser.add_argument("--out-dir", type=Path, default=HERE / "plots" / "kernelinsight_extra")
    parser.add_argument("--benchmark-comm", default="simulate.exe")
    args = parser.parse_args()
    captures = {}
    for phase, _ in PHASES:
        path = input_paths(args.results, phase)["KernelInsight"]
        if path.is_file():
            rows = pd.read_csv(path, usecols=COLUMNS)
            rows = rows.loc[rows["pid"].gt(0)].copy()
            rows["comm"] = rows["comm"].str.strip()
            rows["exit"] = rows["cgroup"].eq("TASKSTAT")
            captures[phase] = rows
    if not captures:
        parser.error(f"No KernelInsight CSV exports under {args.results}")
    args.out_dir.mkdir(parents=True, exist_ok=True)
    coverage(captures, args.out_dir)
    if "sudo_benchmark" in captures:
        rows = captures["sudo_benchmark"]
        exits = rows.loc[rows["exit"] & rows["comm"].eq(args.benchmark_comm)]
        if exits.empty:
            print(f"No TASKSTAT exits for {args.benchmark_comm}; skipped benchmark detail plots")
        else:
            receipts(exits, rows["time"].min(), args.benchmark_comm, args.out_dir)
            distribution(exits["total_cpu_time"], 1_000, f"{args.benchmark_comm}: CPU time at exit",
                         "Lifetime CPU time", "TASKSTAT user + system CPU; stored in microseconds.\n"
                         "Zero counters are shown as recorded. CPU time is not wall-clock lifetime.",
                         "03_benchmark_exit_cpu_distribution", args.out_dir)
            distribution(exits["runqueue_wait_time"], 1_000_000, f"{args.benchmark_comm}: CPU scheduling delay",
                         "Lifetime runnable wait", "TASKSTAT cpu_delay_total; stored in nanoseconds.\n"
                         "Zeros are as recorded; the export does not distinguish zero delay from unavailable accounting.",
                         "04_benchmark_exit_wait_distribution", args.out_dir)
    if "sudo_linux" in captures:
        compile_wait(captures["sudo_linux"], args.out_dir)


if __name__ == "__main__":
    main()
