# alopexDB 全体を LAMINARIA 自身のパイプラインでビルドするための阻害要因と実装計画

- 作成：2026-12-29（JST）。基準は main `49611c1`。読み取りのみで調査し、新しい計測はしていない。
- 目的：LAMINARIA そのものを、実プロジェクト alopexDB 全体を実際に速く、生成ファイルのディスク容量を小さくビルドできるツールチェーンにする。計測はその結果を確かめる手段であり、目的ではない。
- オーナーの訂正（2026-12-29 10:00・10:01 JST）：「LAMINARIA で alopexdb 全体をビルドして測れる状態ではない」「測るために作るんじゃない」。また、現行の委譲ベースラインのように rustc/LLVM へ呼び直すだけでは目的を満たさない。
- 評価の基準：`cargo build` に勝つかではなく、alopexDB のビルドプロセス全体（依存解決・build script・rustc frontend・単相化/codegen・LLVM・リンク）を工程ごとに見て、全体の時間と生成ファイルのディスク容量がどれだけ縮むか。
- 対象は Linux x86_64。macOS・Windows は研究段階のブロッカーにしない。

## 1. 結論

現在の LAMINARIA は、alopexDB 全体を自分のパイプラインでビルドできない。`laminaria build` は Cargo を呼ぶ委譲であり、独自経路は小さな固定 fixture の範囲にとどまる。alopexDB の実コードに独自経路を当てた記録は #3 の適用境界だけで、`alopex-core` の `RowKeyRange::new` を要求した時点で `unsupported shape: requested function 'new' is not declared in this file` として止まっている（[`49611c1`](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/commit/49611c1)、`docs/03-work-items/design/issue-3-incremental-ir-evidence.md` CP4）。

一方、LLVM IR を経由せずに機械語を出す方向は、すでに #68 で設計と実証がある。ただしその成果（設計文書、`experiments/unified-symbol-graph`、`experiments/rustc-driver-poc`）は main に入っておらず、`origin/codex/issue67-real-artifact-comparison` にだけある。通常の `fn main()` を独自に native 生成する経路も `origin/codex/product-persistent-ir` にだけあり、対象は AArch64 Darwin である。計画は、この二つを main に取り込んで Linux x86_64 の一本の経路にし、alopexDB の実クレートを単位に、ビルド工程と生成物を実際に減らす方向で広げる。

## 2. 既存記録にある alopexDB ビルド全体の工程（要約）

以下は 2026-09 に issue へ記録された既存の計測で、再計測していない。実行ごとに環境と条件が違うため、異なる issue の総時間どうしは直接比べない。alopexDB の revision は、記録に書かれている範囲で `06cd9594`（2026-09-12）。

