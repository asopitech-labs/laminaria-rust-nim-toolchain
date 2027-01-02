#!/usr/bin/env python3
"""Walk rust-analyzer LSIF definition edges from an inference function."""
import argparse
from bisect import bisect_left
from collections import defaultdict
import hashlib
import json
from pathlib import Path
import re
import subprocess
from urllib.parse import unquote, urlsplit

from tree_sitter import Language, Parser
import tree_sitter_rust


def walk(node):
    yield node
    for child in node.named_children:
        yield from walk(child)


def location(document, area):
    return (document, area["start"]["line"], area["start"]["character"])


def unpack_index(lines):
    vertices = {}
    contains, next_result, definition_result, items = {}, {}, {}, defaultdict(set)
    for row in map(json.loads, lines):
        key = row["label"]
        if row["type"] == "vertex":
            vertices[row["id"]] = row
        elif key == "contains":
            contains.update((child, row["outV"]) for child in row["inVs"])
        elif key == "next":
            next_result[row["outV"]] = row["inV"]
        elif key == "textDocument/definition":
            definition_result[row["outV"]] = row["inV"]
        elif key == "item":
            items[row["outV"]].update(row["inVs"])
    documents = {}
    for key, vertex in vertices.items():
        if vertex["label"] == "document":
            uri = urlsplit(vertex["uri"])
            if uri.scheme == "file":
                documents[key] = Path(unquote(uri.path)).resolve()
    definitions = defaultdict(set)
    for area, doc in contains.items():
        if doc not in documents or vertices[area]["label"] != "range":
            continue
        result = next_result.get(area, area)
        destinations = items.get(definition_result.get(result), ())
        for target in destinations:
            if contains.get(target) in documents and vertices[target]["label"] == "range":
                definitions[location(documents[doc], vertices[area])].add(
                    location(documents[contains[target]], vertices[target])
                )
    return set(documents.values()), definitions


def point(source_lines, node, end=False):
    row, column = node.end_point if end else node.start_point
    units = len(source_lines[row][:column].decode().encode("utf-16-le")) // 2
    return row, units


def callee_site(lines, call):
    callee = call.child_by_field_name("function")
    while callee is not None:
        child = {
            "generic_function": "function", "field_expression": "field", "scoped_identifier": "name",
        }.get(callee.type)
        if not child:
            return point(lines, callee)
        callee = callee.child_by_field_name(child)
    return None


def scan_files(files, definitions):
    parser = Parser(Language(tree_sitter_rust.language()))
    indexes = defaultdict(list)
    for loc, targets in definitions.items():
        indexes[loc[0]].append((loc[1:], targets))
    operations = {}
    dispatches = {}
    for path in sorted(files):
        if path.suffix != ".rs" or not path.is_file():
            continue
        source = path.read_bytes()
        lines = source.splitlines(keepends=True)
        indexed = sorted(indexes[path])
        positions = [pos for pos, _ in indexed]
        for node in walk(parser.parse(source).root_node):
            if node.type not in {"function_item", "function_signature_item"}:
                continue
            name = node.child_by_field_name("name")
            body = node.child_by_field_name("body")
            if not name:
                continue
            loc = (path, *point(lines, name))
            label = source[name.start_byte:name.end_byte].decode()
            refs, unknown, calls = set(), set(), []
            if body is None:
                unknown.add(("signature-only", *loc))
            else:
                begin = bisect_left(positions, point(lines, node))
                end = bisect_left(positions, point(lines, body, end=True))
                for site, targets in indexed[begin:end]:
                    # Include typed function references flowing through values, not just call syntax.
                    for target in targets:
                        if target != loc:
                            refs.add((site, target))
                for expr in walk(body):
                    if expr.type == "macro_invocation":
                        unknown.add(("macro expansion", path, *point(lines, expr)))
                    if expr.type == "call_expression":
                        site = callee_site(lines, expr)
                        candidates = definitions.get((path, *site), ()) if site is not None else ()
                        if candidates:
                            calls.append((site, candidates))
                        else:
                            unknown.add(("unresolved call", path, *point(lines, expr)))
            operations[loc] = (label, refs, unknown)
            dispatches[loc] = calls
    for loc, calls in dispatches.items():
        for site, candidates in calls:
            if not any(candidate in operations for candidate in candidates):
                operations[loc][2].add(("unclassified dispatch or constructor", loc[0], *site))
    return operations


