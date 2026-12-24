#!/usr/bin/env python3
# SPDX-License-Identifier: LGPL-3.0-or-later
"""Recompute v0.1.1, v0.1.0 and historical HEVC and libheif comparisons from anonymous timings."""

import argparse
import csv
from collections import defaultdict
from itertools import permutations, product
from math import ceil
from pathlib import Path
from statistics import geometric_mean, median

HERE = Path(__file__).resolve().parent
LIBRARIES = ("v1.1.3", "v0.1.0", "v0.1.1")
PUBLISHED = ("v1.1.3", "86302fb", "v0.1.0")
HISTORICAL = ("v1.1.3", "d02c354", "86302fb")
CASES = tuple(product(("A", "D"), ("ARM64", "x86-64")))
PHOTOS = [f"P{i:02}" for i in range(1, 22)]
FOLLOW_UP = ["P03", "P09", "P18", "P19"]
ARM_ONLY = ["P01", "P13", "P17"]


def read(filename, expected, libraries=LIBRARIES):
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
        if set(rounds) != set(range(1, 7)) or orders != set(permutations(libraries)):
            raise ValueError(f"Missing round or unbalanced library order for {key} in {filename}")
        medians[key] = {
            lib: tuple(map(median, zip(*(turn[lib] for turn in rounds.values()))))
            for lib in libraries
        }
    return medians


def summarize(data, case, photos):
    """Geometric means of per-photo medians, in ms, ms and MiB."""
    for lib in data[case, photos[0]]:
        samples = [data[case, photo][lib] for photo in photos]
        wall, cpu, rss = map(geometric_mean, zip(*samples))
        yield wall / 1e6, cpu / 1e6, rss / 1024


def change(ratio):
    return f"{ratio - 1:+.2%}".replace("-", "−")


def tables(main, repeat=None):
    upstream, earlier, latest = main[CASES[0], PHOTOS[0]]
    for case in CASES:
        path, arch = case
        (up, _, rss_up), _, (rust, _, rss) = summarize(main, case, PHOTOS)
        ratios = [main[case, p][upstream][0] / main[case, p][latest][0] for p in PHOTOS]
        yield (f"| {path} | {arch} | {up:.2f} | {rust:.2f} | **{up/rust:.3f}×** "
               f"| {min(ratios):.3f}–{max(ratios):.3f}× | {rss_up:.2f} | {rss:.2f} "
               f"| {change(rss/rss_up)} |")
    for case in CASES:
        path, arch = case
        _, (prev, cpu_prev, _), (rust, cpu, _) = summarize(main, case, PHOTOS)
        faster = sum(main[case, p][earlier][0] > main[case, p][latest][0] for p in PHOTOS)
        yield (f"| {path} | {arch} | {prev:.2f} | {rust:.2f} | {change(prev/rust)} "
               f"| {faster}/21 | {change(cpu/cpu_prev)} |")
    if repeat is None:
        return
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


def candidate_recheck(main):
    cases = [(case, p) for case in CASES
             for p in (("P02", "P15") if case[1] == "ARM64" else ("P21",))]
    repeat = read("v0.1.1-recheck.csv", set(cases))
    for case, photo in cases:
        row = f"| {case[0]} | {case[1]} | {photo} |"
        for data in (main, repeat):
            up, prev, rc = summarize(data, case, [photo])
            row += f" {up[0]/rc[0]:.3f}× | {change(prev[0]/rc[0])} |"
        yield row


def recheck_rows():
    case = ("A", "x86-64")
    photos = ("P01", "P05", "P10")
    libs = ("v1.1.3", "v0.1.0-rebuilt", "v0.1.0")
    data = read("v0.1.0-recheck.csv", {(case, p) for p in photos}, libs)
    for photo in photos:
        times = [data[case, photo][lib][0] / 1e6 for lib in libs]
        yield f"| {photo} | " + " | ".join(f"{ms:.3f}" for ms in times) + " |"


