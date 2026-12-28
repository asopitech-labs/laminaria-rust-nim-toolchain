"""Linux container collector for the closed input-free entry experiment."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import resource
import shutil
import select
import statistics
import subprocess
import tempfile
import time

ROOT = Path.cwd()
FIXTURE = ROOT / "fixtures/incremental-owned-ir"
EDITS = {"noop": 21, "touch": 21, "body": 22, "signature": 23}
PROGRAM = "incremental-owned-ir"
CARGO = ["cargo", "build", "--offline", "--locked", "--message-format=json"]
BINARY = ROOT / "target/release/examples/incremental_ir"
EXPECTED_ACTIONS = ["lower_source", "validate_ir", "evaluate_evidence", "emit_exit_object", "ld"]
PLANNER = ROOT / "nim-planner/bin/laminaria-incremental-planner"


def io_count(pid):
    fields = dict(line.split(": ") for line in Path(f"/proc/{pid}/io").read_text().splitlines())
    return {key: int(fields[key]) for key in ("write_bytes", "cancelled_write_bytes", "wchar")}


def memory_kib(pid):
    fields = {key: int(value.split()[0])
              for line in Path(f"/proc/{pid}/status").read_text().splitlines()
              for key, _, value in [line.partition(":")]
              if key in ("VmHWM", "VmRSS")}
    return fields["VmHWM"], fields["VmRSS"]


def inventory(output):
    files = {}
    for path in output.rglob("*"):
        if path.is_file():
            stat = path.stat()
            files[stat.st_dev, stat.st_ino] = (stat.st_size, stat.st_blocks * 512)
    return {"retained_bytes": sum(size for size, _ in files.values()),
            "allocated_bytes": sum(blocks for _, blocks in files.values()),
            "files": len(files)}


def apply_edit(source, edit, language="rust"):
    old = source.read_bytes()
    old_mtime = source.stat().st_mtime_ns
    if edit == "touch":
        source.touch()
    elif edit == "body":
        before, after = ((b"wrapping_add(4)", b"wrapping_add(5)") if language == "rust"
                         else (b"+% 4", b"+% 5"))
        source.write_bytes(old.replace(before, after))
    elif edit == "signature":
        replacements = (
            [(b"compute(x: i32)", b"compute(x: i32, y: i32)"),
             (b"wrapping_add(4)", b"wrapping_add(y)")]
            if language == "rust" else
            [(b"compute(x: int32)", b"compute(x, y: int32)"), (b"+% 4", b"+% y")]
        )
        for before, after in replacements:
            if old.count(before) != 1:
                raise RuntimeError(f"edit anchor missing or ambiguous: {before}")
            old = old.replace(before, after)
        source.write_bytes(old.replace(b"compute(17)", b"compute(17, 6)"))
    changed = source.read_bytes() != old
    if changed != (edit in ("body", "signature")):
        raise RuntimeError(f"unexpected content delta for {edit}")
    if (source.stat().st_mtime_ns != old_mtime) != (edit != "noop"):
        raise RuntimeError(f"unexpected mtime delta for {edit}")


def assert_status(exe, expected):
    observed = subprocess.run([exe], capture_output=True, timeout=5, check=False)
    if (observed.returncode, observed.stdout, observed.stderr) != (expected, b"", b""):
        raise RuntimeError(f"incorrect executable result: {observed}")
    return observed.returncode


def cargo_build(work, trace=False):
    # A fresh supervisor can read its own cumulative I/O after reaping
    # Cargo. /proc/PID/io on a zombie is inaccessible on this host.
    with tempfile.TemporaryFile(dir="/dev/shm") as output:
        reader, writer = os.pipe()
        pid = os.fork()
        if pid == 0:
            os.close(reader)
            try:
                before = io_count(os.getpid())
                start = time.perf_counter_ns()
                proc = subprocess.run(CARGO + (["-v"] if trace else []), cwd=work,
                                      stdout=output, stderr=output, check=False)
                wall_ns = time.perf_counter_ns() - start
                usage = resource.getrusage(resource.RUSAGE_CHILDREN)
                after = io_count(os.getpid())
                counters = {key: after[key] - before[key] for key in before}
                os.write(writer, json.dumps({
                    "wall_ns": wall_ns,
                    "cpu_ns": round((usage.ru_utime + usage.ru_stime) * 1e9),
                    "peak_rss_kib": usage.ru_maxrss, **counters,
                }).encode())
                os._exit(proc.returncode)
            except BaseException:
                import traceback
                traceback.print_exc()
                os._exit(1)
        os.close(writer)
        with os.fdopen(reader) as stream:
            measurements = stream.read()
        _, status = os.waitpid(pid, 0)
        output.seek(0)
        lines = output.read().decode().splitlines()
    if status:
        raise RuntimeError("\n".join(lines))
    messages = [json.loads(line) for line in lines if line.startswith("{")]
    crates = {msg["target"]["name"]: msg["fresh"] for msg in messages
              if msg["reason"] == "compiler-artifact"}
    if PROGRAM not in crates:
        raise RuntimeError("missing Cargo artifact record")
    return {**json.loads(measurements), **inventory(work / "target"),
            "cargo_fresh": crates, "rustc_commands": [line.strip() for line in lines
                if "Running `" in line and "--crate-name" in line]}


def owned_environment(work):
    tools = work / "owned-tools"
    tools.mkdir()
    (tools / "ld").symlink_to(shutil.which("ld"))
    return {**os.environ, "PATH": str(tools)}


def assert_transition(seed, result, edit, entry):
    actions = result["actions"]
    previous = seed["actions"]
    if edit in ("noop", "touch"):
        assert actions["reason"] == "source_bytes_equal"
        assert actions["functions"] == previous["functions"]
        assert actions["executed"] == []
        assert actions["validation_retained"] == ["compute", entry]
    else:
        assert actions["executed"] == EXPECTED_ACTIONS
        assert actions["functions"]["compute"]["body_with_provenance"] != previous["functions"]["compute"]["body_with_provenance"]
        if edit == "body":
            assert actions["reason"] == "source_changed_signatures_equal"
            assert actions["validation_retained"] == [entry]
            assert actions["functions"][entry] == previous["functions"][entry]
            assert actions["functions"]["compute"]["signature"] == previous["functions"]["compute"]["signature"]
        else:
            assert actions["reason"] == "signature_changed"
            assert actions["validation_retained"] == []
            assert actions["functions"]["compute"]["signature"] != previous["functions"]["compute"]["signature"]


def owned_build(work, mode, edit, language="rust"):
    source, entry = ("src/main.rs", "result") if language == "rust" else ("result.nim", "resultValue")
    env = owned_environment(work)
    launched_at = time.perf_counter_ns()
    with subprocess.Popen([BINARY, PLANNER, source, language, entry,
                           work / "owned", "compute", entry], cwd=work,
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, env=env) as proc:
        def request(expected, start=None):
            before = io_count(proc.pid)
            if start is None:
                start = time.perf_counter_ns()
            proc.stdin.write("build\n")
            proc.stdin.flush()
            if not select.select([proc.stdout], [], [], 10)[0]:
                proc.kill()
                raise RuntimeError("owned request timed out")
            reply = json.loads(proc.stdout.readline())
            wall_ns = time.perf_counter_ns() - start
            after = io_count(proc.pid)
            counters = {key: after[key] - before[key] for key in before}
            resident_peak, resident_now = memory_kib(proc.pid)
            result = {"wall_ns": wall_ns,
                      "cpu_ns": reply["cpu_ns"],
                      "peak_rss_kib": max(resident_peak, reply["children_peak_rss_kib"]),
                      "resident_peak_rss_kib": resident_peak,
                      "resident_rss_kib_after_build": resident_now,
                      "children_peak_rss_kib": reply["children_peak_rss_kib"], **counters,
                      **inventory(work / "owned"), "actions": reply["revision"],
                      "exit_status": assert_status(work / "owned/program", expected),
                      "executable_bytes": (work / "owned/program").stat().st_size}
            return result

        try:
            if mode == "incremental":
                seed = request(21)
                apply_edit(work / source, edit, language)
            result = request(EDITS[edit], launched_at if mode == "clean" else None)
            if mode == "incremental":
                assert_transition(seed, result, edit, entry)
                result["seed_actions"] = seed["actions"]
            else:
                assert result["actions"]["executed"] == EXPECTED_ACTIONS
                assert result["actions"]["validation_retained"] == []
            return result
        finally:
            proc.stdin.close()


def run(mode, edit, route, trace=False):
    with tempfile.TemporaryDirectory(prefix="laminaria-ir-") as temp:
        work = Path(temp) / "fixture"
        shutil.copytree(FIXTURE, work, ignore=shutil.ignore_patterns("target"))
        source = work / "src/main.rs"
        if mode == "clean":
            apply_edit(source, edit)
        if route == "cargo":
            if mode == "incremental":
                cargo_build(work)
                assert_status(work / "target/debug" / PROGRAM, 21)
                apply_edit(source, edit)
            result = cargo_build(work, trace)
            executable = work / "target/debug" / PROGRAM
            result["exit_status"] = assert_status(executable, EDITS[edit])
            result["executable_bytes"] = executable.stat().st_size
        else:
            result = owned_build(work, mode, edit)
        result["source_sha256"] = hashlib.sha256(source.read_bytes()).hexdigest()
        return result


def collect(pairs, pilot):
    audits = []
    for edit in EDITS:
        for mode in ("clean", "incremental"):
            probe = run(mode, edit, "cargo", trace=True)
            if bool(probe["rustc_commands"]) == (mode == "incremental" and edit == "noop"):
                raise RuntimeError(f"unexpected compilation lineage for {mode} {edit}")
            repeats = [run(mode, edit, "cargo")["wall_ns"] for _ in range(pairs)]
            audits.append({"edit": edit, "mode": mode, "probe": probe, "cargo_repeat_wall_ns": repeats,
                           # The gross upper bound credits the entire observed build to
                           # the candidate whenever rustc actually ran.
                           "gross_saveable_wall_ns": max(repeats) if probe["rustc_commands"] else 0})
    payload = {"environment_class": "container", "isa": os.uname().machine,
               "kernel": os.uname().release, "toolchains": {
        "cargo": subprocess.check_output(["cargo", "-V"], text=True).strip(),
        "rustc": subprocess.check_output(["rustc", "-vV"], text=True).strip(),
        "nim": subprocess.check_output(["nim", "-v"], text=True).strip(),
        "ld": subprocess.check_output(["ld", "-v"], text=True).strip()},
        "cargo_audits": audits, "pairs": []}
    if pilot:
        return payload
    payload["experiment_binaries_sha256"] = {
        path.name: hashlib.sha256(path.read_bytes()).hexdigest() for path in (BINARY, PLANNER)
    }
    payload["nim_semantic_checks"] = {}
    for edit in EDITS:
        with tempfile.TemporaryDirectory(prefix="laminaria-nim-") as temp:
            work = Path(temp)
            shutil.copy2(FIXTURE / "result.nim", work)
            observed = owned_build(work, "incremental", edit, language="nim")
            payload["nim_semantic_checks"][edit] = {
                key: observed[key] for key in ("actions", "seed_actions", "exit_status")
            }
    with tempfile.TemporaryDirectory(prefix="laminaria-negative-") as temp:
        work = Path(temp)
        source = work / "invalid.rs"
        source.write_bytes((FIXTURE / "src/main.rs").read_bytes().replace(
            b"compute(x: i32)", b"compute(x: i32, y: i32)"))
        output = work / "owned"
        rejected = subprocess.run([BINARY, PLANNER, source, "rust", "result", output,
                                   "compute", "result"], input="build\n", capture_output=True,
                                  text=True, env=owned_environment(work), timeout=10, check=False)
        if rejected.returncode == 0 or output.exists() or "declares 2" not in rejected.stderr:
            raise RuntimeError(f"invalid call was not rejected as expected: {rejected}")
        payload["negative_check"] = {"exit_status": rejected.returncode,
                                     "diagnostic": rejected.stderr.strip().replace(str(work), "<fixture>")}
    for edit in EDITS:
        for mode in ("clean", "incremental"):
            for index in range(pairs):
                order = ["cargo", "owned"] if index % 2 == 0 else ["owned", "cargo"]
                pair = {route: run(mode, edit, route) for route in order}
                if pair["cargo"]["cargo_fresh"][PROGRAM] != (mode == "incremental" and edit == "noop"):
                    raise RuntimeError("Cargo rebuilt an unexpected set of targets")
                if pair["cargo"]["source_sha256"] != pair["owned"]["source_sha256"]:
                    raise RuntimeError("source mismatch")
                payload["pairs"].append({"edit": edit, "mode": mode, "index": index + 1,
                                         "order": order, **pair})
    return payload


def summarize(payload):
    fields = ("wall_ns", "cpu_ns", "peak_rss_kib", "write_bytes", "retained_bytes", "allocated_bytes")
    for edit in EDITS:
        for mode in ("clean", "incremental"):
            rows = [p for p in payload["pairs"] if p["mode"] == mode and p["edit"] == edit]
            if not rows:
                continue
            print(mode, edit, len(rows))
            for field in fields:
                cargo = [row["cargo"][field] for row in rows]
                owned = [row["owned"][field] for row in rows]
                print(field, *((statistics.median(xs), min(xs), max(xs))
                    for xs in (cargo, owned, [a - b for a, b in zip(cargo, owned)])))


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--pairs", type=int, default=8)
    parser.add_argument("--pilot", action="store_true")
    parser.add_argument("--summarize", type=Path)
    args = parser.parse_args()
    if args.summarize:
        summarize(json.loads(args.summarize.read_text()))
    else:
        print(json.dumps(collect(args.pairs, args.pilot), indent=2))
