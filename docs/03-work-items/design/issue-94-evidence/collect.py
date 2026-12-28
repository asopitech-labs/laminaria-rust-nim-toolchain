#!/usr/bin/env python3
"""Collect #94 evidence in a fresh Linux x86_64 bootstrap container."""
import hashlib
import json
import os
import platform
from pathlib import Path
import re
import shutil
import statistics
import subprocess
import sys
import tempfile
import time

HERE = Path(__file__).resolve().parent
R0 = HERE.parents[3] / "fixtures/rust-heavy-workspace"
BUILD = ["cargo", "build", "--locked", "--offline", "--profile", "dev"]
STAGES = ("generate_crate_metadata", "codegen_crate", "finish_ongoing_codegen", "link_crate")
SYMBOL = re.compile(r"\b\w*8mix_word\w*\b")
SUM = re.compile(r"\bsum_generic::(?:<[^>]+>)")


def run(args, **kwargs):
    return subprocess.check_output(args, text=True, **kwargs)


def build(source, target, package, profile=False):
    env = dict(os.environ, CARGO_TARGET_DIR=str(target))
    if profile:
        env.update(RUSTC_BOOTSTRAP="1", RUSTFLAGS="-Ztime-passes -Ztime-passes-format=json",
                   RUSTC_WRAPPER=str(Path(__file__).resolve()))
    before = os.times()
    start = time.perf_counter_ns()
    result = subprocess.run(
        BUILD + ["-p", package] + ["-vv"], cwd=source, env=env,
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, check=True,
    )
    wall_ns = time.perf_counter_ns() - start
    after = os.times()

    crates = {}
    for line in result.stderr.splitlines():
        # Keep crate names and measurements only. Cargo's verbose commands
        # include environment variables and absolute paths.
        if line.lstrip().startswith("Running `"):
            match = re.search(r"--crate-name (\w+)", line)
            if match:
                crates[match[1]] = []
                assert " --test " not in line
    if profile and "right" in crates:
        crates["right"] = json.loads((target / "right-passes.json").read_text())
    executable = target / "debug" / package
    return {
        "wall_ns": wall_ns,
        "cpu_seconds": (after.children_user - before.children_user)
        + (after.children_system - before.children_system),
        "rustc": crates,
        "stdout": run([executable]),
    }


def copies(path):
    names = []
    disassembly = {}
    for line in run(["nm", "-S", "--defined-only", path], stderr=subprocess.DEVNULL).splitlines():
        if match := SYMBOL.search(line):
            names.append(line.strip())
            symbol = match[0]
            body = run(["objdump", "-dr", f"--disassemble={symbol}", path])
            disassembly[symbol] = [
                line.strip() for line in body.splitlines() if re.match(r"^\s*[0-9a-f]+:", line)
            ]
    return {"nm": names, "disassembly": disassembly}


