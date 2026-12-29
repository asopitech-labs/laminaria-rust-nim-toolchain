# A6 境界の方式・論理検証（Phase 1）：Cargo/rustc 経路の破綻根拠と LAMINARIA 独自フロントエンド→LLVM 受け渡し設計

- 作成：2026-12-29（JST）、初回記録 `ce82851`。
- 改訂：2026-12-29 14:16 JST オーナー確定方針反映（**「rustc は使うな」「cargo と rustc の組み合わせがダメだから、このプロジェクトを作っている。」**）。
- フェーズ：**Phase 1（方式・論理の検証）**。alopexDB 全体のビルドや速度・ディスク計測は行わない。

> **重要（方針撤回記録）**：初版（`ce82851`）の §4〜§7 にあった「`RUSTC_WRAPPER` + nightly `rustc_driver` で A6 公開インターフェースを取り、`rustc` の出力を流用する」推奨案は **完全に撤回する**。Cargo および `rustc`（`rustc` CLI・`rustc_driver`・`RUSTC_WRAPPER` を含む）は LAMINARIA のビルド経路で一切使用しない。
> 初版の §3 で得た実測事実は、**なぜ Cargo + `rustc` の組み合わせが構造的に不適格であるか**を示す一次証拠として以下に保存する。

---

## 1. なぜこの検証をしたか

`5d87358` → `f870296` → `749eef4` の 3 回の反復で、構文木（`syn`）だけで外部 `rustc` の公開インターフェースやリンク依存を推測するやり方（`crates/laminaria-run/src/llvm_handoff/cargo.rs` / `projection.rs`）を独立再現レビューにかけた結果、3 回連続で別の誤再利用や挙動差（マクロ内 `mod`、型マクロに隠れた `impl Trait`、`cfg` raw 文字列、無名定数・クロージャ番号ずれ、`--extern force:` の副作用）が発生した。

この反証により、**「外部 `rustc` をブラックボックスとして呼び、その外側で構文木から公開境界を当て推量する」構成は、健全性と下流スキップを両立できない**ことが観測から確定した。

---

## 2. 過去資産とのつながり（再発見ではない）

