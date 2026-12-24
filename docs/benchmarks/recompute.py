#!/usr/bin/env python3
# SPDX-License-Identifier: LGPL-3.0-or-later
"""Recompute v0.1.2, v0.1.1, v0.1.0 and historical HEVC and libheif comparisons from anonymous timings."""

import argparse
import csv
from collections import defaultdict
from itertools import permutations, product
from pathlib import Path
from statistics import geometric_mean, median

HERE = Path(__file__).resolve().parent
LIBRARIES = ("v1.1.3", "v0.1.1", "v0.1.2")
V011 = ("v1.1.3", "v0.1.0", "v0.1.1")
V010 = ("v1.1.3", "86302fb", "v0.1.0")
HISTORICAL = ("v1.1.3", "d02c354", "86302fb")
ARCHES = ("ARM64", "x86-64")
CASES = tuple(product(("A", "D"), ARCHES))
CURRENT = tuple(product(("A", "C", "D"), ARCHES))
PHOTOS = [f"P{i:02}" for i in range(1, 22)]
# Each selected photo must have both paths and all six orders on its host.
RECHECKS = {"ARM64": ("P01", "P02", "P04", "P05", "P12", "P13", "P14"), "x86-64": ("P21",)}
V011_RECHECKS = {"ARM64": ("P02", "P15"), "x86-64": ("P21",)}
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
    value = f"{ratio - 1:+.2%}"
    return "0.00%" if value in ("-0.00%", "+0.00%") else value.replace("-", "−")


def tables(main, repeat=None, cases=CASES):
    upstream, earlier, latest = main[CASES[0], PHOTOS[0]]
    for case in cases:
        path, arch = case
        (up, _, rss_up), _, (rust, _, rss) = summarize(main, case, PHOTOS)
        ratios = [main[case, p][upstream][0] / main[case, p][latest][0] for p in PHOTOS]
        yield (f"| {path} | {arch} | {up:.2f} | {rust:.2f} | **{up/rust:.3f}×** "
               f"| {min(ratios):.3f}–{max(ratios):.3f}× | {rss_up:.2f} | {rss:.2f} "
               f"| {change(rss/rss_up)} |")
    for case in cases:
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


def candidate_recheck(main, selected, *, serial=False):
    libraries = tuple(main[CASES[0], PHOTOS[0]])
    filename = f"{libraries[-1]}-serial-recheck.csv" if serial else f"{libraries[-1]}-recheck.csv"
    if not any(selected.values()) or not selected.keys() <= set(ARCHES):
        raise ValueError(f"Check selected hosts and photos for {filename}")
    for photos in selected.values():
        if len(photos) != len(set(photos)) or not set(photos) <= set(PHOTOS):
            raise ValueError(f"Duplicate or unknown photo selected for {filename}")
    modes = (("C", "ARM64"),) if serial else CASES
    cases = [(case, p) for case in modes for p in selected.get(case[1], ())]
    repeat = read(filename, set(cases), libraries)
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


# The codes also identify the three paths in the CSVs. Older studies only have A and D.
NAMES = {
    "A": ("Direct HEVC", "纯 HEVC"),
    "C": ("Serial Grid", "串行 Grid"),
    "D": ("Default Grid", "默认并行 Grid"),
}
SUBTITLES = {
    "A": ("0 workers · serial tiles", "0 工作线程，逐块解码"),
    "C": ("libheif · 1 tile at a time", "libheif 逐块解码整图"),
    "D": ("Up to 4 tiles in parallel", "libheif 最多 4 块并行"),
}