def collect():
    for key in os.environ:
        if key.startswith(("CARGO_PROFILE_", "CARGO_BUILD_", "CARGO_TARGET_", "RUSTFLAGS",
                           "CARGO_ENCODED_RUSTFLAGS", "RUSTC")):
            raise SystemExit(f"Clear {key} before collecting")
    assert platform.system() == "Linux" and platform.machine() == "x86_64"
    with tempfile.TemporaryDirectory(prefix="issue-94-") as scratch:
        root = Path(scratch)
        ignore_build = shutil.ignore_patterns("target")
        source = shutil.copytree(HERE / "workload", root / "workload", ignore=ignore_build)
        main = source / "probe/src/main.rs"
        original = main.read_text()
        edited = original.replace("+ 0);", "+ 1);")
        assert edited != original
        samples = {"baseline": [], "profile": []}
        for kind, count in (("baseline", 12), ("profile", 6)):
            for trial in range(count):
                incremental = root / "incremental"
                clean = root / "clean"
                main.write_text(original)
                seed = build(source, incremental, "probe", profile=(kind == "profile"))
                assert seed["stdout"] == "result=43\n"
                main.write_text(edited)
                row = {}
                order = ("clean", "incremental") if trial % 2 == 0 else ("incremental", "clean")
                for mode in order:
                    row[mode] = build(source, root / mode, "probe", profile=(kind == "profile"))
                    assert row[mode]["stdout"] == "result=44\n"
                    expected = {"kernel", "left", "right", "probe"} if mode == "clean" else {"probe"}
                    assert row[mode]["rustc"].keys() == expected
                samples[kind].append(row)
                if kind == "baseline" and trial == 0:
                    symbols = {
                        side: copies(next((clean / "debug/deps").glob(f"lib{side}-*.rlib")))
                        for side in ("left", "right")
                    }
                    symbols["elf"] = copies(clean / "debug/probe")
                shutil.rmtree(clean)
                shutil.rmtree(incremental)

        r0_source = shutil.copytree(R0, root / "r0", ignore=ignore_build)
        r0_target = root / "r0-target"
        r0 = build(r0_source, r0_target, "fixture-bin")
        r0_symbols = {"elf": [], "objects": []}
        for path in [r0_target / "debug/fixture-bin", *r0_target.glob("debug/incremental/**/*.o")]:
            group = "objects" if path.suffix == ".o" else "elf"
            for line in run(["nm", "-CS", "--defined-only", path]).splitlines():
                if SUM.search(line):
                    r0_symbols[group].append([path.name, line.strip()])
        for entries in r0_symbols.values():
            assert {SUM.search(line)[0] for _, line in entries} == {"sum_generic::<i64>"}
        assert len(symbols["elf"]["nm"]) == 2
        left, right = (symbols[side]["disassembly"] for side in ("left", "right"))
        assert len(left) == len(right) == 1
        assert list(left.values()) == list(right.values())
        assert all("R_X86" not in line for lines in left.values() for line in lines)
        main.write_text(original)
        return {
            "platform": "Linux x86_64 container",
            "command": BUILD + ["-p", "probe", "-vv"],
            "controlled_edit": {
                "file": "workload/probe/src/main.rs",
                "from": "+ 0);",
                "to": "+ 1);",
                "edited_sha256": hashlib.sha256(edited.encode()).hexdigest(),
            },
            "toolchain": [run(["cargo", "-V"]).strip(), run(["rustc", "-vV"]).splitlines(),
                          run(["nm", "--version"]).splitlines()[0]],
            "inputs": {
                f"{base.name}/{path.relative_to(base)}": hashlib.sha256(path.read_bytes()).hexdigest()
                for base in (source, r0_source)
                for path in sorted(base.rglob("*")) if path.is_file()
            },
            "samples": samples,
            "copies": symbols,
            "r0": {"symbols": r0_symbols, "build": r0},
        }


def summarize(data):
    for mode in ("clean", "incremental"):
        rows = data["samples"]["baseline"]
        walls = [row[mode]["wall_ns"] / 1e6 for row in rows]
        cpu = [row[mode]["cpu_seconds"] * 1000 for row in rows]
        bounds = []
        for row in data["samples"]["profile"]:
            passes = {p["pass"]: p["time"] for p in row[mode]["rustc"].get("right", [])}
            bounds.append(1000 * sum(passes[stage] for stage in STAGES) if passes else 0)
        print(f"{mode}: wall median [min, max] {statistics.median(walls):.2f} "
              f"[{min(walls):.2f}, {max(walls):.2f}] ms, spread {max(walls)-min(walls):.2f} ms")
        deltas = [abs(first - second) for first, second in zip(walls[::2], walls[1::2])]
        print(f"  adjacent repeat absolute wall delta median {statistics.median(deltas):.2f} ms")
        print(f"  CPU median [min, max] {statistics.median(cpu):.2f} "
              f"[{min(cpu):.2f}, {max(cpu):.2f}] ms")
        print(f"  optimistic wall bound median [min, max] {statistics.median(bounds):.2f} "
              f"[{min(bounds):.2f}, {max(bounds):.2f}] ms")


def wrap_rustc(args):
    if "--crate-name" not in args or args[args.index("--crate-name") + 1] != "right":
        os.execvp(args[0], args)
    result = subprocess.run(args, stderr=subprocess.PIPE, text=True)
    sys.stderr.write(result.stderr)
    if result.returncode == 0:
        passes = [json.loads(line.removeprefix("time: "))
                  for line in result.stderr.splitlines() if line.startswith("time: {")]
        target = Path(os.environ["CARGO_TARGET_DIR"])
        (target / "right-passes.json").write_text(json.dumps(passes))
    return result.returncode


if __name__ == "__main__":
    if os.environ.get("RUSTC_WRAPPER") == str(Path(__file__).resolve()):
        sys.exit(wrap_rustc(sys.argv[1:]))
    if len(sys.argv) == 2:
        summarize(json.loads(Path(sys.argv[1]).read_text()))
    else:
        print(json.dumps(collect(), indent=2))
