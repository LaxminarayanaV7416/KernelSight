"""Compare the four experiments exported by KernelInsight, atop, and Below."""

import argparse
import csv
import math
from pathlib import Path

import matplotlib

matplotlib.use("Agg")
import matplotlib.pyplot as plt
import numpy as np
import pandas as pd
from matplotlib.patches import Patch


HERE = Path(__file__).resolve().parent
PHASES = (
    ("no_sudo_benchmark", "100k benchmark\nNo sudo"),
    ("no_sudo_linux", "Kernel compilation\nNo sudo"),
    ("sudo_benchmark", "100k benchmark\nSudo"),
    ("sudo_linux", "Kernel compilation\nSudo"),
)
COLORS = {"KernelInsight": "tab:blue", "atop": "tab:orange", "Below": "tab:green"}
NA = ["?", "null", "NULL", "-"]


def input_paths(root, phase):
    atop_phase = "no_sudo_bench" if phase == "no_sudo_benchmark" else phase
    below_name = "sudo_benchmark_below" if phase == "sudo_benchmark" else phase
    return {
        "KernelInsight": root / "kernelinsight" / f"{phase}_kernelinsight_pids.csv",
        "atop": root / "atop" / f"{atop_phase}_atop.csv",
        "Below": root / "below" / f"{below_name}.csv",
    }


def nonnegative(series):
    series = pd.to_numeric(series, errors="coerce")
    return series.where(np.isfinite(series) & series.ge(0))


def kernelinsight(path, hz):
    rows = pd.read_csv(path, na_values=NA, usecols=[
        "pid", "comm", "cgroup", "time", "process_start_time", "total_cpu_time",
        "resident_set_size",
    ])
    rows["exit"] = rows["cgroup"].eq("TASKSTAT")
    live = rows.loc[~rows["exit"]].copy()
    live["ticks"] = nonnegative(live["total_cpu_time"])
    keys = ["pid", "process_start_time"]
    live = live.sort_values(["time", "ticks"]).drop_duplicates(keys + ["time"], keep="last")
    by_process = live.groupby(keys, sort=False)
    dt = by_process["time"].diff()
    ticks = by_process["ticks"].diff()
    # TASKSTAT totals are lifetime microseconds, not interval utilization or RSS.
    rows["cpu"] = (100 * ticks / (hz * dt)).where(dt.gt(0) & ticks.ge(0))
    rows["rss"] = nonnegative(rows["resident_set_size"]).where(~rows["exit"]) / 1024
    return rows


def atop(path, hz):
    # In these exports PRC appends an eleventh field beyond the CSV header.
    # Its `cpu=` token is the processor ID, not utilization.
    records = []
    with path.open(newline="") as file:
        for row in csv.reader(file):
            if not row or row[0] != "PRC":
                continue
            if len(row) < 10:
                raise ValueError(f"Malformed PRC row in {path}: {row}")
            details = dict(token.split("=", 1) for field in row[9:]
                           for token in field.split(";") if "=" in token)
            records.append((row[1], row[2], row[5], row[6], row[7], row[8] == "E",
                            details.get("utime"), details.get("stime")))
    rows = pd.DataFrame(records, columns=["host", "epoch", "interval", "pid", "comm", "exit",
                                          "utime", "stime"])
    epoch = nonnegative(rows["epoch"])
    interval = nonnegative(rows["interval"])
    ticks = nonnegative(rows["utime"]) + nonnegative(rows["stime"])
    # The first report per host covers time since boot, not the experiment interval.
    valid = epoch.gt(epoch.groupby(rows["host"]).transform("min")) & interval.gt(0)
    rows["cpu"] = 100 * ticks.where(valid & ~rows["exit"]) / (hz * interval.where(interval.gt(0)))
    rows["rss"] = np.nan  # PRC only; there are no process memory records in these CSVs.
    return rows


def below(path, _hz):
    rows = pd.read_csv(path, na_values=NA, usecols=["Pid", "Comm", "State", "CPU", "RSS"],
                       dtype={"CPU": "string", "RSS": "string"})
    rows = rows.rename(columns={"Pid": "pid", "Comm": "comm"})
    rows["exit"] = rows["State"].eq("DEAD")
    rows["cpu"] = nonnegative(rows["CPU"].astype("string").str.strip().str.removesuffix("%"))
    size = rows["RSS"].astype("string").str.strip().str.upper().str.extract(
        r"^([0-9]+(?:\.[0-9]+)?)\s*([KMGT]?I?B)$"
    )
    # Below's renderer uses powers of 1024 even for labels such as KB and MB.
    power = size[1].str.replace("I", "", regex=False).map({"B": 0, "KB": 1, "MB": 2, "GB": 3, "TB": 4})
    rows["rss"] = nonnegative(size[0]) * 1024.0 ** (power - 2)
    return rows


READERS = {"KernelInsight": kernelinsight, "atop": atop, "Below": below}


def summarize(path, collector, hz, workload):
    if not path.is_file():
        return {}
    rows = READERS[collector](path, hz)
    rows["pid"] = nonnegative(rows["pid"])
    rows = rows.loc[rows["pid"].gt(0)]
    matches = rows["comm"].astype("string").str.strip().eq(workload)
    live = rows.loc[~rows["exit"]]
    result = {
        "pids": rows["pid"].nunique(),
        "live_pids": live["pid"].nunique(),
        "exit_pids": rows.loc[rows["exit"], "pid"].nunique(),
        "benchmark_pids": rows.loc[matches, "pid"].nunique(),
        "live_rows": len(live),
        "exit_rows_excluded_from_utilization": int(rows["exit"].sum()),
    }
    for metric in ("cpu", "rss"):
        valid = live[metric].dropna()
        result[metric] = valid.mean() if not valid.empty else None
        result[f"{metric}_recorded"] = len(valid)
        result[f"{metric}_missing"] = len(live) - len(valid)
    return result