def comparison(main, zh, memory=False):
    """One scale for both hosts. Each row compares two libraries in the same mode."""
    if memory:
        title = ("Peak process memory", "进程峰值内存")[zh]
        desc = ("Left of zero means lower peak RSS than upstream.", "向左表示峰值 RSS 低于上游。")[zh]
        legend = ("Peak RSS · upstream → RC (MiB)", "峰值 RSS · 上游 → 候选版（MiB）")[zh]
        ticks = [(-25, "−25%"), (-15, "−15%"), (-5, "−5%"), (0, "0")]
        start, unit, ref = 193, 7.3, 0
    else:
        title = ("Decode speed and time per photo", "解码速度与单张耗时")[zh]
        desc = ("Each bar compares speed with upstream in the same mode. The dashed line marks 1×.",
                "每条柱形表示相同模式下相对上游的速度。虚线为上游基准 1×。")[zh]
        legend = ("Wall time · upstream → RC (ms)", "实际耗时 · 上游 → 候选版（ms）")[zh]
        ticks = [(i, f"{i}×") for i in range(4)]
        start, unit, ref = 0, 70, 1

    items = [
        label(26, 40, title, "title"),
        label(934, 39, ("21 photos   ·   v0.1.2 RC vs libde265 v1.1.3",
                        "21 张主图   ·   v0.1.2 候选版对比 libde265 v1.1.3")[zh], "meta", "end"),
        '<path d="M26 60H934 M26 137H934 M26 227H934 M26 317H934 M26 407H934 M595 76V392" class="rule"/>',
        label(26, 94, ("Mode", "解码模式")[zh], "num"),
        label(26, 121, ("0% = upstream", "0% 表示持平")[zh] if memory else
              ("1× = upstream", "1× 表示持平")[zh], "small"),
        label(26, 441, ("Per-photo medians · geometric mean", "逐图取六轮中位数，再算几何平均")[zh], "meta"),
        label(934, 441, legend, "meta", "end"),
    ]
    for i, path in enumerate(NAMES):
        y = 182 + i * 90
        items.append(label(26, y - 4, NAMES[path][zh], "num"))
        items.append(label(26, y + 24, SUBTITLES[path][zh], "meta"))

    def guide(x):
        # Leave room below each bar for the absolute measurements.
        return " ".join(f"M{x:g} {top}v47" for top in (139, 229, 319))

    for arch, color, left in zip(ARCHES, ("arm", "x86"), (252, 620)):
        items.append(label(left, 93, arch, "num " + color))
        heading = ("RSS Δ", "RSS 变化") if memory else ("Speedup", "加速比")
        items.append(label(left + 314, 93, heading[zh], "meta", "end"))
        baseline = left + start + unit * ref
        for value, text in ticks:
            x = left + start + value * unit
            items.append(label(x, 121, text, "small", "middle"))
            if x != baseline:
                items.append(f'<path d="{guide(x)}" class="rule"/>')
        dash = '' if memory else ' stroke-dasharray="4 4"'
        items.append(f'<path d="{guide(baseline)}" class="zero"{dash}/>')
        for i, path in enumerate(NAMES):
            y = 169 + i * 90
            up, _, rust = summarize(main, (path, arch), PHOTOS)
            if memory:
                value = 100 * (rust[2] / up[2] - 1)
                caption = change(rust[2] / up[2])
                metric = 2
            else:
                value = up[0] / rust[0]
                caption = f"{value:.3f}×"
                metric = 0
            ink = "more" if memory and value > 0 else color
            x = left + start + min(0, value) * unit
            width = abs(value) * unit
            if x < left or x + width > left + 222:
                raise ValueError("Review chart scale")
            items.extend([
                f'<rect x="{x:.2f}" y="{y-11}" width="{width:.2f}" height="22" rx="3" class="{ink}"/>',
                label(left + 314, y + 7, caption, "num " + ink, "end"),
                label(left + 314, y + 38, f"{up[metric]:.2f} → {rust[metric]:.2f}", "meta", "end"),
            ])
            if not memory and value >= ref:
                items.append(f'<path d="M{baseline} {y-11}v22" class="cut" stroke-dasharray="4 4"/>')
    return svg(title, desc, 463, items)


def per_photo(main, zh):
    """Three aligned dot plots. Keep both labels visible even for nearly equal ratios."""
    title = ("Speed by photo", "逐图解码速度")[zh]
    desc = ("Each pair shows ARM64 and x86-64 speed relative to libde265 v1.1.3.",
            "每组数据为 ARM64 和 x86-64 相对 libde265 v1.1.3 的速度。")[zh]
    items = [
        label(26, 39, title, "title"),
        label(934, 38, ("v0.1.2 RC   ·   1× = libde265 v1.1.3",
                        "v0.1.2 候选版   ·   1× = libde265 v1.1.3")[zh], "meta", "end"),
        '<circle cx="33" cy="74" r="7" class="arm"/>', label(49, 80, "ARM64", "meta arm"),
        '<rect x="147" y="68" width="12" height="12" class="x86"/>', label(168, 80, "x86-64", "meta x86"),
        label(934, 80, ("P10 is a single coded image", "P10 为单编码图像，无 Grid 并行")[zh], "meta", "end"),
        '<path d="M26 99H934 M358 113V819 M649 113V819" class="rule"/>'
    ]
    for i, photo in enumerate(PHOTOS):
        y = 188 + 30 * i
        items.append(label(26, y + 6, photo, "small"))
        items.append(f'<path d="M26 {y+15}H934" class="rule"/>')
    for col, path in enumerate(NAMES):
        left = 87 + col * 291
        items.append(label(left + 126, 130, NAMES[path][zh], "num", "middle"))
        for tick in range(6):
            x = left + tick * 32
            style = 'class="zero" stroke-dasharray="4 4"' if tick == 1 else 'class="rule"'
            items.append(f'<path d="M{x} 173V803" {style}/>')
            items.append(label(x, 160, f"{tick}×", "small", "middle"))
        items.append(f'<circle cx="{left+194}" cy="154" r="5" class="arm"/>')
        items.append(f'<rect x="{left+236}" y="149" width="10" height="10" class="x86"/>')
        for i, photo in enumerate(PHOTOS):
            y = 188 + i * 30
            for j, arch in enumerate(ARCHES):
                row = main[(path, arch), photo]
                ratio = row["v1.1.3"][0] / row[LIBRARIES[-1]][0]
                if ratio > 5:
                    raise ValueError("Review per-photo scale")
                x = left + ratio * 32
                if j == 0:
                    items.append(f'<circle cx="{x:.2f}" cy="{y-5}" r="4.5" class="arm"/>')
                else:
                    items.append(f'<rect x="{x-4:.2f}" y="{y+1}" width="8" height="8" class="x86"/>')
                items.append(label(left + 210 + j * 47, y + 6, f"{ratio:.2f}", "small " + ("arm", "x86")[j], "end"))
    return svg(title, desc, 826, items)


