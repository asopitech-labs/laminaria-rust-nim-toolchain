# alopexDB 全体を LAMINARIA 独自フロントエンド・共有グラフ・LLVM 受け渡しで速く・小さくビルドするための設計と 3 フェーズ計画

- 改訂：2026-12-29（JST）。2026-12-29 14:16 JST のオーナー確定方針を反映。
- Step 2.9a 以降の型付きフロントエンド、公開 CLI の移行と全体計測は [Step 2.9a の移行計画](../../02-research-areas/compiler/step-29a-typed-frontend.md#移行の合格条件) に従う。[コンパイラ所有契約](../../01-foundations/compiler-ownership-contract.md#frontend-component-reuse-and-semantic-ownership) が再利用する部品との境界を定める。
- 正本とする既存の全体設計（再発明せず本計画の土台にする）：
  - **全体設計思想**：一つの型付き依存グラフ上での増分・同時解決（`docs/01-foundations/joint-symbol-schedule-layout-design_ja.md`、near-term program「one typed dependency graph with incremental joint resolution」）。
  - **エンティティモデル（[#71](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/71)・[#82](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/82)）**：`docs/02-research-areas/compiler/laminaria-entity-model_ja.md` が確定した Rust 側 10 エンティティ（`Cgu` を意図的に除外）と **A0〜A12**、Nim 側 **N1〜N9**（[#76](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/76)）、foreign-native **F1〜F6**（[#71](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/71)・[#73](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/73)）。
  - **全体ビルドフロー（[#74](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/74)）**：Rust A1〜A12・Nim N1〜N9・foreign-native F1〜F6 の完全並行と、唯一の収束点 **A12（リンク）**。
  - **物理実行設計（[#83](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/83)・[#89](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/89)）**：A0・A1・N1 の同時着手、Nim planner サブプロセス + Rust 依存レディ実行器（`run_compiler_work_plan`）、意味解析済み IR 層（A6/A7）での状態保持と A9〜A10 のデマンド駆動化。
- **オーナーの確定方針（不変の大原則、2026-12-29 JST）**：
  1. **Cargo と `rustc` は一切使わない（14:16 JST 確定）**：「`rustc` は使うな」「Cargo と `rustc` の組み合わせがダメだから、このプロジェクトを作っている。」`rustc` CLI・`rustc_driver`・`RUSTC_WRAPPER`・`cargo` 呼び出しはすべて本線から撤回・排除する。フロントエンド（A1〜A6）・共有型付きグラフ・単相化（A7）・共通 IR・受け渡し（A9）・CAS 状態保持は **LAMINARIA 自身が所有** する。
  2. **LLVM は使い続ける（10:11 JST 確定）**：LLVM の最適化コード生成は十分に高速であり、即席の独自機械語生成で同等の性能は出ない（[#68](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/68) の独自生成は LLVM 比 2.7〜3.0 倍遅く本線から外した）。中核の課題は **LAMINARIA 独自の共通 IR と共有グラフから LLVM（A10）へどう渡すか** である。
  3. **全体最適と 3 フェーズ検証分離（10:14〜10:27 JST 確定）**：工程ごとの局所最適をやめ、検証を **Phase 1（方式・論理・モデル検査、ビルドなし）→ Phase 2（実装の正しさ・小さな反例のみ）→ Phase 3（節目の alopexDB 全体ビルドで時間とディスクを同時判定）** に厳格に分離する。対象は Linux x86_64。

---

## 1. 全体アーキテクチャ：Cargo/rustc なし → 独自共通 IR → LLVM 受け渡し

```
[Rust ソース / Cargo.toml / Cargo.lock]  [Nim ソース / .nimble]  [C/C++ ソース / ヘッダ]
            │ (A1〜A5: 独自発見)               │ (N1〜N4)              │ (F1〜F3)
            ▼                                  ▼                       ▼
  A6: LAMINARIA 独自フロントエンド         N5〜N7: 独自 Nim IR     F4: clang -emit-llvm
      (公開インターフェース / 非インライン本体を構造分離)
            │
            ▼
  A7: 共有型付きグラフ & クレート横断 単一所有単相化 (InstantiationKey、Cgu なし)
            │
            ▼
  A8〜A9: 独自共通 IR → LLVM IR (.ll / .bc) 直接生成 (InstantiationKey 1:1 → LoweredModule)
            │
            ▼
  A10: LLVM 最適化・コード生成 (opt + llc -filetype=obj / 将来 libLLVM C API) → NativeObject (.o)
            │
            ▼
  単一 CAS (意味 IR + .bc/.o を内容アドレスで 1 回だけ保持・安全退避)
            │
            ▼
  A12: ld.lld 直接リンク (Rust / Nim / foreign-native の唯一の収束点) → LinkedArtifact
```

### 各境界の確定事項

- **A6（意味解析と公開／本体分離）**：Cargo/`rustc` のスカラー `crate_hash`（SVH）や `.rmeta` を一切使わず、LAMINARIA 独自の意味解析が **公開インターフェース（署名・型レイアウト・`#[inline]`／ジェネリック定義）** と **非インライン本体** を別エンティティとして出力する。これにより `DirtyReason::BodyOnly` 時の下流 A6/A10 スキップが構文木推測（`syn` ハック）ではなく意味論的に健全になる。
- **A7（クレート横断単一所有単相化）**：`Cgu` をエンティティへ戻さず、依存クローズ全体で `InstantiationKey` の単一所有者を LLVM 実行前に確定する（[#14](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/14)・[#52](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/52) の 3,304 重複シンボルを構造的に解消）。
- **A9 → A10（LLVM 受け渡し）**：`InstantiationKey` 1 つにつき 1 `LoweredModule` として LLVM IR（`.ll` / `.bc`）を直接出力し、`laminaria-bootstrap:latest` に導入済みの **LLVM 14.0.6（`opt`・`llc -filetype=obj`・`llvm-as`・`llvm-link`）** へ渡す。並列バッチ切り出し・ワーカースレッド配分（`1 LLVMContext = 1 thread`、`llvm-internals-observed_ja.md` §5.1）は A10 の実行スケジューリング都合としてエンティティから分離する。将来サブプロセス起動が支配的になった場合は `docker/bootstrap.Dockerfile` へ `llvm-14-dev` を追加し `libLLVM` C API（`llvm-sys` / `inkwell`）へインプロセス移行する。
- **A11〜A12（シンボル登録と直接リンク）**：`NativeObject` のシンボルを冪等に一意登録し、`rustc` を経由せず **`ld.lld`（LLVM LLD 14.0.6）** で決定論的順序リンクを行う（[#59](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/59)・[#66](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/66)・[#69](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/69)）。
- **ディスク最小化（単一 CAS と退避）**：状態保持は意味解析済み IR 層（A6/A7）に置き、`rustc` の `incremental/`（`alopex-sql` だけで 162.9 MB）や rlib 間の多重コピーを存在させない。生成物（`.bc`/`.o`）は単一 CAS に 1 回だけ保存し、pull 駆動の退避（#62/#67 `disk_tiering`）で不要中間物を安全に回収する。

---

## 2. 既存資産の棚卸しと alopexDB 全体ビルドまでのギャップ（2026-12-29 時点）

### 既に動いている LAMINARIA 独自資産（`rustc` / Cargo 不使用）

| 資産 | 場所（`main` / 未統合ブランチ） | 現在の到達範囲 |
|---|---|---|
| 独自共通 IR・検証器・変換・評価器 | `crates/laminaria-ir/src/{types,validate,interpreter,transform/}.rs` | `Program` / `FnFact` / `Expr` / `Stmt` + `Provenance`。宣言サブセット（`SUBSET.md`：`i32` 演算・分岐・ローカル・関数呼び出し）で検証・変換・実行可能 |
| 独自 Rust / Nim フロントエンド | `crates/laminaria-ir/src/{rust_frontend,nim_frontend,rust_generic_demand,rust_generic_fold}.rs`、`origin/codex/product-persistent-ir` | `rustc`/`nim` を呼ばずにソースから直接 `Program` へ下ろす（`product-persistent-ir` に単位条件分岐・式文・通常 `main` 返却の拡張あり） |
| 共有グラフ中核（#86/#87） | `crates/laminaria-ir/src/{monomorphization,invalidation,monomorphization_invalidation_link}.rs` | `InstantiationKey`・`MonomorphizationWorklist`・`DirtyReason` が `main` 統合済み |
| クロスエコシステム発見（A1/N1/F1） | `crates/laminaria-ir/src/{discover,rust_dependency_discover,cfg_predicate,nim_export_discover,nimble_*_discover,c_header_discover,foreign_discover,ffi_reachability}.rs` | Cargo/`rustc`/`nimble`/`cc` を呼ばずに依存・`cfg`・C ヘッダ・FFI 到達性を発見可能 |
| 共有グラフ実行骨格 & 形式モデル | `crates/laminaria-run/src/llvm_handoff.rs` と `llvm_handoff/items.rs`、`formal/tla/compiler/LlvmHandoffBoundary.tla`（`9ce3659`）、`crates/laminaria-plan` + `nim-planner` | 6 不変条件・6/6 変異検出を TLA+ で検証済み。Step 2.9a 時点の所有項目経路は `ItemHandoff` から `LlvmIrBackend` を使う。 |
| コンテナ内 LLVM ツールチェーン | `laminaria-bootstrap:latest` | Debian LLVM 14.0.6（`opt`・`llc`・`llvm-as`・`llvm-link`・`clang`・`ld.lld`・`libLLVM-14.so.1`）完備。`llvm-14-dev`（C API ヘッダ）のみ未導入 |

### alopexDB 全体（Rust + Nim + C/C++）を Cargo/rustc なしでビルドするために不足している構成要素

1. **A9 LLVM IR 出力器と `LlvmIrBackend`**：計画当初の入口は共通 IR から LLVM IR を直接出力して `opt` + `llc` + `ld.lld` に渡すことだった。Step 2.9a 時点では `llvm_ir_target.rs`、`ItemHandoff`、`LlvmIrBackend` がこの所有項目経路を実装している。公開 CLI の `build` は Step 2.9d′ で接続する。
2. **A1〜A6 独自 Rust フロントエンドの言語カバレッジ拡張（最大の技術課題）**：現在の `rust_frontend.rs` は `SUBSET.md` の極小サブセットと fixture 専用認識器にとどまる。実クレート（`alopex-core`・`alopex-sql`・`alopex-cli` と推移依存）を `rustc` なしで通すには、モジュール解決・`macro_rules!`／proc-macro 実行・`cfg` 評価・構造体／列挙型／ジェネリック／トレイト／クロージャの型検査と ABI レイアウト・所有権／Drop 意味論・`build.rs` の独自グラフ実行・`core`/`alloc`/`std` の IR／オブジェクト供給を段階的に実装する必要がある。
3. **N1〜N9（Nim）および F1〜F6（C/C++）の LLVM 受け渡し統合**：`alopex-sql` の Nim 連鎖と `aws-lc-sys` 等の C 依存を、Cargo を介さずに `laminaria-ir` / `clang -emit-llvm` 経由で A12（`ld.lld`）へ合流させる。
4. **セッション横断の永続 CAS と `disk_tiering`**：現在プロセス内メモリにとどまる `LlvmHandoff` 状態をディスク永続化し、`origin/codex/issue67-real-artifact-comparison` の `SharedSymbolGraph` / `disk_tiering` 知見を取り込んで不要生成物を安全に回収する。

---

## 3. 既存実測の参照データ（Phase 3 比較用の一次ベースライン、再計測不要）

以下は過去の alopexDB 実測（`06cd9594` 付近および `alopex-db/alopex` 参照）であり、Phase 3 で「系全体の時間とディスクがどれだけ縮んだか」を判定する際の参照内訳として保持する。

| 観点 | 既存の実測値 | 出典 |
|---|---|---|
| 全体クリティカルパス（`alopex-cli`） | wall 215.4 秒、CPU 1,157.3 秒、平均並列度 5.37（12 論理コア）。pipelining 込み理論 CP 156.6 秒（86.1%） | [#59](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/59) |
| A10（LLVM / codegen） | `alopex-core`（CGU=1）28.246 秒中 `LLVM_passes` 21.206 秒（75.1%）。`alopex-sql` CPU 50.895 秒中 `LLVM_module_codegen_emit_obj` 12.26 秒・`LLVM_passes` 6.53 秒 | [#14](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/14)、[#51](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/51) |
| A7 重複（クレート横断） | 39 rlib で全定義シンボル 23,653（ユニーク 20,349）、余分なコピー **3,304 個**（単相化 2,893、インライン 411）。`alopex-core` 単相化アイテムの 69% が `core/alloc/std` 由来 | [#14](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/14)、[#52](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/52) |
| 増分（本体のみ編集） | `alopex-core::RowKeyRange::new` 本体変更で下流 `alopex-sql` まで再コンパイル 5.03 秒（Cargo 参考：clean `target/` 4.04 GB → 増分 4.59 GB、`incremental/` のみで 1.10 GB → 1.66 GB） | [#6](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/6)、2026-12-29 参照計測 |

---

## 4. 3 フェーズ実行計画（Phase 1 → Phase 2 → Phase 3）

### Phase 1：方式・論理の検証（ビルドなし・モデル検査と契約確定）

- **目的**：Cargo/`rustc` を一切使わずに、共有グラフの 6 不変条件（単一所有・A0 ゲート・BodyOnly 下流スキップ・増分健全性・A12 単一収束・CAS 退避安全性）が LAMINARIA 独自 IR → LLVM IR 境界で成り立つことを実装前に確定する。
- **完了・進行事項**：
  1. `formal/tla/compiler/LlvmHandoffBoundary.tla`（`9ce3659`）で 6 不変条件・6/6 変異検出を約 11 万状態で検証済み。
  2. `a6-boundary-phase1-analysis.md` および本設計文書から `rustc` / `rustc_driver` / `RUSTC_WRAPPER` / Cargo 経路を完全に撤回し、`laminaria-bootstrap:latest` 内の LLVM 14.0.6 ツールチェーン事実確認を完了。
  3. `AGENTS.md` 最上位に不変の大方針を明記。
- **合格条件**：設計・モデル・契約に `rustc`/Cargo 依存が 0 件であり、A6 公開／本体分離・A7 単一所有・A9 1:1 LLVM IR 出力・A10 LLVM・A12 `ld.lld` の接続仕様が一貫していること。

### Phase 2：実装の検証（正しさテストと小さな反例のみ・alopexDB 全体ビルドは回さない）

各ステップの合格条件は **正しさ（設計どおりの挙動と反例 0 件）** とし、速度・ディスク計測や alopexDB 全体再ビルドは行わない。

- **Step 2.1（最初の実装ステップ）：独自共通 IR → LLVM IR（`.ll`）出力器と `LlvmIrBackend` の接続**
  - `crates/laminaria-ir` に `llvm_ir_target.rs` を追加し、`Program` → 有効な LLVM IR テキスト（`.ll`）を直接生成する（`rustc`・Cargo 一切不使用）。
  - `crates/laminaria-run/src/llvm_handoff.rs` の `LlvmIrBackend`（`opt` + `llc -filetype=obj` + `ld.lld`）で共通 IR の所有項目をコンパイルし、直接リンクする。Step 2.9a 時点の項目単位の受け渡しには `ItemHandoff` を使う。
  - **正しさ検証（小さな複数ユニット反例）**：(a) 非インライン本体のみの編集で下流 A6/A10 再実行 0 件かつ `ld.lld` 再リンク後の実行結果一致、(b) 公開署名・ジェネリック・インライン変更で下流へ正しく伝播、(c) 複数ユニットから参照される同一 `InstantiationKey` の LLVM コンパイルが最大 1 回、(d) CAS 退避後も生存生成物が破損しないこと。
- **Step 2.2：永続 CAS・セッション横断状態・`run_compiler_work_plan` 統合**
  - `LlvmHandoff` の状態と CAS をディスク永続化し、別セッション再開時にも `BodyOnly` 再利用と安全な退避（`disk_tiering`）が機能することをテストで検証。
  - `laminaria-plan` / `nim-planner` / `run_compiler_work_plan` と接続し、A0/A1/N1 同時着手と A12 単一収束を通す。
- **Step 2.3：独自フロントエンド（A1〜A6 / N1〜N9 / F1〜F6）の段階的拡張**
  - `origin/codex/product-persistent-ir` の再利用可能な IR 拡張（単位条件分岐・式文・通常 `main` 返却）を取り込みつつ、Rust 独自フロントエンドを実クレート対応へ段階拡張する（モジュール・マニフェスト解決 → 構造体／列挙型／ジェネリック／トレイト → マクロ／`cfg` → `build.rs` と `core`/`alloc`/`std` 供給 → Nim / C の A12 合流）。
  - 各言語スライスで「公開インターフェース／非インライン本体の意味論的分離」を維持し、小さな反例テストで健全性を確認する。

### Phase 3：効率・速さの検証（節目での alopexDB 全体ビルド・少数回のみ）

- **開始条件**：Phase 2 により、Cargo と `rustc` を一切使わずに alopexDB 実ワークスペース（`alopex-core`・`alopex-sql`・`alopex-cli`）をビルドし既存テストを通せること。
- **検証内容**：同一リビジョン（Linux x86_64）で clean ビルドおよび `RowKeyRange::new` 本体のみ編集増分ビルドを少数回だけ実行し、**全体時間（clean / 増分）** と **生成・保持される全ファイルの総ディスク容量（CAS + 最終バイナリ、`rustc` の `incremental/` なし）** の両方が系として縮んだかを判定する。必要に応じて `llvm-14-dev` 追加による `libLLVM` C API インプロセス化や ThinLTO Action Graph（#15）の寄与を節目で評価する。

---

## 5. 参照した一次資産

- `main`（`ce82851` 時点）：`crates/laminaria-ir`、`crates/laminaria-plan`、`crates/laminaria-run/src/llvm_handoff.rs`、`formal/tla/compiler/LlvmHandoffBoundary.tla`（`9ce3659`）、`docs/01-foundations/compiler-ownership-contract.md`、`docs/02-research-areas/compiler/laminaria-entity-model_ja.md`、`backend-pipeline-whiteboxing_ja.md`、`llvm-rediscovery-research_ja.md`。
- 未統合ブランチ：`origin/codex/product-persistent-ir`（独自 IR/フロントエンド拡張のみ参照、Darwin 直接機械語生成は本線外）、`origin/codex/issue67-real-artifact-comparison`（`SharedSymbolGraph`・`disk_tiering`・`llvm-internals-observed_ja.md` のみ参照、`rustc-driver-poc` は本線外）。
- GitHub issue：#3、#5、#6、#14、#15、#50、#51、#52、#54、#58、#59、#60、#62、#66、#67、#68、#69、#71、#73、#74、#76、#82、#83、#84、#85、#86、#87、#89、#92。