| 工程 | 既存記録 | 出典 |
|---|---|---|
| 全体（clean、`cargo build -p alopex-cli`、dev、nightly、self-profile 付き） | 2 分 59 秒。WSL2、12 論理コア | [#51 コメント4](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/51#issuecomment-5664637994) |
| 全体の並列度とクリティカルパス（`cargo build -p alopex-cli --timings`） | wall 215.4 秒、CPU 合計 1,157.3 秒、平均並列度 5.37。pipelining を織り込んだ理論クリティカルパス 156.6 秒は、`alopex-cli` 完了 181.9 秒の 86.1%。順序だけで縮む余地は約 25.3 秒（14%） | [#59 本文](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/59)、[#59 コメント1](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/59#issuecomment-5672988585) |
| build script・C 依存 | `aws-lc-sys` のビルド 45.73 秒（#59 全体への位置付けとして記載）。`bcm.c` 単体 12.30 秒。feature 削減の仮説は棄却 | [#64 コメント1](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/64#issuecomment-5678380122)、[#64 コメント2](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/64#issuecomment-5678492594) |
| frontend（下流が着手できるまでの区間） | 自社クレートの多くは総時間の 26〜31%。`alopex-sql` は 30.11/49.1 秒（61.3%）、`alopex-cli` は 17.07/24.1 秒（70.9%）。frontend の 80% 以上は `typeck_root` と `mir_borrowck`。保存時の事前計算で縮む理論クリティカルパスは 16.58 秒（10.8%） | [#58 本文](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/58)、[#60 コメント1](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/60#issuecomment-5673233010) |
| codegen・LLVM | `alopex-core`（codegen-units=1）28.246 秒中 `LLVM_passes` 21.206 秒（75.1%）。`alopex-cli` main（既定）6.250 秒中 `codegen_to_LLVM_IR` 3.912 秒、`LLVM_passes` 3.563 秒、`run_linker` 0.937 秒。`alopex-sql` CPU 50.895 秒中 `LLVM_module_codegen_emit_obj` 12.26 秒、`LLVM_passes` 6.53 秒、`codegen_module` 5.92 秒、`typeck_root` 3.86 秒、`mir_borrowck` 1.70 秒 | [#14 コメント1](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/14#issuecomment-5706183589)、#51 コメント4 |
| クレート間の重複 | 39 rlib で余分なシンボルのコピー 3,304 個（単相化 2,893、インライン化 411）。時間換算は下限で約 0.65 秒（`alopex-core` 1 クレートからの外挿） | [#52 コメント3](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/52#issuecomment-5706738506) |
| リンク | 既定 lld 122.78 秒、mold 124.71 秒で改善なし | [#66](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/66) |
| 増分（本体のみの編集） | `alopex-core::RowKeyRange::new` の本体だけを等価に変えると、`alopex-core` と下流の `alopex-sql` が再コンパイルされ 5.03 秒。no-op は 0.19〜0.41 秒。原因はクレート全体を 1 個に潰す `crate_hash` | [#6 コメント2](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/6#issuecomment-5665223891) |

ディスク容量の既存記録：

| 区分 | 既存記録 | 出典 |
|---|---|---|
| 最終バイナリ | `target/debug/alopex` 513,711,880 bytes（約 514 MB） | [#62 本文](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/62) |
| rlib / rmeta | `alopex_core` の rlib 47.8 MB、rmeta 6,202,456 bytes（MIR 30.1%）。`alopex_sql` の rmeta 12,179,264 bytes のうち 38.2%（約 4.65 MB）がゼロバイト、`mir` セクションが 43.8% | [#14 コメント4](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/14#issuecomment-5706355669)、[#54 本文](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/54) |
| 増分キャッシュ | `alopex-sql` の `dep_graph` 94,228,182 bytes、`query_cache` 68,663,648 bytes、linked artifact 139,193,110 bytes | #51 コメント4 |
| `target/` 全体 | alopexDB の `target/` 全体と区分ごとの内訳は、確認した issue には記録がない（欠落）。`cargo check` 3.2 GB / `cargo build` 3.5 GB は LAMINARIA 自身のビルドの値で、alopexDB の値ではない（[#83](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/83)） | — |

ログの所在：`cargo --timings` の一次データと self-profile（396 クレート、合計 12 GB）は issue コメントに集計値として残っている。2026-12-29 に hayabusa-dbook の `/home/roomtv/works` と `/tmp` を探したが、`cargo-timings` ディレクトリ、`cargo-timing*.html`、`*.mm_profdata` は見つからなかった。hayabusa-dbook の `/home/roomtv/works/alopex-db/alopex` は `06cd9594` を含み、現在の `target/` には release の `alopex-server` と `lib_alopex.so` だけがある。`origin/codex/issue67-real-artifact-comparison` の `experiments/unified-symbol-graph/alopex-build-trace.html`（`48b5965`）は、`alopex-cli` のビルド系統図であって `cargo --timings` の出力ではない。alopex-db/alopex の GitHub Actions の成果物は Nim パーサーの native library で、ビルド時間の記録ではない。

欠落（推測で埋めない）：
- alopexDB の `target/` 全体の容量と、区分（incremental、deps、debuginfo、build script 出力、fingerprint）ごとの内訳。
- 依存解決そのものにかかった時間、リンク単体の時間（`run_linker` はクレート単位の記録のみ）。
- 本体のみの編集後の増分ビルドについて、工程ごとの内訳とディスクの内訳。
- 工程ごとの記録は単発で、同じ revision・同じ構成で全工程をそろえた系列はない。

## 3. 独自パイプラインで alopexDB 全体をビルドできない理由（証拠つき）

| # | 阻害要因 | 証拠 |
|---|---|---|
| B1 | `laminaria build` / `plan-build` は利用者プロジェクトを Cargo に委譲する。これで alopexDB がビルドできても、LAMINARIA 自身のパイプラインでビルドしたことにはならず、工程も生成物も Cargo と同じままになる | `crates/laminaria-run/src/project_build.rs`：`command_identity: "cargo build --release (target project)"`、`cargo_project_build_root` が `cargo build` を組み立てる |
| B2 | main の共通 IR（`Program`）は、単一ファイルのトップレベル関数と固定幅 `i32` に限られる。`impl` の関連関数、`Option`・`Result`、構造体を扱えず、下流クレートへ公開メタデータを渡せない | `crates/laminaria-ir/SUBSET.md`（`self` 引数・`i32` 以外の型を拒否）。#3 CP4 の `RowKeyRange::new` での停止 |
| B3 | main の独自 native 経路は、固定 fixture ごとの認識器でできている。共通 IR へ lowering していない | [#95](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/95) 本文：fixture 固有 module 合計 2,897 行、入力 fixture 145 行 |
| B4 | #68 の経路（rustc 内部 API で借用チェック済み MIR を取得 → `CfgBody`/`AddressState` と `Ownership` タグ → x86_64/AArch64 の機械語を直接生成）は main にない | `git merge-base --is-ancestor origin/codex/issue67-real-artifact-comparison origin/main` は偽。main に `docs/02-research-areas/compiler/target-specific-ir-without-llvm_ja.md` と `experiments/` はない。分岐点 `8474251` から枝側 74 コミット、main 側 64 コミット |
| B5 | #68 の経路でも、MIR の網羅は低い。`TerminatorKind` 14 種のうち対応済み 2・部分対応 3、`Rvalue` 12 種のうち対応済み 1・部分対応 2。`Drop`、`Discriminant`、`Ref`、`Aggregate`、`Cast` などが未対応で、`Call` は 1 引数・1 戻り値の固定形状だけ | 同ブランチの `target-specific-ir-without-llvm_ja.md` §5.11.1 |
| B6 | 分岐・ループ・所有権・境界チェックの lowering が別々の型と関数に分かれていて、1 つの IR で同時に扱えない。レジスタ割り当てがなく、値を毎回スタックスロットへ読み書きする | 同 §6 |
| B7 | 生成物は関数単位の機械語バイト列（`CodeBody`）で、クレート単位の再配置可能オブジェクト、シンボル表、クレートをまたぐ呼び出しの解決、rlib 相当のまとめ、最終リンクまでをつなぐ実装がない | `target_ir.rs` の lowering 関数は `Vec<u8>` または `CodeBody` を返す。複数クレートを独自にリンクした記録はない |
| B8 | 借用チェック済み MIR の取得は nightly 専用（`rustc_private`）の `rustc-driver-poc` にあり、stable の `unified-symbol-graph` とはツールチェーンが分かれている | `experiments/rustc-driver-poc/src/main.rs` の `#![feature(rustc_private)]`、同 §6 |
| B9 | 独自生成コードは、LLVM が最適化したコードより実行時に約 2.7〜3.0 倍遅い（最適化層を持たない） | 同 §5.2.3、§6 |
| B10 | `product-persistent-ir` の独自 native 経路は AArch64 Darwin 専用で、pure `i32` の部分集合（引数・リテラル・wrapping 加減乗、`let`、`if`、同一オブジェクト内の呼び出し、`fn main()`）に限られる。Linux x86_64 の出力はない。main とは 10 ファイルが両方で変わっており、試しのマージ（`git merge-tree`）で衝突マーカーが 8 個出る | 同ブランチの `docs/03-work-items/design/owned-aarch64-darwin-executable.md`。`git merge-tree` で衝突マーカー 8 個 |
| B11 | alopexDB には、独自経路がまだ扱っていないビルド要素がある。Cargo.lock に 694 パッケージ、proc macro（`serde_derive`、`tokio-macros`、`async-trait` など）、build script 3 本（`alopex-sql` は Nim 製パーサーの事前ビルド済み静的ライブラリをリンク、`alopex-server` は `tonic-prost-build` で proto から生成、`alopex-py` は Python の設定を読む）、C 依存（`aws-lc-sys`、`ring`、`zstd-sys`、`lz4-sys`）、`cdylib`（`alopex-py`） | hayabusa-dbook の `/home/roomtv/works/alopex-db/alopex`（HEAD `ff4148c2a`、読み取りのみ）の `Cargo.toml`、`Cargo.lock`、各 `build.rs` |
| B12 | `reality_build`（同 issue67 ブランチ、`837d9b6`）は、解決済みのローカルクレート DAG について、変わったクレートと下流だけを rustc で作り直す試作。rustc への委譲であり、`Cargo.toml` の解析、外部パッケージ、feature、build script、proc macro を扱わない。ライブラリの rustc 呼び出しは依存の `--extern` を渡さない。対象は 4 クレートの fixture | `experiments/unified-symbol-graph/src/reality_build.rs` の module doc と `compile` |

## 4. main に取り込むもの

1. `origin/codex/issue67-real-artifact-comparison` から：
   - 設計文書 `docs/02-research-areas/compiler/target-specific-ir-without-llvm_ja.md`（#68）、`removing-intermediate-representation_ja.md`、`llvm-internals-observed_ja.md`。LLVM 境界の問いは #68 で方向が出ているので、その判断を main の正本に置く。
   - `experiments/unified-symbol-graph` のうち、`target_ir`（`CfgBody`、`diamond_and_loop_cfg`、`Ownership`、x86_64/AArch64 lowering）、`SharedSymbolGraph`/`AddressState` の需要駆動 promotion、ディスク退避（`disk_tiering`）。
   - `experiments/rustc-driver-poc`（借用チェック済み MIR の取得と、borrow check を codegen の前提にするゲート）。
   - 試しのマージ（`git merge-tree`）では main との衝突は出なかった。
   - `reality_build` は rustc への委譲なので、ビルド経路としては取り込まない。変更クレートと下流を選ぶ考え方（ソース fingerprint と下流閉包）は、独自経路の再生成範囲の判定に使える。
2. `origin/codex/product-persistent-ir` から：
   - 共通 IR から通常の `fn main()`、`let`、条件分岐、関数間呼び出しを lowering する実装（`rust_frontend.rs` の `lower_rust_process_main` など）と、planner/executor への接続、plan revision をまたぐ IR の保持（`1c77947`）。
   - AArch64 Darwin の Mach-O writer と `ld` 呼び出しは、Linux の対象ではないので取り込まない。Linux x86_64 では main の `native_x86_64.rs`（ELF オブジェクト書き出しに `object` crate を使用）と #68 の x86_64 lowering を合わせる。
   - マージには 10 ファイルの衝突解消が要る。
3. 取り込みの単位は、実験ディレクトリのままではなく、LAMINARIA の crate（`laminaria-ir` の lowering、`laminaria-run` の実行）として組み込み、CLI から呼べる一本の経路にする。

## 5. 実装計画（各 checkpoint が alopexDB のビルド工程かディスクを実際に減らす）

各 checkpoint は、alopexDB の実際のクレートを対象にし、成果物がそのクレートの契約（下流が読む公開メタデータ、リンクできるオブジェクト、実行結果）を満たすことを条件にする。時間とディスクは、結果を確かめるために既存記録（§2）と並べて見る。委譲が残る工程は、どの工程を独自に行い、どこを外部（C コンパイラ、リンカ、proc macro の実行など）に任せたかを記録する。rustc/LLVM に対象クレートの生成を任せることは、独自経路の成果に数えない。

| CP | 実装すること | alopexDB で減る工程・ディスク | 確かめ方 |
|---|---|---|---|
| CP0 | §4 の取り込み。#68 の経路と `product-persistent-ir` の `main`・制御構文・呼び出しの lowering を、Linux x86_64 の ELF オブジェクト出力として一本にし、CLI から呼べるようにする | まだ減らない。以降の前提 | 取り込んだ経路で、`product-persistent-ir` が扱えた `main` と呼び出しを Linux x86_64 で生成・リンク・実行できる |
| CP1 | `alopex-core` を単位に、rustc 内部 API で取得した借用チェック済み MIR から、クレート内の全関数を 1 つの `CfgBody` で扱う（§6 の「別々の型体系」の統合）。`Drop`、`Ref`、`Aggregate`、`Discriminant`、`Cast`、一般の `Call` を足し、再配置可能な ELF オブジェクトと、下流が読む公開メタデータ（署名・型・ジェネリック本体の MIR）を出す。#3 で止まった `RowKeyRange::new` を含む | `alopex-core` の LLVM 工程（28.246 秒中 `LLVM_passes` 75.1%、#14）を LLVM IR を経由しない生成に置き換える。LLVM のビットコード・中間オブジェクトを書かない分のディスク | `alopex-core` の rlib の代わりに独自オブジェクトと公開メタデータを出し、それを使う下流を含めて `alopex-sql` までリンクし、既存テストの実行結果が一致する。`alopex-core` の生成にかかった工程の時間と、出力ファイルの容量を #14・#51 の記録と並べる |
| CP2 | 公開メタデータを署名側と本体側に分けて保持し、本体だけの変更では下流の frontend をやり直さない（#6 のシグネチャ／本体ハッシュ分離）。独自経路の保持状態は `SharedSymbolGraph`/`AddressState` と、`product-persistent-ir` の plan revision をまたぐ IR 保持を使う | 本体のみの編集後の増分で、下流 `alopex-sql` の再コンパイル（5.03 秒、no-op は 0.19〜0.41 秒、#6）のうち、下流の再解析分 | #6 コメント2 と同じ編集（`RowKeyRange::new` の本体の等価な書き換え）を行い、下流の frontend が再実行されないこと、`alopex-sql` の成果物が正しいことを確かめる |
| CP3 | クレートをまたぐ単相化を `SharedSymbolGraph` で 1 回にし、下流の rlib へ重複したコードを書かない。公開メタデータは、下流の型検査に要る情報だけを先に渡す形にする（rmeta のゼロバイト 38.2%、`mir` 43.8%、#54） | 重複シンボルのコピー 3,304 個（#52）。中間成果物のディスク（`alopex_core` rlib 47.8 MB、rmeta、#14・#54） | `alopex-core` → `alopex-sql` → `alopex-cli` の独自生成物について、重複シンボル数と中間ファイルの容量を #52・#54 の記録と並べる |
| CP4 | 依存クレート（crates.io の 694 パッケージ）と proc macro、build script を含む alopexDB 全体を、独自経路で最後までビルドする。proc macro の実行と C 依存のコンパイルは外部に任せる工程として明示し、それ以外の Rust クレートの解析と生成は独自経路で行う。Nim 製パーサーの静的ライブラリは既存の vendor 成果物をリンクする | 全体の LLVM 工程と中間成果物。クリティカルパス上の外部依存（`parquet`、`arrow-cast`、`syn` など、#59・#60）も同じ経路で扱う | `alopex` バイナリが独自経路で生成され、alopexDB の既存テストが通る。生成された全ファイルの容量と、工程ごとの時間を §2 の記録と並べる |
| CP5 | 独自生成コードの最適化（レジスタ割り当て、mem2reg 相当、分岐の整理）と、クリティカルパスを優先する実行順序（#59 の約 25.3 秒） | 実行時性能の差（§6、約 2.7〜3.0 倍）を縮める。順序による wall time | 生成した `alopex` の実行結果と実行時性能、ビルド全体の wall time を確かめる |
| CP6 | デバッグ情報の扱い（debug バイナリ約 514 MB、#62）と、保持する状態のディスク退避・圧縮（#67 の `disk_tiering`） | 最終バイナリと保持状態のディスク | 生成ファイル全体の容量を区分ごとに確かめる |

順序は、番号の小さい issue を優先する方針に沿って、#3（共通 IR と provenance）の残りである CP1 から始め、#6・#7（増分と再利用）に当たる CP2、#67・#68 の資産を使う CP3 へ進む。

## 6. #68 §6 の未解決事項と、対応する checkpoint

| §6 の未解決事項 | 扱い |
|---|---|
| MIR の網羅が低い（Terminator 対応済み 2/14、Rvalue 対応済み 1/12） | CP1 で `alopex-core` が実際に使う variant から足す |
| 分岐・ループ・所有権・境界チェックの lowering が別々の型と関数 | CP1 で 1 つの `CfgBody` に統合する |
| レジスタ割り当てがなく、値を毎回スタックスロットへ読み書きする | CP5 |
| 最適化層がなく、LLVM 最適化済みコードより実行時に約 2.7〜3.0 倍遅い | CP5。ビルド時間とディスクを優先するか、実行時性能をどこまで保つかは、alopexDB での結果で決める |
| `get_elem` で命令列が一致しても実行時に約 1.15〜1.25 倍の差があり、原因を切り分けていない | CP5 で、同じ呼び出し方式にそろえて確かめる |
| `Ownership::Shared { frozen }` は `UnsafeCell` の有無だけで、`unpin` 軸と単相化前の `Ty::is_freeze` は未検証 | CP1〜CP3 で、alopexDB が使う型について確かめる |
| `rustc-driver-poc` が nightly 専用で、stable の crate と分かれている | CP0 の取り込み時に、nightly に統一するか依存構造を固定するかを、ビルドが通る構成で決めて記録する |
| `mir_text` ではなく `rustc_middle::mir::Body` を扱う経路が必要 | #68 の `rustc_driver` 経路をそのまま使う |
| `SemanticFacts` に所有権タグを載せ、CFG と所有権を同時に lower する統合（§5.15 時点の記述。§5.16 で H2+H5 の同時統合は支持と判定済み） | CP1 の統合の出発点にする |
| 所有権タグを target 固有表現のどこまで残すか未設計 | CP3・CP5 で、重複排除と最適化に必要な範囲で決める |
| `FnAbi` を独自に再実装するか `rustc_target` を再利用するか未検証 | CP1 で、クレートをまたぐ呼び出しに必要になる時点で決める |
| H6（残り 6 target）は意図的に打ち切り。事前登録が遡及だった | Linux x86_64 の範囲では扱わない |

## 7. 参照した場所

- main `49611c1`、`origin/codex/issue67-real-artifact-comparison`（先端 `837d9b6`）、`origin/codex/product-persistent-ir`（先端 `61d8af2`）。
- issue #3、#6、#14、#51、#52、#54、#58、#59、#60、#62、#64、#66、#67、#68、#83、#95。
- alopexDB：hayabusa-dbook `/home/roomtv/works/alopex-db/alopex`（読み取りのみ）。
