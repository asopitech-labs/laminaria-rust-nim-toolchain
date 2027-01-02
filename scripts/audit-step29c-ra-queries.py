#!/usr/bin/env python3
"""Conservative tracked-query inventory for the pinned Step 2.9c RA frontend."""
import argparse
from collections import defaultdict
from concurrent.futures import ThreadPoolExecutor
import hashlib
import io
import json
from pathlib import Path
import re
import tarfile
from urllib.request import urlopen

ROOT = Path(__file__).resolve().parents[1]
REVISION = "28ea28964d5e8630bceedf6edb1bc86b325add4a"
FIXED = re.compile(r'^(name|version|checksum) = "([^"]+)"$', re.M)
COMMENTS_OR_LITERAL = re.compile(r'//[^\n]*|/\*.*?\*/|(?:br|r)(#*)".*?"\1|"(?:\\.|[^"\\])*"', re.S)
ATTRIBUTE = r"#\s*\[(?:[^\[\]]|\[[^\[\]]*\])*\]"
TRACKED_ATTRIBUTE = r"#\s*\[\s*(?:salsa::)?tracked\b(?:[^\[\]]|\[[^\[\]]*\])*\]"
TRACKED = re.compile(
    rf"{TRACKED_ATTRIBUTE}(?:\s*{ATTRIBUTE})*\s*(?:pub(?:\s*\([^)]*\))?\s*)?"
    r"(?:async\s+)?(?:(?:fn\s+(\w+))|(?:impl|struct|enum)\b|(\w+)\s*:)",
    re.S,
)
WORD = re.compile(r"\b[A-Za-z_]\w*\b")

# Each explicit path corresponds to a state family in the design table.
SOURCE_FAMILIES = {
    "ra_ap_base_db": {"editioned_file_id": "source", "lib": "source"},
    "ra_ap_hir_def": {
        "attrs": "attrs", "expr_store/body": "body", "expr_store/lower": "body",
        "expr_store/scope": "scope", "import_map": "source", "item_tree": "source",
        "lang_item": "lang", "lib": "source", "nameres": "source",
        "nameres/assoc": "source", "signatures": "signature",
        "unstable_features": "source", "upvars": "nested", "visibility": "source",
    },
    "ra_ap_hir_expand": {
        "declarative": "source", "lib": "source", "proc_macro": "source", "span_map": "source",
    },
    "ra_ap_hir-analysis": {
        "drop": "derived", "dyn_compatibility": "derived", "layout": "derived",
        "layout/adt": "derived", "layout/target": "derived", "specialization": "derived",
    },
    "ra_ap_hir_ty": {
        "builtin_derive": "impl", "consteval": "derived", "infer": "nested",
        "lower": "derived", "method_resolution": "impl-index", "mir/lower": "derived",
        "mir/monomorphization": "derived", "next_solver/util": "derived",
        "opaques": "nested", "representability": "derived", "variance": "derived",
    },
}
LOWER_FAMILIES = {
    "trait_environment_query": "trait-env", "fn_sig_for_fn": "signature",
    "fn_sig_for_struct_constructor": "signature", "fn_sig_for_enum_variant_constructor": "signature",
    "field_types_query": "field", "field_types_with_diagnostics": "field",
    "value_ty": "declared", "ty_with_diagnostics": "declared",
    "type_for_const_with_diagnostics": "declared", "type_for_static_with_diagnostics": "declared",
    "type_for_type_alias_with_diagnostics": "declared",
    "generic_defaults_with_diagnostics": "declared",
    "impl_self_ty_query": "impl", "impl_self_ty_with_diagnostics": "impl",
    "impl_trait_query": "impl", "impl_trait_with_diagnostics": "impl",
}
FAMILY_LABELS = {
    "body": "本体の式表現", "scope": "式スコープと resolver", "signature": "シグネチャ",
    "trait-env": "trait 環境", "impl-index": "impl の索引", "lang": "lang item",
    "attrs": "属性と属性フラグ", "field": "フィールドの型",
    "declared": "宣言の型とジェネリクスの既定値", "impl": "impl の自己型と trait 参照",
    "nested": "入れ子の定数、opaque の隠れた型、upvar",
    "derived": "評価・配置・型の補助問い合わせ",
    "source": "構文・モジュール・展開の補助問い合わせ",
}


def packages():
    for block in (ROOT / "Cargo.lock").read_text().split("[[package]]")[1:]:
        package = dict(FIXED.findall(block))
        name = package["name"]
        if "checksum" not in package or not re.search(r'^ "salsa",?$', block, re.M):
            continue
        if not name.startswith("ra_ap_"):
            raise SystemExit(f"Unclassified external Salsa consumer: {name}")
        yield package