def svg(title, desc, height, items):
    """Opaque, theme-aware SVGs for GitHub's image renderer. No scripts or external assets."""
    return "\n".join([
        f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 960 {height}" '
        f'width="960" height="{height}" role="img" aria-labelledby="title desc">',
        '<!-- SPDX-License-Identifier: LGPL-3.0-or-later -->',
        f'<title id="title">{title}</title>',
        f'<desc id="desc">{desc}</desc>',
        '<style>',
        'text{font:19px system-ui,sans-serif;fill:#182b3b;font-variant-numeric:tabular-nums}',
        '.bg{fill:#f6f8fa}.rule{stroke:#d0dae3}.zero{stroke:#586879;stroke-width:2}',
        '.cut{stroke:#fff;stroke-width:2}',
        '.title{font-weight:700;font-size:24px}.num{font-weight:700;font-size:21px}',
        '.small{font-size:16px;fill:#4d6074}.meta{font-size:17px;fill:#4d6074}',
        '.arm{fill:#007968}.x86{fill:#435dc2}.more{fill:#ad481c}',
        '@media (prefers-color-scheme:dark){',
        'text{fill:#edf2f8}.bg{fill:#161b22}.rule{stroke:#364555}.zero{stroke:#b1bdd0}',
        '.small,.meta{fill:#b5c3d5}.arm{fill:#49d3b8}.x86{fill:#96acff}.more{fill:#ffad7b}',
        '}</style>',
        f'<rect width="960" height="{height}" rx="14" class="bg"/>',
        *items, '</svg>', ''
    ])


def label(x, y, text, style="", anchor="start"):
    return f'<text x="{x}" y="{y}" class="{style}" text-anchor="{anchor}">{text}</text>'


def comparison(main, memory=False):
    """Four separate within-host comparisons on a shared linear scale."""
    if memory:
        title = "Peak RSS change"
        desc = "Relative to upstream. Bars to the left of zero indicate lower process memory use."
        ticks = [(-25, "−25%"), (-15, "−15%"), (-5, "−5%"), (0, "0"), (5, "+5%")]
        origin, unit = 590, 11
    else:
        title = "Relative decode speed"
        desc = "Longer bars indicate faster decoding. The dashed line marks upstream performance."
        ticks = [(0, "0"), (1, "1×"), (2, "2×"), (3, "3×")]
        origin, unit = 315, 105
    items = [
        label(26, 39, title, "title"),
        label(934, 38, "21 photos   ·   v0.1.1 RC vs libde265 v1.1.3", "meta", "end"),
        '<path d="M26 62H934 M26 199H934" class="rule"/>',
        label(26, 93, "Path", "small"), label(205, 93, "CPU", "small"),
        label(756, 93, "Change" if memory else "Speed", "small", "end"),
        label(934, 93, "Upstream → RC", "small", "end"),
        label(26, 146, "Direct HEVC", "num"), label(26, 173, "0 workers", "meta"),
        label(26, 243, "Whole image", "num"), label(26, 270, "libheif 1.23.7", "meta"),
    ]
    for tick, caption in ticks:
        x = origin + unit * tick
        items.append(label(x, 93, caption, "small", "middle"))
        items.append(f'<path d="M{x} 108V285" class="rule"/>')
    positions = (131, 172, 229, 270)
    cuts = []
    for (path, arch), y in zip(CASES, positions):
        up, _, rust = summarize(main, (path, arch), PHOTOS)
        if memory:
            ratio = rust[2] / up[2]
            value, caption = (ratio - 1) * 100, change(ratio)
            color = "more" if value > 0 else "arm"
            times = f"{up[2]:.2f} → {rust[2]:.2f}"
        else:
            value = up[0] / rust[0]
            caption = f"{value:.3f}×"
            if value > 1:
                cuts.append(f"M420 {y-11}v22")
            color = "arm" if arch == "ARM64" else "x86"
            times = f"{up[0]:.2f} → {rust[0]:.2f}"
        width = abs(value) * unit
        x = origin - width if value < 0 else origin
        if x < 290 or x + width > 660:
            raise ValueError("Review comparison chart axis limits")
        items.extend([
            label(205, y + 6, arch),
            f'<rect x="{x:.2f}" y="{y-11}" width="{width:.2f}" height="22" rx="2" class="{color}"/>',
            label(756, y + 7, caption, "num " + color, "end"),
            label(934, y + 6, times, "meta", "end")
        ])
    if memory:
        items.extend(['<path d="M590 108V285" class="zero"/>',
                      label(26, 322, "← Lower RSS     /     Higher RSS →", "meta")])
    else:
        cuts = " ".join(cuts)
        items.extend(['<path d="M420 108V285" class="zero" stroke-dasharray="5 5"/>',
                      f'<path d="{cuts}" class="cut" stroke-dasharray="5 5"/>',
                      label(26, 322, "1× = upstream speed", "meta")])
    metric = "peak RSS (MiB)" if memory else "wall time (ms)"
    items.append(label(934, 322, f"Geometric mean of per-photo medians   ·   {metric}", "meta", "end"))
    return svg(title, desc, 347, items)