def trace(operations, entry, entry_file):
    initial = [loc for loc, contents in operations.items()
               if contents[0] == entry and (entry_file is None or loc[0] == entry_file)]
    if len(initial) != 1:
        raise SystemExit(f"Expected one typed root {entry}; found {len(initial)}")
    visited, pending, reads, gaps = set(), initial.copy(), set(), set()
    while pending:
        loc = pending.pop()
        if loc in visited:
            continue
        visited.add(loc)
        _, refs, unknown = operations[loc]
        gaps.update(unknown)
        for site, target in refs:
            reads.add((loc, site, target))
            if target in operations:
                pending.append(target)
    return {
        "root": list(initial[0]),
        "functions": [[*loc, operations[loc][0]] for loc in sorted(visited)],
        "function_edges": sorted((caller, site, target) for caller, site, target in reads
                                 if target in operations),
        "typed_references": sorted(reads),
        "unresolved": sorted(gaps),
    }


def prepare_partial_project(directory):
    crates = sorted(path for path in directory.iterdir() if (path / "src/lib.rs").is_file())
    names = {path.name.rsplit("-", 1)[0]: idx for idx, path in enumerate(crates)}
    project = directory / "rust-project.json"
    if project.exists():
        raise SystemExit(f"Partial project must use an empty descriptor path: {project}")
    roots = []
    for path in crates:
        manifest = (path / "Cargo.toml").read_text()
        dependencies = []
        for alias, body in re.findall(r"^\[dependencies\.([^\]]+)\]\n(.*?)(?=^\[|\Z)",
                                      manifest, re.M | re.S):
            package = re.search(r'^package = "([^"]+)"', body, re.M)
            name = package[1] if package else alias
            if name in names:
                dependencies.append({"crate": names[name], "name": alias.replace("-", "_")})
        roots.append({
            "display_name": path.name.rsplit("-", 1)[0].replace("-", "_"),
            "root_module": str(path.relative_to(directory) / "src/lib.rs"),
            "deps": dependencies, "edition": "2024", "cfg": [], "env": {}, "is_workspace_member": True,
        })
    if not roots:
        raise SystemExit(f"No unpacked crates in {directory}")
    project.write_text(json.dumps({"crates": roots}))
    return project


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("lsif", type=Path)
    parser.add_argument("--entry", default="infer_query_with_inspect")
    parser.add_argument("--entry-file", type=Path)
    projects = parser.add_mutually_exclusive_group()
    projects.add_argument("--project", type=Path, help="detached rust-project.json input for prebuilt RA")
    projects.add_argument("--partial-crates", type=Path, help="unpacked .crate sources for a partial probe")
    parser.add_argument("--analyzer", type=Path, help="absolute path of prebuilt rust-analyzer")
    parser.add_argument("--analyzer-sha256", help="expected hash of the prebuilt analyzer")
    parser.add_argument("--require-closed", action="store_true", help="fail on unresolved analysis boundaries")
    args = parser.parse_args()
    project = prepare_partial_project(args.partial_crates) if args.partial_crates else args.project
    if project:
        if not args.analyzer or not args.analyzer_sha256:
            parser.error("--project requires --analyzer and --analyzer-sha256")
        if hashlib.sha256(args.analyzer.read_bytes()).hexdigest() != args.analyzer_sha256:
            raise SystemExit("rust-analyzer binary differs from the recorded input")
        with args.lsif.open("w") as index:
            subprocess.run(["rtk", "proxy", str(args.analyzer.resolve()), "lsif",
                            str(project.resolve()), "--num-threads", "2"], stdout=index, check=True)
    with args.lsif.open() as index:
        files, definitions = unpack_index(index)
    entry_file = args.entry_file.resolve() if args.entry_file else None
    report = trace(scan_files(files, definitions), args.entry, entry_file)
    print(json.dumps(report, default=str, indent=2, ensure_ascii=False))
    if args.require_closed and (report["unresolved"] or args.partial_crates):
        raise SystemExit("Typed trace is partial or still has unresolved boundaries")


if __name__ == "__main__":
    main()
