# alopexDB 全体を LAMINARIA の共有グラフで速く・小さくビルドするための LLVM 受け渡し設計と実装計画

- 改訂：2026-12-29（JST）。基準は main `a0525ae`。
- 正本とする既存の全体設計（再発明せず本計画の土台にする）：
  - **全体設計思想**：一つの型付き依存グラフ上での増分・同時解決（`docs/01-foundations/joint-symbol-schedule-layout-design_ja.md`、near-term program「one typed dependency graph with incremental joint resolution」）。
  - **エンティティモデル（[#71](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/71)・[#82](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/82)）**：`docs/02-research-areas/compiler/laminaria-entity-model_ja.md` が確定した Rust 側 10 エンティティ（`Cgu` を意図的に除外）と **A0〜A12**、Nim 側 **N1〜N9**（[#76](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/76)）、foreign-native **F1〜F6**（[#71](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/71)・[#73](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/73)）。
  - **全体ビルドフロー（[#74](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/74)）**：Rust A1〜A12・Nim N1〜N9・foreign-native F1〜F6 の完全並行と、唯一の収束点 **A12（リンク）**。
  - **物理実行設計（[#83](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/83)・[#89](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/89)）**：A0・A1・N1 の同時着手、Nim planner サブプロセス + Rust 依存レディ実行器（`run_compiler_work_plan`）、意味解析済み IR 層（A6/A7）での状態保持と A9〜A10 のデマンド駆動化。
- オーナーの方針訂正（2026-12-29 JST）：
  1. **LLVM は使い続ける**：LLVM の最適化コード生成は十分に高速であり、即席の独自機械語生成で同等の実行性能は出ない（[#68](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/68) でも独自生成は LLVM 比 2.7〜3.0 倍遅い）。`a0525ae` 版の CP1「alopex-core の LLVM 工程を #68 の独自生成で置換する」方針は撤回する。中核の課題は **#71/#74/#83 の共有グラフから LLVM（A10）へどう渡すか** である。
  2. **局所最適を廃し全体最適で進める**：工程ごとに測って最大ボトルネックを一つずつ潰す進め方は誤り（[#59](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/59)「局所最適は全体最適と矛盾する」）。全体設計は既に #71/#74/#83 にあり、問題は実装が局所最適へ流れていた点にある。
  3. **合格条件は共有グラフ下での alopexDB 全体結果**：各コンポーネント単体を Cargo/rustc/LLVM/Nim と比較するのではなく、各チェックポイントの合格条件を **alopexDB 実プロジェクト全体のビルド時間（clean / incremental）と生成ファイルの総ディスク容量の同時改善** とする。計測は結果を確かめる手段であり、目的ではない。対象は Linux x86_64。

---

## 1. 既存の確定アーキテクチャ（#71 / #74 / #83）上での LLVM 受け渡し境界

`laminaria-entity-model_ja.md` は既に次を確定している。

- **中間表現の扱い**：Rust MIR / LLVM IR という既存表現をそのまま使い、LAMINARIA 独自の別中間表現へ再変換しない。変わるのは「どの単位でキーを割り当て、どこに保持し、どのスケジュールで A10（LLVM）へ渡すか」という管理方法である。
- **`Cgu` をエンティティから除外**：クレート単独の `Cgu` 分割は「rustc が先、Cargo が後付け」という歴史的経緯の化石であり、39 rlib 間で **3,304 個の重複シンボルコピー**（[#14](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/14)・[#52](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/52)）を生む構造的原因である。
- **A7〜A12 の責務分離**：
  - **A6（意味解析）**：`SourceUnit` → `SemanticFact`。公開署名・型レイアウト・`#[inline]`/ジェネリック MIR と非インライン本体を分離して保持し、本体のみの編集で下流 A6 を無効化しない（[#6](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/6)・[#87](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/87) `DirtyReason`）。
  - **A7（単相化）**：`GenericDefinition` → **`InstantiationKey`**（5 要素：宣言識別子, 型引数, const generic 値, ABI/ターゲット, 有効 feature 集合、[#86](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/86)）。依存クローズ全体で一意な単一所有キーとし、クレート境界を跨ぐ重複を構造的に排除する。
  - **A8（最適化判断）**：`InstantiationKey` → `OptimizationDecision`（インライン化・最適化レベル等）。
  - **A9（コード生成準備）**：`InstantiationKey` + A0 ターゲットパラメータ（`rustflags` / `config` / `compile_kind`） → `LoweredModule`。**厳密に 1:1 の関数適用**とし、`Cgu` 相当の集約グルーピングをエンティティモデルへ再導入しない（#71 訂正済み）。
  - **A10（LLVM 最適化・コード生成）**：`LoweredModule` → `NativeObject`。**並列実行のためのバッチ切り出し・LLVM ワーカースレッド配分（`1 LLVMContext = 1 thread`、`llvm-internals-observed_ja.md` §5.1）は、エンティティではなく A10 のスケジューリング上の実行都合として完全に分離する**。
  - **A11（シンボル登録）**：`NativeObject` → `LinkSymbol`。`(識別子, リンケージ)` に対する冪等な一意登録（A7 と同型の重複排除保証）。A11〜A12 間でアドバイザリな型・ABI 突合を行う（#74）。
  - **A12（リンク）**：Rust A1〜A11・Nim N1〜N9（alopex-sql の Nim パーサー連鎖）・foreign-native F1〜F6（`aws-lc-sys` 等の C 依存）が合流する **唯一の収束点**。`ld.lld` を既定とし（mold は [#66](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/66) で棄却）、入力オブジェクト順序はグラフから決定的に固定する（#59・[#69](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/69)）。

---

## 2. 既存実測の前提（再発見しない一次データ）

| 観点 | 既存の実測値（alopexDB `06cd9594` 付近） | 出典 |
|---|---|---|
| 全体クリティカルパス（`alopex-cli`） | wall 215.4 秒、CPU 1,157.3 秒、平均並列度 5.37（12 論理コア）。pipelining 込み理論クリティカルパス 156.6 秒（完了 181.9 秒の 86.1%）。末尾直列連鎖は `aws-lc-sys` → `rustls` → `tokio-rustls` → `hyper-rustls` → `reqwest` → `object_store` → `alopex-*` | [#59](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/59) |
| A10（LLVM / codegen） | `alopex-core`（CGU=1）28.246 秒中 `LLVM_passes` 21.206 秒（75.1%）。`alopex-cli` 6.250 秒中 `codegen_to_LLVM_IR` 3.912 秒・`LLVM_passes` 3.563 秒・`run_linker` 0.937 秒。`alopex-sql` CPU 50.895 秒中 `LLVM_module_codegen_emit_obj` 12.26 秒・`LLVM_passes` 6.53 秒・`codegen_module` 5.92 秒 | [#14](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/14)、[#51](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/51) |
| A6（frontend） | 自社クレートの多くは総時間の 26〜31%。`alopex-sql` 61.3%、`alopex-cli` 70.9%。80% 以上が `typeck_root` と `mir_borrowck` | [#58](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/58)、[#60](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/60) |
| A7 重複（クレート横断） | 39 rlib で全定義シンボル 23,653（ユニーク 20,349）、余分なコピー **3,304 個**（単相化 2,893、インライン 411）。`alopex-core` 単相化アイテムの 69% が `core/alloc/std` 由来 | [#14](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/14)、[#52](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/52) |
| 増分（本体のみ編集） | `alopex-core::RowKeyRange::new` 本体変更で `alopex-core` + `alopex-sql` 再コンパイル **5.03 秒**（no-op 0.19〜0.41 秒）。原因はスカラー `crate_hash` | [#6](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/6) |
| 保持ディスク容量 | `target/debug/alopex` 514 MB（[#62](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/62)）、`alopex-core` rlib 47.8 MB / rmeta 6.20 MB（MIR 30.1%）、`alopex-sql` rmeta 12.18 MB（ゼロバイト 38.2%、MIR 43.8%、[#54](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/54)）、`alopex-sql` 増分 `dep_graph` 94.2 MB + `query_cache` 68.7 MB = 162.9 MB（#51） | 各 issue |
| 棄却済みの局所施策 | mold 差し替え（[#66](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/66)）、`alopex-sql` 単独 CGU 調整（[#51](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/51)）、`aws-lc-sys` feature 削減（[#64](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/64)）、小規模 fixture での cross-layer feedback（[#94](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/94)） | 各 issue |

**欠落している一次データ（CP1 で同一リビジョン `/home/roomtv/works/alopex-db/alopex` にて最小限に補完）**：
1. `target/` 全体の総容量と区分内訳（`deps/*.rlib`、`.rmeta`、`incremental/`、`build/`、debuginfo、最終バイナリ）。
2. `RowKeyRange::new` 本体変更時の共有グラフ全体での時間・ディスク書き込み内訳。

---

## 3. LLVM 受け渡し境界の 6 つの結合設計判断（#71/#74/#83 準拠）

目的関数は、要求された最終 `LinkedArtifact`（pull 駆動、#62）に対する **(clean 全体時間 `T_clean`, 増分全体時間 `T_incr`, 保持ディスク総量 `D_retained`, 書き込み総量 `D_written`)** の同時最小化である。

| 設計項目 | 決定（#71/#74/#83 上の配置） | 根拠となる既存データ | 欠落データと最小の判定実験 |
|---|---|---|---|
| **1. LLVM（A10）へ渡す単位** | エンティティは **A9 の 1:1 `InstantiationKey` → `LoweredModule`** を維持（`Cgu` をエンティティに戻さない）。A10 の実行バッチ（1 スレッド = 1 `LLVMContext` に投入するモジュール集合）は **スケジューラの動的判断** とし、クリティカルパス上のクレートは細粒度バッチ＋高優先スレッド予算、スラック大のクレートは粗粒度バッチでインライン重複とディスクを抑える（#59）。 | #71 A9 訂正、#52、#59（平均並列度 5.37・CP 86.1%）、`llvm-internals-observed_ja.md` §4–5。 | クリティカルパス上／外の最適バッチ係数と再結合コスト。CP2 で alopexDB 実グラフ上で測定して決定。 |
| **2. クレート横断重複排除（A7）の実行場所** | **A10（LLVM 最適化・コード生成）の前** に依存クローズ全体で `InstantiationKey` の単一所有者を決定。<br>• **Tier 1（stable rustc 1.98.1 + LLVM ツール群で即実装）**：LAMINARIA オーケストレータが `--emit=metadata,llvm-bc` を制御し、重複定義された `InstantiationKey` を `opt`/`llc`/ThinLTO 実行前に単一所有者へ集約・除去し CAS に 1 回だけ保存。<br>• **Tier 2（MIR→LLVM IR 自体の重複も削減）**：nightly `rustc_driver` + `CodegenBackend` ラッパーで `rustc_monomorphize` に介入し、非所有 `InstantiationKey` の LLVM IR 生成自体をスキップ。 | #14・#52（3,304 重複、`alopex-core` 69% が `core/alloc/std`）、#86（`InstantiationKey` 実装済み）、`laminaria-bootstrap` に stable `rustc 1.98.1`・`opt`・`llc`・`llvm-link`・`ld.lld` が完備。 | Tier 1 適用後に `codegen_to_LLVM_IR` が全体目的関数で支配的か。CP2 実測で Tier 2 昇格を判定。 |
| **3. LLVM 入力（`LoweredModule`）の生成方式** | **rustc 自身の A6（型検査・借用検査・MIR）と MIR→LLVM IR 生成を使い、LAMINARIA が A0〜A12 の共有グラフ・A7 所有権・A6/A9 無効化・A10 スケジューリング・CAS 状態保持を所有する。** #68 の LLVM なし独自機械語生成およびゼロからの独自 LLVM IR 再実装は採用しない（`removing-intermediate-representation_ja.md` の `noalias`/ABI リスクおよび #68 の 2.7〜3.0 倍の実行速度劣化）。 | オーナー方針（2026-12-29 10:11 JST）、#68 §5.2.3、`removing-intermediate-representation_ja.md`、`laminaria-entity-model_ja.md`（「Rust MIR/LLVM IR をそのまま使う」）。 | Tier 1（`RUSTC_WRAPPER` + `--emit=metadata,llvm-bc`）で alopexDB の proc macro・build script・C/Nim 依存を含む全ワークスペースを通せるか。CP1 で実証。 |
| **4. 本体のみ編集時の下流 A6 スキップと最小 A10 再実行** | スカラー `crate_hash` を廃止し、A6 出力 `SemanticFact` を **公開インターフェースダイジェスト（公開署名・型レイアウト・`#[inline]`/ジェネリック MIR）** と **非インライン本体ダイジェスト** に分離（#6・#87 `DirtyReason`）。`DirtyReason::BodyOnly` 時は下流 A6/A10 を 0 件にし、変更された A9/A10 のみ再実行して A12 で再リンクする。 | #6（`RowKeyRange::new` 本体変更で下流 `alopex-sql` まで再コンパイル 5.03 秒）、#87（`DirtyReason` 型設計は `origin/worktree-issue-86-87-unify-instantiation-key` に実装済み）。 | 実 `alopex-core` → `alopex-sql` → `alopex-cli` で公開インターフェース不変判定が安全（誤スキップ 0）かつ下流再実行 0 を達成できるか。CP1 で実証。 |
| **5. ThinLTO・A10 スケジューリング・A12 配置の同時最適化** | A0・A1・N1 を同時起動し（#83）、全クレートで A6 メタデータを先行完了させて下流を解放、A10（LLVM / ThinLTO）はクリティカルパス優先キューで実行（#59）。ThinLTO は [#15](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/15) に沿い `summary-merge` + モジュール別 `thin-backend` を Action Graph ノード化し、サマリー不変モジュールを CAS 再利用する。A12 は `ld.lld` で決定的順序リンク（#59・#69）。 | #15、#59、#66、#69、#83、#89、`llvm-internals-observed_ja.md` §5–6。 | ThinLTO モジュール別 CAS ヒット率と全体 makespan への寄与。CP3 で alopexDB 実測。 |
| **6. ディスク容量の同時最小化（保持層と eviction）** | `laminaria-entity-model_ja.md` の原則（#67/#83/#84/#85）に従い、**状態保持は意味解析済み IR 層（A6/A7）に置き、LLVM IR や機械語の差分マージは行わない**。<br>• LAMINARIA が A6/A9 無効化と CAS を所有することで、クレートごとの rustc 標準 `incremental/`（`alopex-sql` だけで 162.9 MB）を廃止。<br>• `.o` / `.bc` は単一 CAS に 1 回だけ保持（rlib 間の多重コピー排除）。<br>• `rmeta` のゼロバイト 38.2%（#54）と不要 MIR を圧縮・排除し、#62/#67 `disk_tiering` で不要中間物を pull 駆動で退避。<br>• 最終バイナリ（514 MB、#62）の debuginfo 方針を明示管理。 | #14、#51、#54、#62、#67、#83、#84、#85。 | 同一リビジョンの alopexDB で `target/` + CAS + 最終バイナリの総容量がどれだけ縮むか。CP1〜CP3 で毎回全体容量を記録。 |

---

## 4. main へ統合する既存資産と、本線にしないもの

- **統合するもの**：
  1. `origin/worktree-issue-86-87-unify-instantiation-key`（`434b7af`）：#86 `InstantiationKey`・A7 ワークリスト、#87 `DirtyReason`（`crates/laminaria-ir/src/monomorphization.rs`・`invalidation.rs`・`monomorphization_invalidation_link.rs`）。
  2. `origin/codex/issue67-real-artifact-comparison`（`837d9b6`）：`docs/01-foundations/joint-symbol-schedule-layout-design_ja.md`、`docs/02-research-areas/compiler/llvm-internals-observed_ja.md`、`removing-intermediate-representation_ja.md`、および `SharedSymbolGraph` / `disk_tiering` の状態管理知見（Tier 2 が必要になった場合のみ `rustc-driver-poc` を参照）。
- **本線にしないもの**：
  - #68 の LLVM なし独自機械語生成（`target_ir` 直接コード生成）。
  - `origin/codex/product-persistent-ir` の AArch64 Darwin Mach-O 生成と固定 fixture 専用認識器。

---

## 5. 実装チェックポイント（すべての CP の合格条件は共有グラフ下の alopexDB 全体結果）

どのチェックポイントも「個別コンポーネント単体の比較」や「工程 X だけの局所修正」にしない。**各 CP は #71/#74/#83 の共有グラフ（A0〜A12 / N1〜N9 / F1〜F6）上で alopexDB 実ワークスペース（`/home/roomtv/works/alopex-db/alopex`、Linux x86_64）をビルドし、ビルド全体時間と生成ファイルの総ディスク容量の同時改善＋既存テスト通過をもって合格とする。**

| CP | 実装内容（#71/#74/#83 共有グラフへの実装） | 合格条件（alopexDB 全体での時間・ディスク・正しさ） |
|---|---|---|
| **CP1** | **#86/#87（`InstantiationKey` / `DirtyReason`）の統合 + 共有グラフ LLVM 受け渡しオーケストレータ（A0〜A12）による実 alopexDB ビルドと署名／本体分離増分パス**。<br>1. `alopex-db/alopex` 同一リビジョンで、現状の全体時間（clean・`RowKeyRange::new` 本体編集増分）と `target/` 全区分ディスク容量を 1 回記録。<br>2. `laminaria-ir` / `laminaria-plan` / `laminaria-run` / `laminaria-cli` に、#71/#74/#83 の共有グラフから実ワークスペースを駆動する LLVM 受け渡しオーケストレータ（`RUSTC_WRAPPER` + A6 署名／本体分離ハッシュ + `DirtyReason` + 単一 CAS + rustc `incremental/` 抑止）を実装し、`alopex-core` → `alopex-sql`（Nim 連鎖含む）→ `alopex-cli` を通す。 | 1. 実 alopexDB（`alopex-core`・`alopex-sql`・`alopex-cli`）のビルドとテストが通る。<br>2. `RowKeyRange::new` の本体のみ編集で `DirtyReason::BodyOnly` と判定され、下流 `alopex-sql`・`alopex-cli` の A6/A10 再実行が 0 件になり、増分全体時間が短縮される。<br>3. 共有グラフ + CAS 構成の総生成ディスク容量が、rustc `incremental/` を含む通常構成より実際に減少している。<br>4. 生データと集計をリポジトリ内の証拠ファイルに記録。 |
| **CP2** | **A7 クレート横断 `InstantiationKey` 重複排除（LLVM 前段）+ #59 クリティカルパス連動の A10 スケジューリング**。<br>1. A9/A10 境界で `--emit=metadata,llvm-bc` を制御し、依存クローズ全体で重複する `InstantiationKey` を LLVM `opt`/`llc` 実行前に単一所有者へ集約・CAS 共有。<br>2. A0/A1/N1 同時起動・A6 メタデータ先行パイプライン・クリティカルパス優先の A10 バッチ／スレッド予算配分を `run_compiler_work_plan` に統合。 | 1. alopexDB 全体ビルドで、重複シンボル定義数・総 LLVM CPU/wall 時間・総生成ディスク容量（CAS + target）が CP1 からさらに同時削減される。<br>2. `codegen_to_LLVM_IR` の残存割合を測り、Tier 2（nightly `rustc_driver` + `CodegenBackend` ラッパー）昇格要否を観測データで判定・記録。 |
| **CP3** | **A6 コンパクト公開メタデータ（#54）+ pull 駆動 CAS 階層化（#62/#67）+ 明示的 ThinLTO Action Graph（#15）**。<br>1. `rmeta` ゼロバイト除去・必要 MIR のみの保持と `disk_tiering` による不要中間物の自動退避。<br>2. ThinLTO `summary-merge` + モジュール別 `thin-backend` の CAS 再利用と、最終バイナリ（debuginfo 方針含む）の最適化を A12 まで一気通貫で統合。 | alopexDB ワークスペース全体の clean / 増分ビルド時間、総生成ディスク容量（target + CAS + 最終バイナリ）、テスト通過、および LLVM 最適化品質の維持を同一リビジョンで実証・記録。 |

---

## 6. 参照した一次資産

- main `a0525ae`：`docs/02-research-areas/compiler/laminaria-entity-model_ja.md`（#71/#74/#76/#82/#83）、`backend-pipeline-whiteboxing_ja.md`、`llvm-rediscovery-research_ja.md`、`upstream-performance-optimization-research_ja.md`。
- `origin/worktree-issue-86-87-unify-instantiation-key`（`434b7af`）：`crates/laminaria-ir/src/monomorphization.rs`、`invalidation.rs`、`monomorphization_invalidation_link.rs`。
- `origin/codex/issue67-real-artifact-comparison`（`837d9b6`）：`docs/01-foundations/joint-symbol-schedule-layout-design_ja.md`、`docs/02-research-areas/compiler/llvm-internals-observed_ja.md`、`removing-intermediate-representation_ja.md`、`target-specific-ir-without-llvm_ja.md`（#68）、`experiments/unified-symbol-graph`、`experiments/rustc-driver-poc`。
- GitHub issue：#5、#6、#12、#13、#14、#15、#17、#51、#52、#54、#58、#59、#60、#62、#64、#66、#67、#68、#69、#71、#73、#74、#76、#82、#83、#84、#85、#86、#87、#89、#92、#94、#95。
- alopexDB 実リポジトリ：hayabusa-dbook `/home/roomtv/works/alopex-db/alopex`（HEAD `ff4148c2a`）。
