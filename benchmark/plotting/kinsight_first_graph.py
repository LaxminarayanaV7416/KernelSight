import argparse
import math
from pathlib import Path

import matplotlib

matplotlib.use("Agg")
import matplotlib.pyplot as plt
import numpy as np
import pyarrow.dataset as ds


HERE = Path(__file__).resolve().parent
KEYS = ["pid", "process_start_time"]


def parquet(folder, columns):
    parts = sorted(str(path) for path in folder.glob("*.parquet"))
    if not parts:
        return None
    return ds.dataset(parts, format="parquet").to_table(columns=columns).to_pandas()


def prepare(rows, hz, t0):
    taskstat = rows["cgroup"].eq("TASKSTAT")
    exits = rows.loc[taskstat].copy()
    exits["elapsed"] = exits["time"] - t0
    exits["cpu_s"] = exits["total_cpu_time"] / 1_000_000

    live = rows.loc[~taskstat].copy()
    live["elapsed"] = live["time"] - t0
    live["start"] = live["process_start_time"] / hz - t0
    live["cpu_s"] = live["total_cpu_time"] / hz
    live["rss_mib"] = live["resident_set_size"] / 1024
    # CLOCK_MONOTONIC_COARSE can give multiple samples the same timestamp.
    live = live.sort_values(["time", "cpu_s"]).drop_duplicates(KEYS + ["time"], keep="last")
    groups = live.groupby(KEYS, sort=False)
    dt = groups["time"].diff()
    dcpu = groups["cpu_s"].diff()
    valid = dt.gt(0) & dcpu.ge(0)
    live["cpu_pct"] = 100 * dcpu.where(valid) / dt.where(valid)
    live["cpu_observed"] = dcpu.where(valid, 0)
    return exits, live


def finish_panel(ax, xlabel, ylabel):
    ax.set(xlabel=xlabel, ylabel=ylabel)
    ax.grid(alpha=0.23)
    if ax.get_legend_handles_labels()[0]:
        ax.legend(fontsize="small")
    elif not ax.has_data():
        ax.text(0.5, 0.5, "No matching data", transform=ax.transAxes,
                ha="center", va="center", color="0.4")


