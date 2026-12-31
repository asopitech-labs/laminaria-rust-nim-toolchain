"""Summarize the interleaved Step 2.7c JSONL measurements as Markdown."""

import argparse
from collections import defaultdict
import json
from pathlib import Path
import random
import statistics

MODES = ("Whole", "Items", "Clusters", "Workers", "ClusterWorkers")
PHASES = ("cold", "warm", "body", "abi", "layout", "derive", "static", "topology", "gc")


def percentile(ordered, probability):
    index = (len(ordered) - 1) * probability
    left = int(index)
    fraction = index - left
    return ordered[left] + fraction * (ordered[min(left + 1, len(ordered) - 1)] - ordered[left])


def summary(values, randomizer):
    ordered = sorted(values)
    draws = sorted(
        statistics.median(randomizer.choices(ordered, k=len(ordered)))
        for _ in range(10_000)
    )
    return (
        f"{statistics.median(ordered):.3f} "
        f"[{percentile(draws, 0.025):.3f}, {percentile(draws, 0.975):.3f}] "
        f"/ [{percentile(ordered, 0.25):.3f}, {percentile(ordered, 0.75):.3f}] "
        f"/ [{ordered[0]:.3f}, {ordered[-1]:.3f}]"
    )


def disk_values(rows, kind, key):
    # The cold trial creates an empty lock file. The write counters in
    # ItemMetrics track payloads, while the inventory includes this file.
    return [
        row[kind][key] + (kind == "generated" and key == "count" and row["phase"] == "cold")
        for row in rows
    ]


def disk(rows, kind):
    columns = []
    for key in ("logical", "allocated", "count"):
        values = disk_values(rows, kind, key)
        middle = statistics.median(values)
        interval = f" [{min(values):g}–{max(values):g}]" if min(values) != max(values) else ""
        columns.append(f"{middle:g}{interval}")
    return " / ".join(columns)


def analyze(path):
    contents = [json.loads(line) for line in path.read_text().splitlines()]
    data = defaultdict(dict)
    for row in contents:
        if row["warmup"]:
            continue
        key = (row["phase"], row["mode"])
        if row["block"] in data[key]:
            raise ValueError(f"duplicate block for {key}")
        data[key][row["block"]] = row
    expected = set(data["cold", MODES[0]])
    if len(expected) != 10 or any(
        set(data[phase, mode]) != expected for phase in PHASES for mode in MODES
    ):
        raise ValueError("each phase and mode must have the same ten measurement blocks")
    randomizer = random.Random(27)
    print("### 全体時間・ELF 実行時間")
    print()
    print("単位は ms。中央値 [bootstrap 95% 区間] / [Q1, Q3] / [最小, 最大]。")
    print()
    print("| 状態 | 方式 | 全体 | ELF |")
    print("| --- | --- | ---: | ---: |")
    for phase in PHASES:
        for mode in MODES:
            rows = data[phase, mode].values()
            total = summary([row["wall_ns"] / 1e6 for row in rows], randomizer)
            runtime = "対象外" if phase == "gc" else summary(
                [row["run_ns"] / 1e6 for row in rows], randomizer
            )
            print(f"| {phase} | {mode} | {total} | {runtime} |")
    print()
    print("### 生成量・保持量")
    print()
    print("論理 B / 実割当 B / ファイル数の中央値。変動した列は [最小–最大] を併記。")
    print("生成ファイル数には cold で作成する空のロックファイル 1 個を含む。")
    print()
    print("| 状態 | 方式 | 生成 | 保持（CAS と稼働中のワーカー） |")
    print("| --- | --- | ---: | ---: |")
    for phase in PHASES:
        for mode in MODES:
            rows = data[phase, mode].values()
            print(f"| {phase} | {mode} | {disk(rows, 'generated')} | {disk(rows, 'retained')} |")
    print()
    print("### 変動したディスク指標")
    print()
    print("中央値 [bootstrap 95% 区間] / [Q1, Q3] / [最小, 最大]。一定の指標は各区間が中央値に一致する。")
    print()
    print("| 状態 | 方式 | 指標 | 統計量 |")
    print("| --- | --- | --- | ---: |")
    for phase in PHASES:
        for mode in MODES:
            rows = data[phase, mode].values()
            for kind in ("generated", "retained"):
                for key in ("logical", "allocated", "count"):
                    values = disk_values(rows, kind, key)
                    if min(values) != max(values):
                        print(f"| {phase} | {mode} | {kind}.{key} | {summary(values, randomizer)} |")
    print()
    print("### 項目別との差")
    print()
    print("同一ブロック内の全体時間の対応差。単位と表記は全体時間と同じ。")
    print()
    print("| 状態 | 方式 | 項目別との差 |")
    print("| --- | --- | ---: |")
    for phase in PHASES:
        for mode in ("Whole", "Clusters", "Workers", "ClusterWorkers"):
            delta = [
                (data[phase, mode][block]["wall_ns"] - data[phase, "Items"][block]["wall_ns"]) / 1e6
                for block in sorted(expected)
            ]
            print(f"| {phase} | {mode} | {summary(delta, randomizer)} |")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("jsonl", type=Path)
    analyze(parser.parse_args().jsonl)