- **Cargo + `rustc` の構造的欠陥（既存観測）**：
  - [#6](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/6)：スカラー `crate_hash`（SVH）により、非インライン本体変更で下流クレートまで再コンパイルされる。
  - [#14](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/14)・[#52](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/52)：クレート単位 `Cgu` 分割により 39 rlib 間で 3,304 個の重複シンボルが発生する。
  - [#54](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/54)：`.rmeta` の 38.2% がゼロバイトであり、不要な内部情報を含む。
- **LAMINARIA 自身が既に所有している独自資産（`main` および未統合ブランチ）**：
  - `crates/laminaria-ir`：`rustc` / `nim` を一切呼ばずに Rust / Nim ソースを共通 IR（`Program` / `FnFact` / `Expr` / `Stmt` + `Provenance`）へ下ろす独自フロントエンド（`rust_frontend.rs` / `nim_frontend.rs`）、`#86/#87` の共有グラフ中核（`InstantiationKey` / `MonomorphizationWorklist` / `DirtyReason`）、およびクロスエコシステム発見器（`rust_dependency_discover.rs` / `cfg_predicate.rs` / `nimble_*_discover.rs` / `c_header_discover.rs` / `ffi_reachability.rs`）。
  - `crates/laminaria-run/src/llvm_handoff.rs`：バックエンド非依存の共有グラフ実行骨格 `LlvmHandoff<B: NativeBackend>`（公開インターフェース／本体ダイジェスト分離、`DirtyReason::BodyOnly`、単一所有 `InstantiationKey`、CAS 退避）。
  - `formal/tla/compiler/LlvmHandoffBoundary.tla`（`9ce3659`）：6 つの不変条件（単一所有・A0 ゲート・BodyOnly 下流スキップ・増分健全性・A12 単一収束・CAS 退避安全性）と 6/6 変異検出を約 11 万状態で検証済み。
  - 未統合ブランチ `origin/codex/product-persistent-ir`（単位条件分岐・式文・通常 `main` 返却の独自 IR 拡張）、`origin/codex/issue67-real-artifact-comparison`（`SharedSymbolGraph`・`disk_tiering`・`llvm-internals-observed_ja.md`）。

---

## 3. Cargo + `rustc` が構造的にダメである観測事実（`ce82851` 実測の保存）

極小クレート構成（`stable rustc`、Linux x86_64 コンテナ内）での観測事実は、Cargo + `rustc` をラップ・流用しても根本解決にならないことを裏付けている。

1. **`.rmeta` は非インライン本体の 1 行編集でも変わる**：`pub fn compute() -> i32` の本体を `41` → `42` に変えるだけで `.rmeta` の 68 バイトが変化（SVH・メタデータハッシュ汚染）。`.rmeta` の全体ハッシュでは `BodyOnly` を判定できない。
2. **`rustc` 経由のリンクは SVH 不一致（`E0460`）で破綻する**：上流の非インライン本体だけを再コンパイルして古い下流 `.rlib` と混ぜると、ABI もシンボル名も変わっていないにもかかわらず `rustc` がリンクを拒否する。
3. **一方、v0 シンボル名と直接リンク自体は `BodyOnly` に耐える**：非インライン本体変更ではシンボル名が変わらず、`ld.lld` でオブジェクトを直接リンクすれば下流を再コンパイルせずに正しい実行結果が得られる（`#[inline]` / ジェネリック本体のみ下流へ伝播が必要）。

**結論**：問題の本質は LLVM でもリンカーでもなく、**クレート閉鎖と SVH を前提にした Cargo + `rustc` のアーキテクチャそのもの**にある。だからこそ LAMINARIA は Cargo も `rustc` も使わず、A1〜A9 を自ら所有して LLVM（A10）と `ld.lld`（A12）へ直接渡す。

---

## 4. 採用方式：LAMINARIA 独自フロントエンド → 共通 IR → LLVM 受け渡し

| 工程 | 所有者 | 役割と境界契約 |
|---|---|---|
| **A1〜A5** | LAMINARIA（独自） | Cargo/Nimble/C のマニフェスト・ロック・依存・`cfg`・FFI 到達性の直接解決（Cargo / `nimble` 不使用） |
| **A6（意味解析）** | LAMINARIA（独自フロントエンド） | Rust / Nim / C ソースを直接パース・名前解決・マクロ展開・型検査し、**公開インターフェース（署名・型レイアウト・`#[inline]`／ジェネリック定義）** と **非インライン関数本体** を構造的に分離した意味 IR を生成（`syn` 推測を廃止） |
| **A7（単相化）** | LAMINARIA（共有グラフ） | 依存クローズ全体で `InstantiationKey` の単一所有者を LLVM 実行前に確定（`Cgu` を導入しない） |
| **A8〜A9（LLVM 受け渡し準備）** | LAMINARIA（独自 IR → LLVM IR） | `InstantiationKey` 1 つにつき 1 `LoweredModule` として **LLVM IR（`.ll` / `.bc`）を直接生成**。非インライン本体のみの編集時は `DirtyReason::BodyOnly` として下流 A6/A10 を 0 件に保つ |
| **A10（最適化・コード生成）** | **LLVM** | `laminaria-bootstrap:latest` 内の **LLVM 14.0.6（`opt` + `llc -filetype=obj`）** で `.ll`/`.bc` → ネイティブ `.o` を生成（将来 `llvm-14-dev` 導入後は `libLLVM` C API でインプロセス化し `1 LLVMContext = 1 thread` 実行） |
| **CAS（単一保存層）** | LAMINARIA（永続ストア） | 意味 IR（A6/A7）と生成物（`.bc`/`.o`）を内容アドレスで 1 回だけ保持し、不要中間物を安全に退避 |
| **A12（リンク）** | **`ld.lld`（LLVM LLD 14.0.6）** | Rust（A1〜A11）・Nim（N1〜N9）・foreign-native（F1〜F6）の唯一の収束点。`rustc` を経由せずオブジェクトを直接リンク |

---

## 5. `laminaria-bootstrap:latest` 内の LLVM ツールチェーン事実確認（`rustc` 不使用）

2026-12-29 に `hayabusa-dbook` 上の `laminaria-bootstrap:latest`（Debian bookworm-slim、Linux x86_64）で実測確認した構成：

- **導入済み（そのまま A10 / A12 に利用可能）**：
  - `opt` / `llc` / `llvm-as` / `llvm-dis` / `llvm-link` / `llvm-ar` / `llvm-nm` / `llvm-objdump` / `llvm-config`：すべて **Debian LLVM 14.0.6**（`/usr/bin/`、ビルド済みターゲットに `X86`・`AArch64`・`WebAssembly` を含む）
  - `clang` / `clang++`：**Debian clang 14.0.6**（`x86_64-pc-linux-gnu`、F1〜F6 の C/C++ 入力にも利用可能）
  - `ld.lld` / `lld`：**Debian LLD 14.0.6**（A12 直接リンク）
  - `libLLVM-14.so.1`（`libllvm14` ランタイム）
- **未導入（将来のインプロセス化時に追加対象）**：
  - `llvm-14-dev`（`/usr/lib/llvm-14/include/llvm-c/` の C API ヘッダは現状なし）。Phase 2 の初期実装ではコンテナ改修なしで `opt` + `llc -filetype=obj` + `ld.lld` 経路から着手し、サブプロセス起動コストが支配的になった段階で `docker/bootstrap.Dockerfile` へ `llvm-14-dev` を追加して `libLLVM` C API へ移行する。

---

## 6. 形式モデル（TLA+）との整合

`formal/tla/compiler/LlvmHandoffBoundary.tla`（`9ce3659`）が検証している 6 つの不変条件（`InvSingleOwnerAndAtMostOnceLlvm`、`InvA0GatesA9`、`InvBodyOnlySkipsDownstream`、`InvIncrementalSoundness`、`InvSingleConvergenceAtA12`、`InvCasEvictionSafety`）は、`rustc` に一切依存しない抽象境界モデルである。LAMINARIA 独自フロントエンド → 共通 IR → LLVM IR（A9）→ LLVM（A10）→ CAS → `ld.lld`（A12）への切り替え後も、これら 6 不変条件がそのまま実装の契約となる。

---

## 7. 次の Phase 2（実装の検証）への接続

詳細な 3 フェーズ計画は `docs/03-work-items/design/alopexdb-owned-pipeline-blockers-and-plan.md` に統合した。Phase 2 の最初の実装ステップは、既存の `crates/laminaria-ir`（共通 IR）から **LLVM IR（`.ll`）を直接吐く `llvm_ir_target`** と、`opt` + `llc` + `ld.lld` で動作する **`LlvmIrBackend`（`rustc`・Cargo 一切不使用）** を `LlvmHandoff` に接続し、小さな複数ユニット反例で 6 不変条件の正しさを確かめることである。