def plot(rows, host, args, t0):
    exits, live = prepare(rows, args.hz, t0)
    first = live.drop_duplicates(KEYS, keep="first")
    last = live.drop_duplicates(KEYS, keep="last")
    new = first[first["start"].ge(0)]
    stops = last[last["start"].ge(0)]
    bin_s = args.bin_ms / 1000
    duration = max(rows["time"].max() - t0, bin_s)
    if duration / bin_s > 200_000:
        raise ValueError("Too many time bins; increase --bin-ms")
    edges = np.arange(math.ceil(duration / bin_s) + 1) * bin_s
    # Both receipt series use the recorded time column, not /proc start ticks.
    receipt_series = [
        (exits["elapsed"], "TASKSTAT exit receipts", "tab:orange"),
        (first["elapsed"], "First /proc samples", "tab:blue"),
    ]
    x_time = "Seconds since first sample in capture"
    fig, axes = plt.subplots(5, 2, figsize=(16, 17), layout="constrained")
    rate, cumulative, starts, delay, exit_cpu, start_cpu, cpu, rss, total_cpu, system = axes.flat

    peak = 0
    for times, label, color in receipt_series:
        if times.empty:
            continue
        counts, _ = np.histogram(times, bins=edges)
        rate.stairs(counts, edges, label=label, color=color)
        cumulative.stairs(counts.cumsum(), edges, label=label, color=color, baseline=None)
        if color == "tab:orange":
            peak = counts.max()
    rate.set_title("Receipt burst (recorded time column)")
    cumulative.set_title("Cumulative receipts (each series counted separately)")
    finish_panel(rate, x_time, f"Records per {args.bin_ms:g} ms")
    finish_panel(cumulative, x_time, "Records")

    if not new.empty:
        counts, _ = np.histogram(new["start"], bins=edges)
        starts.stairs(counts, edges, color="tab:green")
        lag_ms = (new["elapsed"] - new["start"]) * 1000
        delay.hist(lag_ms, bins=40, color="tab:blue")
    starts.set_title("Kernel start times of sampled PIDs (during capture)")
    delay.set_title("Kernel start → first /proc sample (not fork notification latency)")
    finish_panel(starts, x_time, f"Starts per {args.bin_ms:g} ms")
    finish_panel(delay, "Delay (ms; clocks assumed aligned)", "Processes")

    if not exits.empty:
        exit_cpu.scatter(exits["elapsed"], exits["cpu_s"] * 1000,
                         s=2, alpha=0.2, linewidths=0, color="tab:orange", rasterized=True)
        exit_cpu.set_yscale("symlog", linthresh=1)
    if not stops.empty:
        start_cpu.scatter(stops["start"], stops["cpu_s"] * 1000,
                          s=7, alpha=0.55, linewidths=0, color="tab:green", rasterized=True)
        start_cpu.set_yscale("symlog", linthresh=10)
    exit_cpu.set_title("TASKSTAT CPU time by receipt time (per task)")
    start_cpu.set_title("CPU at last /proc sample, plotted at kernel start")
    finish_panel(exit_cpu, x_time, "Total CPU (ms; symlog)")
    finish_panel(start_cpu, x_time, "Total CPU (ms; symlog)")

    scores = live.groupby(KEYS, sort=False)[["cpu_observed", "cpu_s"]].agg(
        {"cpu_observed": "sum", "cpu_s": "max"}
    )
    top = scores.nlargest(args.top, ["cpu_observed", "cpu_s"]).index
    groups = live.groupby(KEYS, sort=False)
    for key in top:
        samples = groups.get_group(key)
        label = f"{samples['comm'].iloc[-1]} ({key[0]})"
        for ax, column in [(cpu, "cpu_pct"), (rss, "rss_mib"), (total_cpu, "cpu_s")]:
            if samples[column].notna().any():
                ax.plot(samples["elapsed"], samples[column], marker=".", markersize=3,
                        linewidth=1, label=label)
    cpu.set_title(f"Per-process CPU utilization (top {args.top})")
    rss.set_title(f"Per-process resident memory (top {args.top})")
    total_cpu.set_title(f"Per-process cumulative CPU time (top {args.top})")
    finish_panel(cpu, x_time, "% (100% = one logical CPU)")
    finish_panel(rss, x_time, "RSS (MiB)")
    finish_panel(total_cpu, x_time, "CPU seconds")
    if host is not None and not host.empty:
        host = host.sort_values("time")
        system.plot(host["time"] - t0, host["cpu_pct"], ".-", label="Host CPU")
        system.plot(host["time"] - t0, host["ram_pct"], ".-", label="Host RAM used")
    system.set_title("Host CPU and RAM utilization")
    finish_panel(system, x_time, "%")
    capture_end = edges[-1]
    if host is not None and not host.empty:
        capture_end = max(capture_end, host["time"].max() - t0)
    for ax in (rate, cumulative, starts, exit_cpu, start_cpu, cpu, rss, total_cpu, system):
        ax.set_xlim(0, capture_end)

    scope = ", ".join(args.comm) if args.comm else "All commands"
    fig.suptitle(f"{scope} | {len(exits):,} TASKSTAT receipts | {len(first):,} sampled process lifetimes",
                 fontsize=15)
    args.out.parent.mkdir(parents=True, exist_ok=True)
    fig.savefig(args.out, dpi=150)
    plt.close(fig)
    print(f"Wrote {args.out}")
    print(f"{len(exits):,} TASKSTAT receipts; peak {peak:,} per {args.bin_ms:g} ms bin")
    if not exits.empty:
        print(f"TASKSTAT receipt window: {exits['elapsed'].min():.3f}–"
              f"{exits['elapsed'].max():.3f} s after capture origin")
    print(f"{len(first):,} sampled process lifetimes; {len(new):,} kernel starts during capture")


def main():
    parser = argparse.ArgumentParser(description="Plot kinsight benchmark Parquet metrics")
    parser.add_argument("--results", type=Path, default=HERE.parent / "results")
    parser.add_argument("--hz", type=float, required=True,
                        help="getconf CLK_TCK from the machine that recorded the data")
    parser.add_argument("--bin-ms", type=float, default=100, help="receipt/creation bin width in ms")
    parser.add_argument("--top", type=int, default=10, help="number of per-process detail traces")
    parser.add_argument("--pid", type=int, action="append", help="PID filter; repeat to add PIDs")
    parser.add_argument("--comm", action="append", help="exact command filter; repeat to add commands")
    parser.add_argument("--out", type=Path, default=HERE / "process_metrics.png")
    args = parser.parse_args()
    if any(not math.isfinite(x) or x <= 0 for x in (args.hz, args.bin_ms)) or args.top < 1:
        parser.error("--hz, --bin-ms and --top must be positive")

    pids = parquet(args.results / "pids", [
        "time", "pid", "comm", "cgroup", "process_start_time", "total_cpu_time", "resident_set_size",
    ])
    if pids is None or pids.empty:
        parser.error(f"No PID samples under {args.results / 'pids'}")
    host = parquet(args.results / "system_wide", {
        "time": ds.field("time"),
        "cpu_pct": ds.field("cpu_metrics", "cpu_utilization_percentage"),
        "ram_pct": ds.field("memory_metrics", "ram_usage_percentage"),
    })
    t0 = pids["time"].min()
    if host is not None and not host.empty:
        t0 = min(t0, host["time"].min())
    pids["comm"] = pids["comm"].str.strip()
    if args.pid:
        pids = pids[pids["pid"].isin(args.pid)]
    if args.comm:
        pids = pids[pids["comm"].isin(args.comm)]
    if pids.empty:
        parser.error("No samples match the requested filters")
    try:
        plot(pids, host, args, t0)
    except ValueError as exc:
        parser.error(str(exc))


if __name__ == "__main__":
    main()