def draw(summary, phases, metric, title, ylabel, note, path):
    fig, ax = plt.subplots(figsize=(12, 5.8))
    fig.subplots_adjust(left=0.1, right=0.98, bottom=0.23, top=0.83)
    fig.suptitle(title, fontsize=16, y=0.97)
    fig.text(0.1, 0.045, note, fontsize=9, color="0.3", linespacing=1.5)
    x = np.arange(len(phases))
    width = 0.23
    is_count = metric in {"pids", "benchmark_pids"}
    if is_count:
        ax.set_yscale("symlog", linthresh=10)
    max_value = 0
    for i, (collector, color) in enumerate(COLORS.items()):
        offset = (i - 1) * width

        for j, (phase, _) in enumerate(phases):
            entry = summary[phase, collector]
            value = entry.get(metric)
            pos = x[j] + offset
            if value is None:
                # Position the missing symbol in axes coordinates, not at a data value of zero.
                ax.plot(pos, 0.07, "x", color=color, transform=ax.get_xaxis_transform(), markersize=8)
                ax.text(pos, 0.11, "Not\nrecorded", ha="center", va="bottom", color=color,
                        transform=ax.get_xaxis_transform(), fontsize=8)
                continue
            max_value = max(max_value, value)
            ax.bar(pos, value, width * 0.88, color=color)
            if value == 0:
                ax.plot(pos, 0, "o", color=color, markersize=4, clip_on=False)
            label = f"{value:,}" if is_count else f"{value:.3g}"
            if not is_count and entry[f"{metric}_missing"]:
                label += f"\n{entry[f'{metric}_missing']:,} missing"
            ax.annotate(label, (pos, value), xytext=(0, 4), textcoords="offset points",
                        ha="center", va="bottom", fontsize=8)
    ax.set_ylim(0, max(max_value, 1) * (3 if is_count else 1.3))
    ax.set_xticks(x, [label for _, label in phases])
    ax.set_xlim(-0.55, len(phases) - 0.45)
    ax.set_ylabel(ylabel)
    ax.grid(axis="y", alpha=0.25)
    ax.set_axisbelow(True)
    handles = [Patch(facecolor=color, label=collector) for collector, color in COLORS.items()]
    ax.legend(handles=handles, loc="lower center", bbox_to_anchor=(0.5, 1.01), ncols=3, frameon=False)
    fig.savefig(path, dpi=160)
    plt.close(fig)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--results", type=Path, default=HERE.parent / "results")
    parser.add_argument("--out-dir", type=Path, default=HERE / "collector_comparison")
    parser.add_argument("--hz", type=float, required=True, help="CLK_TCK on the recording machine")
    parser.add_argument("--benchmark-comm", default="simulate.exe")
    args = parser.parse_args()
    if not math.isfinite(args.hz) or args.hz <= 0:
        parser.error("--hz must be positive and finite")

    summary = {}
    for phase, _ in PHASES:
        for collector, path in input_paths(args.results, phase).items():
            row = summarize(path, collector, args.hz, args.benchmark_comm)
            if not row:
                print(f"Not recorded: input file missing: {path}")
            summary[phase, collector] = row
    if not any(summary.values()):
        parser.error(f"No experiment CSV files found under {args.results}")
    args.out_dir.mkdir(parents=True, exist_ok=True)
    plots = [
        ("pids", PHASES, "Processes detected per experiment", "Unique PIDs (symlog scale)",
         "Counts include live samples and exit records, deduplicated by numeric PID within each export.\n"
         "Includes background activity; collectors may cover different windows. PID reuse is counted once."),
        ("cpu", PHASES, "Per-process CPU utilization by collector", "Mean CPU utilization (% of one logical CPU)",
         "Mean over valid live process samples, not host utilization. Exit rows are excluded.\n"
         "Missing includes unavailable fields or no usable interval; atop’s initial since-boot sample is excluded."),
        ("rss", PHASES, "Per-process resident memory by collector", "Mean RSS per live process sample (MiB)",
         "Mean over valid live RSS measurements, not total RAM usage. Exit rows are excluded.\n"
         "atop’s process CPU (PRC) CSV exports contain no per-process memory data."),
        ("benchmark_pids", PHASES[::2], f"Benchmark detections: {args.benchmark_comm}",
         "Unique matching PIDs (symlog scale)",
         "Exact command-name match among both live and exit rows. Zero means no matching PID in the export."),
    ]
    filenames = {"pids": "processes_detected", "cpu": "cpu_utilization", "rss": "memory_utilization",
                 "benchmark_pids": "benchmark_processes_detected"}
    for metric, phases, title, ylabel, note in plots:
        draw(summary, phases, metric, title, ylabel, note, args.out_dir / f"{filenames[metric]}.png")

    with (args.out_dir / "summary.csv").open("w", newline="") as file:
        columns = ["phase", "collector", "pids", "live_pids", "exit_pids", "benchmark_pids", "live_rows",
                   "exit_rows_excluded_from_utilization", "cpu", "cpu_recorded", "cpu_missing",
                   "rss", "rss_recorded", "rss_missing"]
        writer = csv.DictWriter(file, fieldnames=columns)
        writer.writeheader()
        for (phase, collector), row in summary.items():
            writer.writerow({"phase": phase, "collector": collector, **row})
    print(f"Wrote {len(plots)} PNGs and summary.csv to {args.out_dir}")


if __name__ == "__main__":
    main()