def homepage_rows(main, zh):
    for path, arch in CURRENT:
        up, _, rust = summarize(main, (path, arch), PHOTOS)
        wins = [sum(main[(path, arch), p][LIBRARIES[-1]][i] < main[(path, arch), p]["v1.1.3"][i]
                    for p in PHOTOS) for i in (0, 2)]
        yield (f"| {NAMES[path][zh]} | {arch} | {up[0]/rust[0]:.3f}× | "
               f"{wins[0]}/21 | {change(rust[2]/up[2])} | {wins[1]}/21 |")


def grid_rows(main):
    for arch in ARCHES:
        for lib, serial, default in zip(LIBRARIES, summarize(main, ("C", arch), PHOTOS),
                                        summarize(main, ("D", arch), PHOTOS)):
            faster = sum(main[("D", arch), p][lib][0] < main[("C", arch), p][lib][0] for p in PHOTOS)
            yield (f"| {arch} | {lib} | {serial[0]:.2f} | {default[0]:.2f} | {serial[0]/default[0]:.3f}× "
                   f"| {faster}/21 | {serial[1]:.2f} | {default[1]:.2f} |")


def verify_homepages(main, charts):
    docs = HERE.parent
    root = docs.parent.parent if docs.name == "public" else docs.parent
    for zh, name in enumerate(("README.md", "README.zh-CN.md")):
        text = (root / name).read_text(encoding="utf-8")
        for chart in charts:
            url = (HERE / chart).relative_to(root).as_posix()
            if text.count(f"]({url})") != int((".zh-CN." in chart) == bool(zh)):
                raise SystemExit(f"Check {url} in {name}")
        for row in homepage_rows(main, zh):
            if text.splitlines().count(row) != 1:
                raise SystemExit(f"Check {row} in {name}")


def run():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--svg", action="store_true", help="regenerate the English and Chinese SVG charts")
    mode.add_argument("--check", action="store_true", help="verify the report, charts and README tables")
    args = parser.parse_args()
    full = set(product(CASES, PHOTOS))
    main = read("v0.1.2.csv", full)
    main.update(read("v0.1.2-serial.csv", {(("C", arch), p) for arch in ARCHES for p in PHOTOS}))
    v011 = read("v0.1.1.csv", full, V011)
    v010 = read("v0.1.0.csv", full, V010)
    history = read("rounds.csv", full, HISTORICAL)
    repeat = read("rechecks.csv", set(product(CASES, FOLLOW_UP)) |
                  {(case, p) for case in CASES if case[1] == "ARM64" for p in ARM_ONLY}, HISTORICAL)
    charts = {}
    for zh, suffix in enumerate((".svg", ".zh-CN.svg")):
        charts["speedup" + suffix] = comparison(main, zh)
        charts["peak-rss" + suffix] = comparison(main, zh, memory=True)
        charts["by-photo" + suffix] = per_photo(main, zh)
    rows = [
        *tables(main, cases=CURRENT), *grid_rows(main), *candidate_recheck(main, RECHECKS),
        *candidate_recheck(main, {"ARM64": ("P03", "P20")}, serial=True),
        *tables(v011), *candidate_recheck(v011, V011_RECHECKS),
        *tables(v010), *recheck_rows(),
        *tables(history, repeat),
    ]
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
