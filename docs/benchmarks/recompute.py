#!/usr/bin/env python3
# SPDX-License-Identifier: LGPL-3.0-or-later
"""Recompute the historical HEVC and libheif comparisons from anonymous timings."""

import argparse
import csv
from collections import defaultdict
from itertools import permutations, product
from pathlib import Path
from statistics import geometric_mean, median

HERE = Path(__file__).resolve().parent
LIBRARIES = ("v1.1.3", "d02c354", "86302fb")
CASES = tuple(product(("A", "D"), ("ARM64", "x86-64")))
PHOTOS = [f"P{i:02}" for i in range(1, 22)]
FOLLOW_UP = ["P03", "P09", "P18", "P19"]
ARM_ONLY = ["P01", "P13", "P17"]


def read(filename, expected):
    # Preserve the order of the three measurements within each round.
    runs = defaultdict(lambda: defaultdict(dict))
    with (HERE / filename).open(encoding="ascii", newline="") as src:
        for row in csv.DictReader(src):
            key = (row["path"], row["arch"]), row["photo"]
            turn = runs[key][int(row["round"])]
            lib = row["library"]
            sample = tuple(int(row[field]) for field in ("wall_ns", "cpu_ns", "peak_kib"))
            if lib in turn or min(sample) <= 0:
                raise ValueError(f"Duplicate or invalid measurement for {key} in {filename}")
            turn[lib] = sample
    if runs.keys() != expected:
        raise ValueError(f"Unexpected photo coverage in {filename}")
    medians = {}
    for key, rounds in runs.items():
        orders = {tuple(turn) for turn in rounds.values()}
        if set(rounds) != set(range(1, 7)) or orders != set(permutations(LIBRARIES)):
            raise ValueError(f"Missing round or unbalanced library order for {key} in {filename}")
        medians[key] = {
            lib: tuple(map(median, zip(*(turn[lib] for turn in rounds.values()))))
            for lib in LIBRARIES
        }
    return medians


def summarize(data, case, photos):
    """Geometric means of per-photo medians, in ms, ms and MiB."""
    for lib in LIBRARIES:
        samples = [data[case, photo][lib] for photo in photos]
        wall, cpu, rss = map(geometric_mean, zip(*samples))
        yield wall / 1e6, cpu / 1e6, rss / 1024


def change(ratio):
    return f"{ratio - 1:+.2%}".replace("-", "−")


def tables(main, repeat):
    for case in CASES:
        path, arch = case
        (up, _, rss_up), _, (rust, _, rss) = summarize(main, case, PHOTOS)
        ratios = [main[case, p]["v1.1.3"][0] / main[case, p]["86302fb"][0] for p in PHOTOS]
        yield (f"| {path} | {arch} | {up:.2f} | {rust:.2f} | **{up/rust:.3f}×** "
               f"| {min(ratios):.3f}–{max(ratios):.3f}× | {rss_up:.2f} | {rss:.2f} "
               f"| {change(rss/rss_up)} |")
    for case in CASES:
        path, arch = case
        _, (prev, cpu_prev, _), (rust, cpu, _) = summarize(main, case, PHOTOS)
        faster = sum(main[case, p]["d02c354"][0] > main[case, p]["86302fb"][0] for p in PHOTOS)
        yield (f"| {path} | {arch} | {prev:.2f} | {rust:.2f} | {change(prev/rust)} "
               f"| {faster}/21 | {change(cpu/cpu_prev)} |")
    for group, photos in (("Four photos", FOLLOW_UP), ("Three photos", ARM_ONLY)):
        for case in CASES:
            path, arch = case
            if photos == ARM_ONLY and arch != "ARM64":
                continue
            speeds = []
            for data in (main, repeat):
                _, prev, rust = summarize(data, case, photos)
                speeds.append(change(prev[0] / rust[0]))
            yield f"| {group} | {path} | {arch} | {speeds[0]} | {speeds[1]} |"


def chart(main):
    """One linear scale for all four rows, with the reference marked at 1×."""
    svg = [
        '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 880 394" role="img" '
        'aria-labelledby="title desc">',
        '<!-- SPDX-License-Identifier: LGPL-3.0-or-later -->',
        '<title id="title">Historical speedup of Rust 86302fb over libde265 v1.1.3</title>',
        '<desc id="desc">Geometric means across 21 primary images. '
        'Longer bars indicate faster decoding. The dashed line marks parity.</desc>',
        '<rect width="880" height="394" rx="12" fill="#f7fafc"/>',
        '<g font-family="sans-serif" font-size="18" fill="#162c45">',
        '<text x="26" y="37" font-size="24" font-weight="bold">Rust 86302fb  /  21 photos</text>',
        '<text x="854" y="36" text-anchor="end">Higher is faster</text>',
        '<path d="M158 91V186 M538 91V186 M728 91V186 M158 232V335 M538 232V335 M728 232V335" stroke="#becdd9"/>',
        '<text x="26" y="82" font-weight="bold">A   ·   Direct HEVC, single thread</text>',
        '<text x="26" y="222" font-weight="bold">D   ·   libheif 1.18.0, whole image</text>',
    ]
    for case, y in zip(CASES, (96, 143, 236, 283)):
        path, arch = case
        upstream, _, rust = summarize(main, case, PHOTOS)
        ratio = upstream[0] / rust[0]
        width = 190 * ratio
        color = "#19579d" if path == "A" else "#087467"
        svg.extend([
            f'<text x="26" y="{y+24}">{arch}</text>',
            f'<rect x="158" y="{y}" width="{width:.2f}" height="33" fill="{color}"/>',
            f'<rect x="{166+width:.2f}" y="{y+4}" width="78" height="26" fill="#f7fafc"/>',
            f'<text x="{170+width:.2f}" y="{y+24}" font-weight="bold">{ratio:.3f}×</text>',
        ])
    svg.extend([
        '<path d="M348 91V186 M348 232V335" stroke="#f5b544" stroke-dasharray="6 4" stroke-width="3"/>',
        '<g text-anchor="middle">',
        '<text x="158" y="359">0</text>',
        '<text x="348" y="359" font-weight="bold">1×</text>',
        '<text x="348" y="382" font-size="16">libde265 v1.1.3</text>',
        '<text x="538" y="359">2×</text>',
        '<text x="728" y="359">3×</text>',
        '</g></g></svg>',
    ])
    return "\n".join(svg) + "\n"


def run():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--svg", action="store_true", help="regenerate speedup.svg")
    mode.add_argument("--check", action="store_true", help="verify the report rows and chart")
    args = parser.parse_args()
    main = read("rounds.csv", set(product(CASES, PHOTOS)))
    repeat = read("rechecks.csv", set(product(CASES, FOLLOW_UP)) |
                  {(case, p) for case in CASES if case[1] == "ARM64" for p in ARM_ONLY})
    target = HERE / "speedup.svg"
    rows = list(tables(main, repeat))
    if args.check:
        report = (HERE.parent / "BENCHMARKS.md").read_text(encoding="utf-8").splitlines()
        if any(report.count(row) != 1 for row in rows):
            raise SystemExit("The report rows differ from the measurements")
        if target.read_text(encoding="utf-8") != chart(main):
            raise SystemExit("The chart differs from the measurements")
        print("Report rows and chart match the measurements.")
    elif args.svg:
        target.write_text(chart(main), encoding="utf-8")
    else:
        print(*rows, sep="\n")


if __name__ == "__main__":
    run()