def per_photo(main):
    """Keep the two points for each anonymous ID separate, including near ties."""
    items = [
        label(26, 39, "Whole-image relative speed", "title"),
        label(934, 38, "libheif 1.23.7   ·   v0.1.1 RC vs libde265 v1.1.3", "meta", "end"),
        '<circle cx="36" cy="77" r="7" class="arm"/>', label(52, 83, "ARM64"),
        '<rect x="159" y="70" width="14" height="14" class="x86"/>', label(181, 83, "x86-64"),
        label(934, 82, "1× = upstream speed", "meta", "end"),
    ]
    ratios = {(arch, p): row["v1.1.3"][0] / row[LIBRARIES[-1]][0]
              for ((path, arch), p), row in main.items() if path == "D"}
    steps = max(2, ceil(max(ratios.values()) * 2))
    unit = 420 / steps
    for i in range(steps + 1):
        tick = i / 2
        y = 339 - tick * unit
        line = 'class="zero" stroke-dasharray="5 5"' if tick == 1 else 'class="rule"'
        items.append(f'<path d="M72 {y:g}H934" {line}/>')
        items.append(label(63, y + 6, f"{tick:g}×", "small", "end"))
    for i, photo in enumerate(PHOTOS):
        x = 93 + i * 41
        items.append(label(x, 368, photo, "small", "middle"))
        for arch in ("ARM64", "x86-64"):
            y = 339 - unit * ratios[arch, photo]
            if arch == "ARM64":
                items.append(f'<circle cx="{x-6}" cy="{y:.2f}" r="6" class="arm"/>')
            else:
                items.append(f'<rect x="{x+1}" y="{y-5:.2f}" width="10" height="10" class="x86"/>')
    return svg("Whole-image relative speed by photo", "Each point compares medians from six rounds "
               "on one host. The horizontal line marks parity.", 390, items)


def verify_homepages(main, names):
    # In the development tree the benchmark directory is one level deeper.
    docs = HERE.parent
    root = docs.parent.parent if docs.name == "public" else docs.parent
    for name in ("README.md", "README.zh-CN.md"):
        text = (root / name).read_text(encoding="utf-8")
        for chart in names:
            url = (HERE / chart).relative_to(root).as_posix()
            if text.count(f"]({url})") != 1:
                raise SystemExit(f"Check {url} in {name}")
        # Both languages retain the same accessible numeric table.
        labels = ({"A": "Direct HEVC", "D": "Whole image"} if name == "README.md"
                  else {"A": "纯 HEVC 解码", "D": "整图解码"})
        for path, arch in CASES:
            up, _, rust = summarize(main, (path, arch), PHOTOS)
            wins = [sum(main[(path, arch), p][LIBRARIES[-1]][i] < main[(path, arch), p]["v1.1.3"][i]
                        for p in PHOTOS) for i in (0, 2)]
            row = (f"| {labels[path]} | {arch} | {up[0]/rust[0]:.3f}× | "
                   f"{wins[0]}/21 | {change(rust[2]/up[2])} | {wins[1]}/21 |")
            if text.splitlines().count(row) != 1:
                raise SystemExit(f"Check {path} / {arch} in {name}")


def run():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--svg", action="store_true", help="regenerate the three SVG charts")
    mode.add_argument("--check", action="store_true", help="verify the report, charts and README tables")
    args = parser.parse_args()
    main = read("v0.1.1.csv", set(product(CASES, PHOTOS)))
    published = read("v0.1.0.csv", set(product(CASES, PHOTOS)), PUBLISHED)
    history = read("rounds.csv", set(product(CASES, PHOTOS)), HISTORICAL)
    repeat = read("rechecks.csv", set(product(CASES, FOLLOW_UP)) |
                  {(case, p) for case in CASES if case[1] == "ARM64" for p in ARM_ONLY}, HISTORICAL)
    charts = {
        "speedup.svg": comparison(main),
        "peak-rss.svg": comparison(main, memory=True),
        "by-photo.svg": per_photo(main),
    }
    rows = (list(tables(main)) + list(candidate_recheck(main)) + list(tables(published)) +
            list(recheck_rows()) + list(tables(history, repeat)))
    if args.check:
        report = (HERE.parent / "BENCHMARKS.md").read_text(encoding="utf-8").splitlines()
        if any(report.count(row) != 1 for row in rows):
            raise SystemExit("The report rows differ from the measurements")
        for name, chart in charts.items():
            if (HERE / name).read_text(encoding="utf-8") != chart:
                raise SystemExit(f"{name} differs from the measurements")
        verify_homepages(main, charts)
        print("Report, charts and both README tables match the measurements.")
    elif args.svg:
        for name, chart in charts.items():
            (HERE / name).write_text(chart, encoding="utf-8")
    else:
        print(*rows, sep="\n")


if __name__ == "__main__":
    run()
