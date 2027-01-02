#!/usr/bin/env python3
"""Count bodies and syntactic reference sites in fixed alopexDB sources, without building."""
import argparse
from collections import Counter, defaultdict
from pathlib import Path
import json
import re
from subprocess import check_output

from tree_sitter import Language, Parser
import tree_sitter_rust

REVISION = "ff4148c2a906bfa221a1123a209549f22ee32088"


def git(repo, *args):
    return check_output(["rtk", "proxy", "git", "-C", str(repo), *args])


def walk(node):
    yield node
    for child in node.named_children:
        yield from walk(child)


def rust_rows(parser, path, source):
    owner = path.split("/")[1]
    for node in walk(parser.parse(source).root_node):
        if node.type != "function_item":
            continue
        body = node.child_by_field_name("body")
        name = node.child_by_field_name("name")
        if body is None or name is None:
            continue
        calls, mentions = [], []
        for expr in walk(body):
            if expr.type in {"identifier", "field_identifier"}:
                parent = expr.parent
                if not (parent.type in {"let_declaration", "parameter", "function_item"}
                        and parent.child_by_field_name("pattern") == expr):
                    mentions.append(source[expr.start_byte:expr.end_byte].decode())
            if expr.type != "call_expression":
                continue
            callee = expr.child_by_field_name("function")
            while callee:
                if callee.type == "generic_function":
                    callee = callee.child_by_field_name("function")
                elif callee.type in {"field_expression", "scoped_identifier"}:
                    callee = callee.child_by_field_name("field") or callee.child_by_field_name("name")
                else:
                    break
            calls.append(source[callee.start_byte:callee.end_byte].decode() if callee and callee.type in
                         {"identifier", "field_identifier"} else None)
        yield owner, path, source[name.start_byte:name.end_byte].decode(), calls, mentions, node.start_byte, node.end_byte


# Extract named configured atoms, excluding operators and attribute payload tokens.
CFG = re.compile(rb"\b(cfg_attr|cfg)\s*!?\s*\((.*)\)", re.S)
ATOM = re.compile(rb'([a-zA-Z_]\w*)(?:\s*=\s*"([^"]*)")?')


def cfg_atoms(source, node):
    text = source[node.start_byte:node.end_byte]
    match = CFG.search(text)
    if match is None:
        return set()
    expression = match[2]
    if match[1] == b"cfg_attr":
        depth = 0
        quoted = False
        for i, char in enumerate(expression):
            if char == ord('"'):
                quoted = not quoted
            elif not quoted and char == ord("("):
                depth += 1
            elif not quoted and char == ord(")"):
                depth -= 1
            elif not quoted and char == ord(",") and depth == 0:
                expression = expression[:i]
                break
    return {
        (name.decode(), value.decode() if value else "")
        for name, value in ATOM.findall(expression)
        if name not in {b"all", b"any", b"not", b"true", b"false"}
    }


def cfg_sites(parser, source):
    for node in walk(parser.parse(source).root_node):
        if node.type not in {"attribute_item", "inner_attribute_item", "macro_invocation"}:
            continue
        text = source[node.start_byte:node.end_byte]
        if not re.match(rb"^(?:#!?\[\s*)?cfg(?:_attr)?\s*[(!]", text):
            continue
        atoms = cfg_atoms(source, node)
        if not atoms:
            continue
        if node.type == "inner_attribute_item":
            target = node.parent
        elif node.type == "attribute_item":
            target = node.next_named_sibling
            while target and target.type in {"attribute_item", "line_comment", "block_comment"}:
                target = target.next_named_sibling
        else:
            target = node
        yield atoms, node, target


def cfg_distribution(parser, sources, by_file, rows, readers, crate_users, counts):
    groups = defaultdict(set)
    outside_body = set()
    for file, source in sources.items():
        owner = file.split("/")[1]
        for atoms, node, target in cfg_sites(parser, source):
            seeds = {
                i for i in by_file[file]
                if (target and target.start_byte <= rows[i][5] < target.end_byte)
                or (rows[i][5] <= node.start_byte < rows[i][6])
            }
            for atom in atoms:
                key = (owner, atom)
                groups[key].update(seeds)
                if not seeds:
                    outside_body.add(key)
    result = {}
    for label, pred in (
        ("feature", lambda atom: atom[0] == "feature"),
        ("other_cfg", lambda atom: atom[0] != "feature"),
    ):
        selected = {key: ids for key, ids in groups.items() if pred(key[1])}
        if selected:
            result[label] = {
                "direct_body_sites": distribution([len(ids) for ids in selected.values()]),
                "direct_with_unique_readers": distribution([len(reach(readers, ids)) for ids in selected.values()]),
                "crate_domain_ceiling": distribution([
                    sum(counts[c] for c in reach(crate_users, [key[0]])) for key in selected
                ]),
                "scenarios_with_non_body_cfg": sum(key in outside_body for key in selected),
            }
    return result


