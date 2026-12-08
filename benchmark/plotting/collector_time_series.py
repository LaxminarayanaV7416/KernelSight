import argparse
import math
from pathlib import Path

import matplotlib

matplotlib.use("Agg")
import matplotlib.pyplot as plt
import numpy as np
import pandas as pd
from matplotlib.lines import Line2D

from compare_collectors import COLORS, PHASES, READERS, input_paths, nonnegative


HERE = Path(__file__).resolve().parent


def read_capture(collector, path, hz):
    rows = READERS[collector](path, hz)
    if collector == "Below":
        # The comparison reader doesn't need timestamps; this plot does.
        rows["timestamp"] = pd.read_csv(path, usecols=["Timestamp"])["Timestamp"]
    else:
        rows["timestamp"] = rows["epoch" if collector == "atop" else "time"]

    timestamps = nonnegative(rows["timestamp"])
    rows["elapsed"] = timestamps - timestamps.min()
    rows["pid"] = nonnegative(rows["pid"])
    return rows.loc[~rows["exit"] & rows["pid"].gt(0) & rows["elapsed"].notna()]


def plot(captures, phase, label, metric, ylabel, bin_seconds, output, pid=None):
    fig, ax = plt.subplots(figsize=(11, 5))
    handles = []
    plotted = False

    for collector, color in COLORS.items():
        rows = captures.get(collector)
        if rows is not None and pid is not None:
            rows = rows.loc[rows["pid"].eq(pid)]
        valid = None if rows is None else rows[["elapsed", metric]].dropna()
        if valid is None or valid.empty:
            reason = "export missing" if rows is None else "not recorded"
            handles.append(Line2D([], [], color=color, marker="x", linestyle="none",
                                  label=f"{collector} — {reason}"))
            continue

        plotted = True
        first, last = valid["elapsed"].min(), valid["elapsed"].max()
        average = valid[metric].mean()
        if first == last:
            snapshot = f"{collector} — one snapshot"
            if metric == "cpu":
                snapshot += f" ({average:.3g}%)"
            ax.scatter(first, average, color=color, s=60, marker="D", zorder=5, label=snapshot)
        else:
            bins = np.floor(valid["elapsed"] / bin_seconds).astype("int64")
            means = valid.groupby(bins)[metric].mean()
            # Start a new segment after an empty bin rather than bridging gaps.
            segments = means.groupby(np.r_[True, np.diff(means.index) > 1].cumsum())
            for i, (_, segment) in enumerate(segments):
                ax.plot(segment.index * bin_seconds, segment, color=color,
                        linewidth=1.4, marker=".", markersize=4,
                        label=collector if i == 0 else "_nolegend_")
            if metric == "cpu":
                ax.hlines(average, first, last, colors=color, linestyles="--",
                          linewidth=1.3, label=f"{collector} average ({average:.3g}%)")

    if not plotted:
        ax.text(0.5, 0.5, "No usable measurements", transform=ax.transAxes,
                ha="center", va="center", color="0.4")

    scope = f" · PID {pid}" if pid is not None else ""
    ax.set_title(f"{label.replace(chr(10), ' · ')} — {'CPU' if metric == 'cpu' else 'Memory'}{scope}")
    ax.set(xlabel="Seconds since each collector’s first record", ylabel=ylabel)
    ax.set_ylim(bottom=0)
    ax.grid(alpha=0.25)
    recorded, _ = ax.get_legend_handles_labels()
    ax.legend(handles=recorded + handles)
    note = (f"Mean over valid live process samples per {bin_seconds:g} s bin. "
            "Exit records are excluded. Gaps are not filled.")
    if metric == "cpu":
        note += "\nDashed lines show the mean of all valid CPU samples, not the mean of the bins."
    if pid is not None:
        note += "\nMatching numeric PIDs across separate captures need not be the same process."
    fig.text(0.12, 0.025, note, fontsize=9, color="0.35")
    fig.tight_layout(rect=(0, 0.045 * (note.count('\n') + 1) + 0.025, 1, 1))
    suffix = f"_pid_{pid}" if pid is not None else ""
    path = output / f"{phase}_{metric}_over_time{suffix}.png"
    fig.savefig(path, dpi=160)
    plt.close(fig)
    print(f"Wrote {path}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--results", type=Path, default=HERE.parent / "results")
    parser.add_argument("--out-dir", type=Path, default=HERE / "collector_time_series")
    parser.add_argument("--hz", type=float, required=True,
                        help="CLK_TCK on the recording machine")
    parser.add_argument("--bin-seconds", type=float, default=1.0)
    parser.add_argument("--phase", choices=[phase for phase, _ in PHASES],
                        help="plot only this experiment")
    parser.add_argument("--pid", type=int, action="append", default=[],
                        help="also render a separate CPU chart for this PID; repeat as needed")
    args = parser.parse_args()
    if any(pid <= 0 for pid in args.pid):
        parser.error("--pid must be positive")
    if any(not math.isfinite(n) or n <= 0 for n in (args.hz, args.bin_seconds)):
        parser.error("--hz and --bin-seconds must be positive and finite")

    phases = [(phase, label) for phase, label in PHASES
              if args.phase is None or args.phase == phase]
    for phase, label in phases:
        captures = {
            collector: read_capture(collector, path, args.hz)
            for collector, path in input_paths(args.results, phase).items()
            if path.is_file()
        }
        if not captures:
            parser.error(f"No CSV exports for {phase} under {args.results}")
        args.out_dir.mkdir(parents=True, exist_ok=True)
        plot(captures, phase, label, "cpu", "Mean process CPU (% of one logical CPU)",
             args.bin_seconds, args.out_dir)
        plot(captures, phase, label, "rss", "Mean process RSS (MiB)",
             args.bin_seconds, args.out_dir)
        for pid in dict.fromkeys(args.pid):
            plot(captures, phase, label, "cpu", "Mean process CPU (% of one logical CPU)",
                 args.bin_seconds, args.out_dir, pid=pid)


if __name__ == "__main__":
    main()


 # benchmark/plotting/.venv/bin/python benchmark/plotting/collector_time_series.py --hz 100