def read_sources(package, cache):
    name, version, checksum = (package[k] for k in ("name", "version", "checksum"))
    file = f"{name}-{version}.crate"
    archive = cache / file if cache else None
    if archive is not None and archive.is_file():
        data = archive.read_bytes()
    else:
        with urlopen(f"https://static.crates.io/crates/{name}/{file}", timeout=30) as response:
            data = response.read()
    if hashlib.sha256(data).hexdigest() != checksum:
        raise SystemExit(f"Cargo.lock checksum mismatch: {file}")
    if archive is not None and not archive.exists():
        archive.write_bytes(data)
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as package_tar:
        metadata = json.load(package_tar.extractfile(f"{name}-{version}/.cargo_vcs_info.json"))
        if metadata["git"]["sha1"] != REVISION:
            raise SystemExit(f"Wrong upstream revision: {file}")
        files = {}
        for member in package_tar.getmembers():
            path = Path(member.name)
            if member.isfile() and len(path.parts) > 2 and path.parts[1] == "src" and path.suffix == ".rs":
                files[Path(*path.parts[1:]).as_posix()] = package_tar.extractfile(member).read().decode()
    return name, files


def without_literals(source):
    return COMMENTS_OR_LITERAL.sub(lambda match: re.sub(r"[^\n]", " ", match[0]), source)


def audit(sources):
    words = set()
    for name, files in sources:
        if name == "ra_ap_hir_ty":
            for file, source in files.items():
                if file in ("src/infer.rs", "src/next_solver.rs") or file.startswith(("src/infer/", "src/next_solver/")):
                    words.update(WORD.findall(without_literals(source)))
    rows = defaultdict(list)
    for name, files in sources:
        for file, source in sorted(files.items()):
            text = without_literals(source)
            matches = list(TRACKED.finditer(text))
            attribute_count = len(re.findall(TRACKED_ATTRIBUTE, text))
            if attribute_count != len(matches):
                raise SystemExit(f"Unrecognized tracked attribute in {name}/{file}")
            for match in matches:
                symbol_group = 1 if match[1] else 2
                function = match[symbol_group]
                if not function:
                    continue
                stem = file.removeprefix("src/").removesuffix(".rs")
                family = SOURCE_FAMILIES.get(name, {}).get(stem)
                if family is None:
                    raise SystemExit(f"Unclassified tracked query: {name}/{file}::{function}")
                if name == "ra_ap_hir_ty" and stem == "lower":
                    family = LOWER_FAMILIES.get(function, family)
                line = text.count("\n", 0, match.start(symbol_group)) + 1
                rows[name, file, family].append((function, line, function in words))
    return rows


def render(rows, count):
    total = sum(len(items) for items in rows.values())
    direct = sum(item[2] for items in rows.values() for item in items)
    out = [
        "# Step 2.9c rust-analyzer の tracked 問い合わせ照合台帳",
        "",
        f"固定リビジョン `{REVISION}`。Cargo.lock で Salsa に直接依存する RA {count} パッケージの配布ソースを照合。",
        f"tracked 宣言 {total} 件。infer・next_solver に同じ綴りがある候補は {direct} 件。",
        "",
        "★ は対象ソースに同じ識別子がある候補。DB の委譲メソッド・型を介した呼び出し・同名の別関数もあるため、",
        "★のない宣言も候補から除かない。これは定義の保守的な全目録で、型解決済みの実行時呼び出し頻度は表さない。",
        "番号は配布ソースの関数名の行。「補助問い合わせ」の48宣言も設計文書では一件ずつ状態・キーと対応する。",
        "",
        "| パッケージとファイル | 移行先 | tracked 関数・生成アクセサー（配布ソース行） |",
        "| --- | --- | --- |",
    ]
    for (name, file, family), items in sorted(rows.items()):
        functions = "、".join(f"`{fun}`:{line}{'★' if direct_hit else ''}" for fun, line, direct_hit in items)
        out.append(f"| `{name}/{file}` | {FAMILY_LABELS[family]} | {functions} |")
    return "\n".join(out) + "\n"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cache", type=Path, help="optional directory of locked .crate archives")
    args = parser.parse_args()
    if args.cache:
        args.cache.mkdir(parents=True, exist_ok=True)
    with ThreadPoolExecutor(max_workers=6) as pool:
        sources = list(pool.map(lambda package: read_sources(package, args.cache), packages()))
    rows = audit(sources)
    if not rows:
        raise SystemExit("No tracked queries were discovered")
    doc = (ROOT / "docs/02-research-areas/compiler/step-29c-change-and-impact.md").read_text()
    for (package, path, family), functions in rows.items():
        if family in {"source", "derived"}:
            crate = package.removeprefix("ra_ap_").replace("_", "-")
            for name, line, _ in functions:
                anchor = f"crates/{crate}/{path}#L{line})"
                if f"[{name}]" not in doc or anchor not in doc:
                    raise SystemExit(f"Missing individual A6 state row: {package}/{path}:{line}::{name}")
        elif f"| {FAMILY_LABELS[family]} |" not in doc:
            raise SystemExit(f"Missing A6 state row in the design: {FAMILY_LABELS[family]}")
    print(render(rows, len(sources)), end="")


if __name__ == "__main__":
    main()