def local_edges(lock, owners):
    result = {owner: set() for owner in owners}
    for block in lock.split("[[package]]")[1:]:
        name = re.search(r'^name = "([^"]+)"', block, re.M)[1]
        if name not in owners or "\nsource =" in block:
            continue
        deps = re.search(r"dependencies = \[(.*?)\]", block, re.S)
        if deps:
            result[name].update(d.split()[0] for d in re.findall(r'"([^"]+)"', deps[1]) if d.split()[0] in owners)
    return result


def reach(graph, start):
    seen = set(start)
    todo = list(seen)
    while todo:
        for node in graph.get(todo.pop(), ()):
            if node not in seen:
                seen.add(node)
                todo.append(node)
    return seen


def distribution(values):
    values = sorted(values)
    n = len(values)
    return {
        "samples": n,
        "p50": (values[(n - 1) // 2] + values[n // 2]) / 2,
        "p90": values[(9 * n + 9) // 10 - 1],
        "max": values[-1],
    }


def run(repo):
    parser = Parser(Language(tree_sitter_rust.language()))
    paths = git(repo, "ls-tree", "-rz", "--name-only", REVISION, "--", "crates").decode().split("\0")
    paths = [p for p in paths if re.fullmatch(r"crates/[^/]+/(src/.+\.rs|build\.rs)", p)]
    rows = []
    sources = {path: git(repo, "show", f"{REVISION}:{path}") for path in paths}
    for path, source in sources.items():
        rows.extend(rust_rows(parser, path, source))
    counts = Counter(row[0] for row in rows)
    crate_dependencies = local_edges(git(repo, "show", f"{REVISION}:Cargo.lock").decode(), counts)
    crate_users = defaultdict(set)
    for owner, deps in crate_dependencies.items():
        for dep in deps:
            crate_users[dep].add(owner)
    allowed = {owner: reach(crate_dependencies, [owner]) for owner in counts}
    by_crate_name = defaultdict(list)
    by_file = defaultdict(set)
    for i, (owner, file, name, _, _, _, _) in enumerate(rows):
        by_crate_name[owner, name].append(i)
        by_file[file].add(i)
    # These unique-name edges form a reproducible scope model, not a typed call graph.
    readers = defaultdict(set)
    refs = Counter()
    unique = Counter()
    mentions_by_crate = Counter()
    visible_function_names = {
        owner: {name for dep, name in by_crate_name if dep in allowed[owner]}
        for owner in counts
    }
    for i, (owner, _, _, names, mentions, _, _) in enumerate(rows):
        refs[owner] += len(names)
        mentions_by_crate[owner] += sum(name in visible_function_names[owner] for name in mentions)
        for name in names:
            candidates = [j for dep in allowed[owner] for j in by_crate_name.get((dep, name), ())]
            if len(candidates) == 1:
                readers[candidates[0]].add(i)
                unique[owner] += 1
    emitted = {
        owner: {"bodies": counts[owner], "calls": refs[owner], "named_reference_candidates": mentions_by_crate[owner],
                "unique_name_calls": unique[owner],
                "local_domain": sorted(reach(crate_users, [owner])),
                "domain_bodies": sum(counts[c] for c in reach(crate_users, [owner]))}
        for owner in sorted(counts)
    }
    return {
        "revision": REVISION,
        "crates": emitted,
        "one_body": distribution([1] * len(rows)),
        "one_declaration_with_readers": distribution([len(reach(readers, [i])) for i in range(len(rows))]),
        "file_with_readers": distribution([len(reach(readers, group)) for group in by_file.values()]),
        "crate_reverse_domain": distribution([r["domain_bodies"] for r in emitted.values()]),
        "cfg_reads": cfg_distribution(parser, sources, by_file, rows, readers, crate_users, counts),
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("alopex_repository", type=Path)
    print(json.dumps(run(parser.parse_args().alopex_repository), ensure_ascii=False, indent=2))
