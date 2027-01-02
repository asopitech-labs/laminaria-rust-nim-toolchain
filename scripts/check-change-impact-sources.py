#!/usr/bin/env python3
"""Check the source attestations and executable tests in the design table."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import hashlib
from html.parser import HTMLParser
import io
import json
import os
from pathlib import Path
import re
import tarfile
from urllib.parse import urldefrag, urlsplit
from urllib.request import Request, urlopen

ROOT = Path(__file__).resolve().parents[1]
DESIGN = ROOT / "docs/02-research-areas/compiler/step-29c-change-and-impact.md"
RECORDS = DESIGN.with_name("step-29c-change-impact-sources.json")
OFFLINE = DESIGN.with_name("step-29c-change-impact-offline.md")
INVENTORY = DESIGN.with_name("step-29c-ra-query-inventory.md")
URL = re.compile(r"https?://[^\s)\]>`]+")
REFERENCE = re.compile(r"\[([a-z][a-z0-9-]+)\](?!\()")


def require(condition, message):
    if not condition:
        raise SystemExit(message)


def check_location(cell, test=False):
    match = re.fullmatch(r"`([^`]+)`#`(\w+)`", cell)
    require(match, f"Invalid location: {cell}")
    file, symbol = match.groups()
    path = (ROOT / file).resolve()
    require(path.is_relative_to(ROOT) and path.is_file(), f"Missing repository file: {file}")
    prefix = r"#\[test\]\s*fn\s+" if test else r"\bfn\s+"
    require(re.search(prefix + re.escape(symbol) + r"\b", path.read_text()),
            f"Missing {'test' if test else 'function'}: {file}#{symbol}")


def sha256(data):
    return hashlib.sha256(data).hexdigest()


def read_source(fetch):
    request = Request(fetch, headers={
        "User-Agent": "laminaria-source-check",
        "Accept": "application/vnd.github+json" if "api.github.com/" in fetch else "*/*",
    })
    try:
        with urlopen(request, timeout=40) as response:
            data = response.read()
    except OSError as error:
        raise SystemExit(f"Cannot retrieve source {fetch}: {error}") from error
    require(data, f"No source content: {fetch}")
    # Issue comments and reactions are not the evidence cited by the design.
    if "api.github.com/repos/" in fetch:
        record = json.loads(data)
        return json.dumps([record["title"], record["body"]], ensure_ascii=False).encode()
    return data


def fetch_location(url):
    base = urldefrag(url).url
    parts = urlsplit(base)
    if parts.netloc == "github.com" and "/blob/" in parts.path:
        path = parts.path.strip("/").replace("/blob/", "/", 1)
        return "https://raw.githubusercontent.com/" + path
    if parts.netloc == "codeberg.org" and "/src/commit/" in parts.path:
        return base.replace("/src/commit/", "/raw/commit/", 1)
    issue = re.fullmatch(r"/([^/]+/[^/]+)/(issues|pull)/(\d+)", parts.path)
    if parts.netloc == "github.com" and issue:
        return f"https://api.github.com/repos/{issue[1]}/issues/{issue[3]}"
    if base == "https://docs.rs/crate/ra-ap-rustc_next_trait_solver/0.170.1/source/src/solve/search_graph.rs":
        package = "ra-ap-rustc_next_trait_solver"
        return f"https://static.crates.io/crates/{package}/{package}-0.170.1.crate"
    return base


class VisibleSourceText(HTMLParser):
    """Read prose independently of changing HTML scripts, styles and attributes."""

    def __init__(self):
        super().__init__()
        self.text = []
        self.hidden = None

    def handle_starttag(self, tag, attrs):
        if tag in {"script", "style"}:
            self.hidden = tag

    def handle_endtag(self, tag):
        if self.hidden == tag:
            self.hidden = None

    def handle_data(self, data):
        if self.hidden is None:
            self.text.append(data)


def evidence_bytes(data, form):
    if form == "bytes":
        return data
    require(form == "visible-html" and b"<html" in data[:1024].lower(), "Expected a prose HTML source")
    parser = VisibleSourceText()
    html = data.decode("utf-8", errors="replace")
    # SPLASH adds a hidden notification container with the server clock.
    html = re.sub(r'<div id="messages-placeholder"[^>]*>.*?</div>', "", html, flags=re.S)
    parser.feed(html)
    return " ".join(" ".join(parser.text).split()).encode()


def assert_symbols(source, symbols, fetch):
    if fetch.endswith((".rs", ".zig", ".crate")):
        pattern = r"\bfn\s+{}\b"
    elif fetch.endswith(".py"):
        pattern = r"\bdef\s+{}\b"
    else:
        pattern = r"\b(?:class|struct|mod)\s+{}\b|(?:^|\s|::){name}\s*\("
    for symbol in symbols:
        name = re.escape(symbol)
        require(re.search(pattern.format(name, name=name), source),
                f"Missing upstream symbol {symbol}: {fetch}")


def check_payload(fetch, record, data):
    expected = evidence_bytes(data, record["form"])
    require(sha256(expected) == record["sha256"], f"Source differs: {fetch}")
    if record["symbols"]:
        if fetch.endswith(".crate"):
            with tarfile.open(fileobj=io.BytesIO(data)) as archive:
                member = next(m for m in archive.getnames() if m.endswith("/src/solve/search_graph.rs"))
                data = archive.extractfile(member).read()
        assert_symbols(data.decode(), record["symbols"], fetch)


def check_source(item, cache, online):
    fetch, record = item
    path = cache / sha256(fetch.encode())
    if online:
        data = read_source(fetch)
        check_payload(fetch, record, data)
        tmp = path.with_suffix(f".{os.getpid()}.tmp")
        tmp.write_bytes(data)
        tmp.replace(path)
    else:
        require(path.is_file(), f"Missing cached source {fetch}; populate with --online --cache {cache}")
        data = path.read_bytes()
        check_payload(fetch, record, data)
    return data if record["symbols"] or record.get("claims") else None


def verified_bindings(design):
    proposed = design.split("### 実装前に合意する試験対応", 1)[1].split("\n## ", 1)[0]
    prototype = design.split("## 設計と出典・検証の対応表", 1)[1].split("\n## ", 1)[0]
    states = design.split("### 段2から段3へ渡す A6 の入力", 1)[1].split("\n### ", 1)[0]
    bindings = {}
    for name, section in (("proposed", proposed), ("prototype", prototype), ("state", states)):
        rows = [row for row in list(table_rows(section))[1:]]
        evidence = {"rows": rows}
        if name == "proposed":
            evidence["specs"] = re.findall(r"^#### (.*?)\n(.*?)(?=^#### |^\x60local-ci|\Z)",
                                           section, re.M | re.S)
        bindings[name] = sha256(json.dumps(evidence, ensure_ascii=False).encode())
    cited_identifiers = [
        re.findall(r"`([^`]+)`", line)
        for line in design.splitlines()
        if URL.search(line) or REFERENCE.search(line)
    ]
    bindings["cited-identifiers"] = sha256(json.dumps(cited_identifiers, ensure_ascii=False).encode())
    research = design.split("## 出典ごとの研究メモ", 1)[1].split("\n## ", 1)[0]
    bindings["reviewed-research"] = sha256(research.encode())
    bindings["reviewed-design"] = sha256(design.encode())
    return bindings


def local_test_fingerprints(design):
    section = design.split("## 設計と出典・検証の対応表", 1)[1].split("\n## ", 1)[0]
    result = {}
    for _, _, _, cell in list(table_rows(section))[1:]:
        file, symbol = re.fullmatch(r"\x60([^\x60]+)\x60#\x60(\w+)\x60", cell).groups()
        source = (ROOT / file).read_text()
        start = re.search(rf"#\[test\]\s*fn\s+{re.escape(symbol)}\s*\(", source)
        require(start is not None, f"Missing linked test: {cell}")
        # These recorded Rust tests are top-level or straight members of a test module.
        indent = " " * (start.start() - source.rfind("\n", 0, start.start()) - 1)
        end = re.search(rf"(?m)^{indent}\}}\s*$", source[start.end():])
        require(end is not None, f"Missing end of linked test: {cell}")
        text = source[start.start():start.end() + end.end()].rstrip()
        result[cell] = sha256(text.encode())
    return result


def check_bindings(design, expected):
    require(verified_bindings(design) == expected, "Reviewed source-to-test binding changed")


def check_inventory(inventory, expected):
    require(sha256(inventory.encode()) == expected, "Tracked inventory changed; regenerate and review")


def check_claims(design, claims, payloads):
    for name, claim in claims.items():
        paragraphs = [line for line in design.splitlines() if line.startswith(claim["prefix"])]
        require(len(paragraphs) == 1 and sha256(paragraphs[0].encode()) == claim["sha256"],
                f"Reviewed source explanation changed: {name}")
        for symbol, source in claim["symbols"].items():
            require(symbol in paragraphs[0], f"Cited symbol changed: {name}/{symbol}")
            if payloads:
                fetch, first, last, declaration = source
                excerpt = "\n".join(payloads[fetch].decode().splitlines()[first - 1:last])
                require(re.search(rf"\b{re.escape(declaration)}\b", excerpt),
                        f"Cited declaration missing near source location: {name}/{declaration}")


def symbol_registration(source_evidence, research_symbols):
    return sha256(json.dumps({
        "source": {fetch: record["symbols"] for fetch, record in source_evidence.items()},
        "inline": research_symbols,
    }, sort_keys=True, ensure_ascii=False).encode())


def check_legacy_cache(records, cache):
    for name, record in records.items():
        path = cache / sha256(record["fetch"].encode())
        require(path.is_file(), f"Missing cached source for {name}")
        require(sha256(path.read_bytes()) == record["sha256"],
                f"Registered source fingerprint differs: {name}")


def reviewed_decisions(design):
    """Find reviewable source support without requiring citations for local policy."""
    references = dict(re.findall(r"^\[([a-z][a-z0-9-]+)\]: (https://\S+)", design, re.M))
    def cited(text):
        return sorted(set(URL.findall(text)) | {references[k] for k in REFERENCE.findall(text) if k in references})

    decisions = {}
    research = design.split("## 出典ごとの研究メモ", 1)[1].split("\n## ", 1)[0]
    for section in re.split(r"^### ", research, flags=re.M)[1:]:
        heading, _, body = section.partition("\n")
        decisions[f"研究／{heading}"] = {"text": body.strip(), "urls": cited(body)}
    for label, heading, source_column in (
        ("A6", "### 段2から段3へ渡す A6 の入力", 3),
        ("設計・検査", "### 実装前に合意する試験対応", 1),
        ("試作", "## 設計と出典・検証の対応表", 0),
    ):
        end = "\n### " if label == "A6" else "\n## "
        section = design.split(heading, 1)[1].split(end, 1)[0]
        for row in list(table_rows(section))[1:]:
            sources = cited(row[source_column])
            if not sources:
                continue
            identifier = row[0] if label != "試作" else (REFERENCE.findall(row[0]) or [row[0]])[0]
            name = f"{label}／{identifier}"
            require(name not in decisions, f"Duplicate source decision: {name}")
            decisions[name] = {"text": " | ".join(row), "urls": sources}
    return decisions


def source_excerpt(data, locator, form):
    kind, value = locator
    if kind == "line":
        first, last = value
        lines = data.decode("utf-8").splitlines()
        require(1 <= first <= last <= len(lines), f"Source line range absent: {value}")
        return "\n".join(lines[first - 1:last]).encode()
    if kind == "text":
        normalized = evidence_bytes(data, form).decode("utf-8")
        require(value in normalized, f"Source passage missing: {value[:80]}")
        return value.encode()
    if kind == "pdf-section":
        # The section is a human-readable locator in the fingerprinted edition.
        require(data.startswith(b"%PDF") and value, f"Invalid PDF section: {value}")
        return data
    if kind == "archive-edition":
        require(data.startswith(b"\xfd7zXZ\x00") and value, f"Invalid release archive: {value}")
        return data
    raise SystemExit(f"Unknown citation locator: {kind}")


def check_decision_sources(design, decisions, source_evidence, cache=None):
    expected = reviewed_decisions(design)
    require(expected.keys() == decisions.keys(), "Design decisions differ from the checked source map")
    for name, decision in expected.items():
        record = decisions[name]
        require(sha256(decision["text"].encode()) == record["text_sha256"],
                f"Reviewed decision changed: {name}")
        require(decision["urls"] and set(record["sources"]) == set(decision["urls"]),
                f"Missing decision-to-source passage: {name}")
        for url, excerpt in record["sources"].items():
            fetch = fetch_location(url)
            require(fetch in source_evidence and re.fullmatch(r"[a-f0-9]{64}", excerpt["sha256"]),
                    f"Unregistered citation passage: {url}")
            if cache is not None:
                data = (cache / sha256(fetch.encode())).read_bytes()
                actual = source_excerpt(data, excerpt["locator"], source_evidence[fetch]["form"])
                require(sha256(actual) == excerpt["sha256"], f"Citation passage changed: {name}: {url}")


def self_test(design, bindings, fetches, payloads, claims, inventory_hash):
    old_test = "`crates/laminaria-run/tests/llvm_ir_backend/typed_impact.rs`#`step29c_edit_impact_against_clean_build`"
    unrelated = "`crates/laminaria-run/tests/llvm_ir_backend/typed.rs`#`step29b_native_artifact_kinds_and_prebuilt_links`"
    check_location(unrelated, test=True)
    for kind, before, after in (
        ("未確認の上流関数", "try_mark_previous_green", "this_query_does_not_exist"),
        ("無関係な既存テスト", old_test, unrelated),
    ):
        candidates = [
            line for line in design.splitlines()
            if line.startswith("| [") and before in line
        ]
        require(candidates, f"No subject to mutate: {kind}")
        line = candidates[0]
        changed = design.replace(line, line.replace(before, after), 1)
        try:
            check_bindings(changed, bindings)
        except SystemExit:
            print(f"detected mutation: {kind}")
        else:
            raise SystemExit(f"Mutation was accepted: {kind}")
    for before, after, kind in (
        ("`unique_concrete_method`", "`unknown_concrete_method`", "CHA の関数名"),
        ("`Sema.lookupInNamespace`", "`Sema.unknown_lookup`", "Zig の関数名"),
        ("`InternPool`", "`UnknownInternPool`", "Zig の型名"),
        ("`try_mark_previous_green`", "`unknown_red_green`", "red-green の関数名"),
        ("旧依存の検証を切り上げて", "旧依存の検証を最後まで続けてから", "red-green の説明反転"),
    ):
        # Only mutate the research claim; keep the corresponding source bytes unchanged.
        require(before in design, f"Missing mutation input: {before}")
        changed = design.replace(before, after, 1)
        try:
            check_claims(changed, claims, payloads)
            check_bindings(changed, bindings)
        except SystemExit:
            print(f"detected mutation: {kind}")
        else:
            raise SystemExit(f"Mutation was accepted: {kind}")
    changed_inventory = re.sub(r"`[^`]+`:\d+★?", "", INVENTORY.read_text())
    try:
        check_inventory(changed_inventory, inventory_hash)
    except SystemExit:
        print("detected mutation: 台帳の関数名全削除")
    else:
        raise SystemExit("Mutation was accepted: empty query inventory")
    if payloads:
        for fetch, payload in payloads.items():
            if not fetches[fetch]["symbols"]:
                continue
            for kind, data, evidence in (
                ("上流の関数の実在", payload,
                 {**fetches[fetch], "symbols": ["laminaria_nonexistent_upstream_query"]}),
                ("オフラインの期待指紋", payload, {**fetches[fetch], "sha256": "0" * 64}),
            ):
                try:
                    check_payload(fetch, evidence, data)
                except SystemExit:
                    print(f"detected mutation: {kind}")
                else:
                    raise SystemExit(f"Mutation was accepted: {kind}")
            break

def table_rows(section):
    for line in section.splitlines():
        if line.startswith("| ") and not line.startswith("| ---"):
            yield [cell.strip() for cell in line.strip("|").split("|")]


def check_proposed(design, records, urls):
    title = "### 実装前に合意する試験対応"
    require(title in design, "Missing proposed verification table")
    section = design.split(title, 1)[1].split("\n## ", 1)[0]
    headings = set(re.findall(r"^#### (.+)$", section, re.M))
    anchors = {re.sub(r"[^\w -]", "", heading.lower()).replace(" ", "-"): heading
               for heading in headings}
    covered = set()
    elements = set()
    for element, source, code, test in list(table_rows(section))[1:]:
        require(element and element not in elements, f"Duplicate or empty design element: {element}")
        elements.add(element)
        keys = set(REFERENCE.findall(source))
        links = set(URL.findall(source))
        require((keys or links) and keys <= records.keys() and links <= urls,
                f"Unrecorded proposed source: {source}")
        check_location(code)
        match = re.fullmatch(r"\[([^\]]+)\]\(#([^)]+)\)", test)
        require(match is not None and anchors.get(match[2]) == match[1],
                f"Missing proposed test specification: {test}")
        heading = "#### " + match[1] + "\n"
        spec = section.split(heading, 1)[1].split("\n#### ", 1)[0]
        require(spec.strip(), f"Empty proposed test specification: {test}")
        covered.add(match[1])
    require(elements and covered == headings, "Proposed tests and design elements differ")
    return len(elements)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--online", action="store_true", help="retrieve every source and verify pinned bytes")
    parser.add_argument("--self-test", action="store_true", help="verify that deliberate mutations fail")
    parser.add_argument("--cache", type=Path, default=Path(os.environ.get(
        "STEP29C_SOURCE_CACHE", ROOT / ".git/step-29c-source-cache")),
        help="offline cache of previously verified source bytes")
    parser.add_argument("--require-cache", action="store_true", help="verify every cached upstream source offline")
    args = parser.parse_args()
    design = DESIGN.read_text()
    records = json.loads(RECORDS.read_text())
    claims = records.pop("_research_claims")
    decisions = records.pop("_decision_sources")
    symbols_hash = records.pop("_registered_symbols_sha256")
    research_symbols = records.pop("_research_symbols")
    inventory_hash = records.pop("_inventory_sha256")
    declared_urls = records.pop("_document_urls")
    source_evidence = records.pop("_source_evidence")
    bindings = records.pop("_verified_bindings")
    require(symbol_registration(source_evidence, research_symbols) == symbols_hash,
            "Registered upstream symbol inventory changed")
    test_fingerprints = records.pop("_local_test_fingerprints")
    urls = set(URL.findall(design)) | set(URL.findall(OFFLINE.read_text()))
    require(len(declared_urls) == len(set(declared_urls)), "Duplicate document URL records")
    require(urls == set(declared_urls),
            f"Document/source URL difference: {sorted(urls ^ set(declared_urls))}")
    for url in sorted(urls):
        parts = urlsplit(url)
        require(parts.scheme == "https" and parts.hostname and not parts.username,
                f"Invalid source URL: {url}")
    proposed = check_proposed(design, records, urls)
    table = design.split("## 設計と出典・検証の対応表", 1)[1].split("\n## ", 1)[0]
    used = set()
    rows = 0
    for line in table.splitlines():
        if not line.startswith("| ["):
            continue
        source, decision, code, test = (cell.strip() for cell in line.split("|")[1:-1])
        keys = re.findall(r"\[([a-z][a-z0-9-]+)\]", source)
        require(keys and all(key in records for key in keys), f"Unrecorded source: {source}")
        require(decision.startswith(("採用。", "見送り。")), f"Missing decision: {decision}")
        check_location(code)
        check_location(test, test=True)
        used.update(keys)
        rows += 1
    require(rows and used == records.keys(), "Source attestation keys differ from the design table")
    for name, record in records.items():
        require(re.fullmatch(r"https://[^\s]+", record["fetch"]), f"Invalid source URL: {name}")
        require(re.fullmatch(r"[a-f0-9]{64}", record["sha256"]), f"Missing SHA-256: {name}")
        if record["pinned"]:
            match = re.fullmatch(r"https://raw\.githubusercontent\.com/([^/]+/[^/]+)/([a-f0-9]{40})/(.+)", record["fetch"])
            require(match, f"Source revision is not pinned: {name}")
            repository, revision, path = match.groups()
            require(record["link"] == f"https://github.com/{repository}/blob/{revision}/{path}",
                    f"Link must point to the attested file: {name}")
        else:
            require(record["link"] == record["fetch"], f"Link must point to the attested page: {name}")
        require(f"[{name}]: {record['link']}" in design, f"Reference link differs for {name}")
    check_bindings(design, bindings)
    require(local_test_fingerprints(design) == test_fingerprints, "Linked local test body changed")
    fetches = {fetch_location(url) for url in urls} | {r["fetch"] for r in records.values()}
    require(fetches == source_evidence.keys(), "Source evidence keys differ from cited files")
    for fetch, evidence in source_evidence.items():
        require(re.fullmatch(r"[a-f0-9]{64}", evidence["sha256"]), f"Missing source fingerprint: {fetch}")
    payloads = {}
    if args.online or args.require_cache:
        if args.online:
            args.cache.mkdir(parents=True, exist_ok=True)
        with ThreadPoolExecutor(max_workers=6) as pool:
            verified = pool.map(lambda item: check_source(item, args.cache, args.online), source_evidence.items())
            payloads = {fetch: data for fetch, data in zip(source_evidence, verified) if data is not None}
    checked_cache = args.cache if args.online or args.require_cache else None
    if checked_cache is not None:
        check_legacy_cache(records, checked_cache)
    check_decision_sources(design, decisions, source_evidence, checked_cache)
    states_section = design.split("### 段2から段3へ渡す A6 の入力", 1)[1].split("\n### ", 1)[0]
    states = list(table_rows(states_section))[1:]
    require(all(len(row) == 5 and all(row) for row in states),
            "Every A6 state needs key, reads, upstream procedure and confirmation")
    require(len({row[0] for row in states}) == len(states), "Duplicate A6 state")
    check_inventory(INVENTORY.read_text(), inventory_hash)
    check_claims(design, claims, payloads or None)
    mentioned = set(re.findall(r"(?<!`)`([^`\n]+)`(?!`)", design))
    require(set(research_symbols) <= mentioned, "A reviewed upstream identifier is missing")
    if payloads:
        for token, fetch in research_symbols.items():
            name = re.split(r"::|\.", token)[-1]
            require(fetch in payloads and re.search(rf"\b{re.escape(name)}\b", payloads[fetch].decode()),
                    f"Research identifier absent from fixed source: {token}")
    if args.self_test:
        self_test(design, bindings, source_evidence, payloads, claims, inventory_hash)
    mode = "retrieved" if args.online else "cache-verified" if args.require_cache else "recorded"
    print(f"change/impact design: {proposed} proposed decisions; {rows} prototype test references; "
          f"{len(urls)} {mode} document URLs; {len(decisions)} decision/source groups")


if __name__ == "__main__":
    main()
