# Step 2.9a 型・trait 解決を共有グラフへ渡す方式

alopexDB の Linux x86-64 GNU の要求成果物を LAMINARIA でビルドし、全工程の経過時間と生成・保持ディスクを減らす。方式 **B** を採用する。固定版の rust-analyzer（RA）に名前・型・trait の解決を任せ、A6 が検証した型付き事実を公開する。A7 が閉包全体で各実体を一度だけ所有し、A9 が所有 IR を LLVM に渡し、A12 が `ld.lld` に一度収束する。型解析を再利用しても A7 のユニーク性や A9 の粒度が崩れる方式は採用しない。

この段階の証拠は既存ログ、固定版のコード、縮小入力、有限モデルによる。alopexDB のビルドと新規プローブは実施していない。以下の上限は同じ先頭停止理由を除ける件数で、候補の通過、スクリプトの反映、全体時間の実測とは区別する。

## 現状

| 工程 | `4ccae1f` の実装と所有 |
| --- | --- |
| 入力と構文 | `workspace.rs` が LAMINARIA の manifest・lock・依存解決結果を供給する。`preprocess.rs` / `modules.rs` が `syn`、cfg、include、独自の `macro_rules!` 処理を使う。`resolver_source` は処理後の項目を仮想ルートへ再配置する。元のファイルと span は owned lowering が保持する。 |
| RA DB | `ra_frontend/database.rs` の `ra_ap_base_db`、`ra_ap_span`、`ra_ap_syntax`、`ra_ap_hir-ide` の DB マクロと Salsa 0.28.7 が、閉包ごとの VFS、クレート、edition、依存別名を登録する。現行の `CfgOptions`、env は空、target layout はエラー値、sysroot は derive 用の小さな prelude のみ。 |
| 名前と公開面 | ディスク閉包では `ra_ap_hir_def` の `DefMap`、`PerNs`、visibility、import provenance を `ra_frontend/resolution.rs` が読む。`ra_ap_hir::Semantics` も構文上のパスと解決元の対応に使う。曖昧な glob の再検査と `DefinitionPath` / `PublicInterface` への投影は LAMINARIA 側。ソース単体と外部 `PublicInterface` だけの入口、標準ライブラリ表と未解決の関連項目には既存の名前表がある。 |
| derive | `ra_ap_hir_expand::MacroCallId` で固定版の Serde・thiserror の呼び出し、展開、出典と unnamed const 内のブロックを対応付ける。`ra_ap_syntax_bridge` でトークンを受け取り、`ra_ap_hir` で展開を表示可能な形に戻す。provider は LAMINARIA 同梱の in-process derive。展開を A6 の名前解決と owned lowering で共有し、永続化するのは提供元・入力・展開事実。 |
| 型と trait | `ra_frontend::analyze` は HIR 診断を取得し、既存テストが `ra_ap_hir_ty::InferenceResult` を直接読む。製品のディスク経路では推論結果を lowering に渡していない。`traits.rs` が trait/impl、coherence の部分集合、obligation、投影と dispatch を、`generics.rs` が型・const 引数と具体化を、`rust_frontend.rs` が式や呼び出しの型付けを所有する。`library.rs`、`io.rs`、`iterators.rs` が標準 API を owned op に対応させる。 |
| A6/A7 → A9/A12 | `item_graph.rs` が型・layout・trait/impl・関数・静的データ・呼び出し辺と `InstantiationKey` を渡す。`ItemHandoff` が項目 CAS とグループ単位の LLVM 作業を決める。`build_script.rs` が成功した host ELF の作用を共有し、生成ソースと cfg/env、`DEP_*`、順序付きネイティブリンク入力を対象へ渡す。 |

履歴は 2.5k `83dc836` / `e07527d` の所有型・trait subset、2.6a `14da72e` の閉包アダプター、2.6b `85272b4` の名前、2.6c–e `0b8a1d8` / `5e7048a` / `70be12f` の derive、2.7a `15af88f` の宣言と内容アドレス、2.7b–c `41f241b` / `2296fa0` の LLVM 項目化、2.8a–c `153ea3c` / `d7e6ff7` / `4ccae1f` の build effect の順。2.6b の旧 142 候補は名前解決の導入前後とも 25 通過だった。alopex-core の名前診断は 55 から 38 に減った。2.8a–c は build.rs の入力・実行・効果を接続したが、依頼時の共通 89 候補の前後比較は 7 通過のまま。先頭停止が型と lowering に移っても、名前や作用だけの改善では全体の通過数が伸びない例になっている。[2.5k](step-25k-reference-review.md) · [2.6a](step-26a-rust-analyzer-adapter.md) · [2.6b](step-26b-rust-name-resolution.md) · [2.6e](step-26e-unified-derive-projection.md) · [2.7a](step-27a-content-addressed-items.md) · [2.8a](step-28a-build-scripts.md) · [2.8b](step-28b-host-build-actions.md) · [2.8c](step-28c-build-effects.md)

## 保存ログからの見積もり

一次資料は `/home/roomtv/works/logs/laminaria-step-28c-4ccae1f-probe.log`（SHA-256 `1589481524801e2dbabf4f10c30c58c8d4010133fe8a6fa31e4e4a9b67e645db`）。ヘッダーは LAMINARIA `4ccae1f`、alopexDB `ff4148c2a906bfa221a1123a209549f22ee32088`。`RESULT` のパッケージキーを [2.8c の候補対応表](step-28c-candidate-comparison.tsv) と突き合わせた。外部 402 件は通過 9、直接 frontend 停止 129、依存停止 143、target-boundary 121。共通 89 件は順に 7、78、1、3。通過 9 件はいずれも `failed_scripts=0`。core の単独検査は 81 モジュール・78 ファイル、名前と構文の診断 0。閉包の lowering には `crate_name` / `crate_type` の停止もあり、`serde_core` 単独の 554 行目と区別する。

各候補を先頭の `DIAG` で一度だけ分類した。`DIAG` の行数は 140。`BLOCKED` には、プローブがその時点で選んだ停止済みの依存（推移的依存を含む）一つが載る。これを辿った先頭の根は 43 件。型・trait、標準名とメソッドの下表 4 行に 66 件の依存停止が付く。このうちスクリプト失敗が現ログで 0 の依存側は 38 件。たとえば `serde_core` は 14 件、`libc` は 21 件、`libm` は 12 件の根。Serde の `Sized` 解決後も `libc` の両属性や build.rs の `String::from_utf8`、`libm` の属性と build.rs の `.map()` が残る。121 件の境界は型推論だけで解除できる件数を 0 とした。[プローブの集計コード](../../../crates/laminaria-run/examples/probe_alopex_readonly.rs)

**見積もりの読み方。** A は現行型系のまま次の一段で `Sized`、`var_os` 呼び出し系列、`Path::is_dir` / `Path::exists` を手当てする案。B は推論・名前/メソッド/trait 解決を接続し、標準ソースと所有 IR への型・呼び出し投影を用意する案。C は標準ライブラリの構造化シグネチャ・型名だけを取り込む案で、独自の推論・trait 受理規則を継続する。表の A/B/C は**先頭診断の原因に届く上限**。実際の解消幅は 0 から上限までで、上限まで到達するには各行の後段条件を満たす必要がある。

| 外部候補の先頭診断 | 件数（共通 89） | A | B | C | B で先頭を越える条件 |
| --- | ---: | ---: | ---: | ---: | --- |
| ライブラリ trait の意味（`Sized` 6、Error 系 4、他 `Hasher`、`AsRef` 等） | 30 (24) | 6 (4) | 30 (24) | 0 | lang item と標準 impl の領域を入力し、静的 dispatch と dyn/vtable の対応範囲を明示 |
| trait 宣言・impl・関連型・generic の形 | 35 (26) | 0 | 35 (26) | 0 | binder、関連型と const/型の置換、coherence、object safety の根拠を投影。動的呼び出しと default body は別の実体化経路 |
| std 名・型（`Drain`、`AtomicPtr`、`SystemTime` 等） | 17 (9) | 0 | 17 (9) | 17 (9) | prelude と同一ソース由来の名前を採用。FFI、atomic、alloc、実行時レイアウトは owned 実装か ABI に接続 |
| メソッド・演算（`is_dir` 8、`to_string` と `OsString` 比較各 1） | 10 (1) | 8 (0) | 10 (1) | 0 | RA の候補選択と調整に加え I/O・文字列・比較を owned op または本体に接続 |
| その他の名前（`OptionExt`、展開後の補助項目、`CRYPTO_library_init`） | 3 (0) | 0 | 2 | 0 | 最初の 2 件はスコープ・展開を一致させたときの上限。外部 C シンボルの宣言、生成とリンクは別工程 |
| マクロ・展開（`alloc::format`、`asm!`、`thread_local!` 等） | 12 (6) | 0 | 1 (1) | 0 | `alloc::format` の名前に到達する 1 件。展開から owned ops への接続が必要 |
| cfg と `rustfmt::skip` / crate 属性 | 9 (4) | 0 | 0 | 0 | 既存前処理・属性の受理を共通経路で扱う |
| `OUT_DIR` を含む生成入力不足 | 3 (2) | 0 | 0 | 0 | 下表の `snap`、`target-lexicon`、`crunchy` の build.rs が公開に達したときに再判定 |
| その他の lowering（enum 値、tuple struct、const eval 等） | 10 (6) | 0 | 0 | 0 | owned IR と runtime の意味・表現を追加する |
| **直接停止の上限** | **129 (78)** | **14 (4)** | **95 (61)** | **17 (9)** | うち B の主要 4 行は 92 件、既存の `failed_scripts=0` まで絞ると 89 件 |

`Path::is_dir` / `Path::exists` の追加だけで、A でも `protoc-bin-vendored-*` の 8 件は通過する見込みがある。この 8 件は 2.9d の方式 B の通過数から除外する。

依存停止 143 件のうち、方式 B 単独で解消できる見込みは 44 件。境界停止 121 件のうち B 単独で解消できるものは 0 件。先頭理由とスクリプトの条件が消えた候補でも、別の依存、次の診断、layout やリンクが表面化しうる。共通 89 件で唯一依存停止した `bitflags@2.10.0` がログ上辿る根は `serde_core`。根の修正後も、同じ候補集合で未解決の全依存を再確認する。

| workspace の build.rs 停止 | 本数 | A | B | C | 根拠と次の境界 |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| trait 意味 | 8 | 0 | 8 | 0 | Error 5、AsRef 3。ログ上 `Sized` は候補ライブラリ側。dyn、Box、`?`、`AsRef<Path>` の lowering が必要 |
| std メソッド | 7 | 0 | 7 | 0 | `to_string` 2、`unwrap_or_default` 3、`trim_start_matches` と `map` 各 1。trait 選択、結果型、クロージャや文字列/OS 操作を接続 |
| `var_os` → `OsString` と失敗枝 | 6 | 6 | 6 | 0 | `anyhow`、`prettyplease`、`proc-macro2`、`thiserror` 2 版、`zmij`。型表にはすでに `var_os` があり、`unwrap_or_else` のクロージャと `process::exit` の発散まで扱う |
| `String::from_utf8` | 1 | 0 | 1 | 1 | libc の associated call の型・名前。成功/失敗の owned `Result`、UTF-8 処理とその後の script が必要 |
| `alloc::format` | 1 | 0 | 1 | 0 | `target-lexicon` の名前。フォーマット引数と展開済み本体が次の条件 |
| その他の直接停止 | 10 | 0 | 5 | 1 | B の上限は `crunchy` の整数型、`paste` の parse 型、`protobuf` の `VarError::NotUnicode`、`rustversion` の dyn bound、`serde_json` の比較。C は `VarError` だけ。nix 2 版の展開、`portable-atomic` の属性、`quote` の let-else、`zerocopy` の所有 `for` は既存構文・owned IR の課題 |
| **直接停止の上限** | **33** | **6** | **28** | **2** | 表の 8+7+6+1+1 = 23 本。保存ログで再集計したその他は 10 本 |
| 下流の build effect 待ち | 12 | 0 | 0 | 0 | 直接解消は 0。A は `proc-macro2` 経由で 1、B は `libc` 系 6、`target-lexicon` 系 4、`proc-macro2` と `generic-array` 各 1 が条件付きで再評価可能。C は libc 系 6。 |

`SCRIPTS workspace` は有効 55、実行 8、公開成功 10（core からの再利用 2）、A6 構成への反映 9、失敗 45。直接分 33 と上流待ち 12 で 45。B でも snapshot の更新に必要な作用を 28 本反映できると予測しているわけではない。`libc` のスクリプトを越えると `aws-lc-sys`、`ring`、`zstd-sys` のネイティブコンパイルや隔離が残る。`thiserror`、`proc-macro2` と一部の `autocfg` 利用側には Rust 機能照会がある。公開済みリンク指示・metadata は 0。これらは host action と A12 の実行条件として別に追う。

## 選定と境界

**A** は現行 runtime と cfg の接続をそのまま使える。`Sized` の小さな追加で根の再評価ができるが、lifetime と関連型、generic method 探索、暗黙の調整、trait coherence を追加し続けると、2.5k で残した制限を別々の箇所に埋めることになる。std/core のソースを増やしても、その実装を理解する型系が追い付くまで手製の表と本体の両方を維持する。独自経路の低い固定費を保てても、再探索や実体ごとの再推論と将来の保守費が残る。

**C** の標準シグネチャ取り込みは標準型名や関数名の停止に効く。動的・generic な振る舞いの情報を型名だけに縮めると、呼び出しの型や impl の証明が欠ける。solver だけを接続する C の変形では、`DbInterner` が提供する lang items、型コンテキスト、param env、impl index と候補集合を LAMINARIA の型系から供給する必要がある。`traits.rs` の宣言・型の受理で停止する間は、そのまま solver を差し替えて除けるログ上の停止は 0。両方の依存世界を同期する費用もある。標準シグネチャの小さな投影は B の bootstrap に使う。

**B** の製品入力は LAMINARIA が解決したソース、edition、別名、基準ライブラリの版、ターゲット layout、選択済み feature と cfg、build effect の env と読み取り専用生成ファイル。その場で新規プロセスに `cargo metadata` や `rustc --print sysroot` を照会する必要はない。`core` / `alloc` / `std` のソース sysroot を固定版の内容で配布・選択し、`no_std` / `no_core`、prelude、lang items、builtin/derive と依存順序を投影する。分析用の sysroot と発行する実行時コードの境界を分ける。最初の実装では必要な標準宣言を固定ソースから読み、既存 runtime に意味と ABI が対応するものを結ぶ。未対応の標準本体は、必要な範囲を同じ owned IR → LLVM で生成するか、明示した ABI の提供元に接続する。`rlib`/`rmeta` を型情報やキャッシュの正本にせず、初回から sysroot 一括コード生成も要求しない。

`RustConfiguration` と resolver が host と target、通常/ビルド/derive 依存、edition、`target_*` と `target_feature`、feature、build.rs が作った cfg/env と `OUT_DIR` を確定する。RA DB では同じ設定を別名と target layout も含めて登録し、ホストとターゲットの違う設定は別のビューにする。同一入力に cfg と展開を二度適用しない。既存の `resolver_source` の再配置と元の `syn` 座標では式の対応が保証されないため、同じ cfg/マクロ投影のトークンと由来から、定義・式を解析時に結び付ける。展開内の span、語彙スコープ、hygiene と生成ファイル参照を維持する。最初の段階では未追跡の展開入力を含む結果はスナップショット内に限る。

1. 推論を要求された定義・本体へ遅延する。型、関連型の正規化と残存 obligation、式調整、trait item と選択済み impl、型・const 置換を取得する。`InferenceResult::method_resolution` の trait item をそのまま concrete call にしない。`lookup_impl_method` は失敗時や impl に override がない場合にも trait item を返す。証明済みの default body、型パラメータの義務、曖昧・未解決、dyn dispatch はそれぞれ違う結果として扱う。推論変数、回復型、欠落した span と ABI、曖昧な impl は下流で成功扱いにしない。RA の IDE 診断は完全な Rust 検証器の保証を与えない。所有側で ABI・layout、借用と drop、unsafe、const eval、FFI、vtable、特殊化/auto trait 等を受け入れる条件と未対応診断を持つ。
2. RA ID を、提供元とモジュール、名前空間、スコープ内の宣言、展開なら invocation と宣言位置の所有 ID に変換する。impl は trait または inherent の区別と正準ヘッダー、選択された関連項目を持つ。型の表示文字列や生の `DefId`、`ExprId`、Salsa revision は CAS に直列化しない。寿命・binder は検証用に構造化し、実体キーへ落とせる時点で消去可能な lifetime を除く。型、const 値、定義側の実効 feature とコード生成対象の ABI を正規化して A7 に要求を渡す。generic な body と確定した置換・義務を使い、複数の呼び出し元が同じ実体を使う。A9 と A12 の既存の束ね方・単一収束を引き継ぐ。[Step 2.7a](step-27a-content-addressed-items.md) · [共有項目の実装](../../../crates/laminaria-ir/src/rust_frontend/item_graph.rs)
3. A6 のアクションキーに adapter schema と RA 版、正準化した入力を含める。型、シグネチャ、layout、本体、マクロ、必要な配置情報と検索の依存辺は、以下の項目単位のキーで記録する。解析では元の入力を固定し、公開時に現在の read set と照合する。read set が照合時点のままであることを条件に結果を確定し、編集で依存が変わっていれば現行入力で再評価する。
4. 同じプロセスでは Salsa を使い回せる。メモリ予算に達したら DB を落としても A6 の結果と A7 の producer は CAS から再取得できる。無変更は RA DB の構築より先に受領書を照合する。private body 変更で呼び出し ABI が同じなら、通常呼び出し側の LLVM は再利用する。汎用本体、layout、実際に選んだ impl、展開と型付き辺の変更は読んだ範囲を無効化する。1 項目 1 ファイルのメタデータに戻さず、事実と依存を pack し、既存の到達 GC と整合させる。

`ra_ap_hir` / `hir_ty` 0.0.374 の manifest は MIT OR Apache-2.0、ワークスペースと同じライセンス表記。本段は既存ロックと依存を変えていない。採用時は標準ソースと推移依存のライセンス・NOTICE を配布入力に含めて監査する。RA 0.0.374 とその `ra-ap-rustc_next_trait_solver`、type/ABI 群 0.170.1、lexer/format 0.180.0、Salsa 0.28.7 を固定する。2.6a の混成版で `Freeze` 等の lang item の非互換を観測済み。更新は互換セットで行い、DB/ID 変換・impl 選択と負の依存、cfg/target、canonical 出力の比較を通してから A6 の入力スキーマを更新する。`rustc_driver`、Cargo や rustc を新しい製品経路に入れず、まず既存の bootstrap バイナリにリンクした同じライブラリを使う。2.5k における LAMINARIA 自身でライブラリをコンパイルする試行は Salsa の `cfg(false)` で停止したので、自己ホストの成否は今回の結論に含めない。[2.6a の版追従の証拠](step-26a-rust-analyzer-adapter.md) · [2.5k の依存試行](step-25k-reference-review.md) · [固定版の依存宣言](../../../crates/laminaria-ir/Cargo.toml)

### 増分のキーと公開

| 入力・検索 | 共有グラフで記録するキー・依存 |
| --- | --- |
| `core` / `alloc` / `std` | 固定版ソースの内容ダイジェストで入力を識別する。同じ実効構成の項目ごとの事実を一度だけ公開し、利用側で共有する。 |
| cfg・features・target | 展開後の項目トークンと、実際に読んだ cfg の値（未定義も含む）。feature と target による cfg もこの read set に含める。結果の意味に必要な ABI・layout は対応する事実への依存で表す。 |
| `build.rs` | 項目の処理で読んだ生成ファイルの内容と、実際に使った cfg/env の値。実行 ID はキーに入れない。 |
| 名前の探索 | モジュール × 名前空間 × 名前。未解決でも探索した区分を記録し、宣言や re-export の追加で該当する探索を再評価する。 |
| impl の探索 | trait × self 型の外形。候補なしの場合も探索した区分を記録する。blanket impl は別の区分に置き、適用しうる探索が依存を記録する。inherent method の探索も self 型の該当区分を追跡する。 |

RA の query 依存から意味的な read set を完全に取得できるかは未確認。追跡できない検索の結果は解析時のスナップショット内に限り、セッション間の再利用には上表の依存を記録できることを求める。クレート全体を検索領域にすると `rmeta` 単位の無効化に戻るため、永続キーには使わない。入力の変更で再評価しても互換スキーマ上の正準出力が同じなら、出力アドレスを維持して早期に打ち切り、A7・A9 を含む下流の再計算を省く。

## 全体コストの感度

独立レビューで示された rust-analyzer 0.0.374 の実測値は次のとおり。候補クレート 402 件とは別に、解析した本体数で比較する。

| 解析した本体 | 名前表の時間 | 推論 1 本あたり | ピーク RSS |
| ---: | ---: | ---: | ---: |
| 52,184 | 10.0 秒 | 1.25 ms | 1,760 MiB |
| 9,648 | 1.4 秒 | 0.55 ms | 229 MiB |

52,184 本の実測から、alopexDB の約 13.4 万関数をすべて解析する場合を単純に外挿すると、推論に約 160 秒、ピーク RSS は 1 構成あたり約 4.4 GiB。名前表の構築時間は別途かかる。標準ライブラリの解析、host/target の二重化、LLVM は外挿に含めていない。境界変換と永続化の実費、実際に要求する本体数、構成間で共有できる範囲は 2.9b 以降の確認対象。

A の追加解析は実装済みの形に対して小さい見込みだが、同等機能での再推論と探索の回数は不明。C は固定の std 読込とインデックス費に独自推論の費用が加わり、solver だけを使う形では型と依存表の二重保持が起きうる。B は要求された本体だけを遅延解析し、同じ内容と実効構成の入力を host / target 間で共有する。解析と LLVM の並行実行は全体予算に収める。CAS ヒットを先に返し、予算に応じて解析の同時実行を抑え、RA DB の一時状態を破棄する。

既存の [2.6b](step-26b-rust-name-resolution.md) の 10.66 → 28.65 GiB はデバッグテストの bootstrap ディスクで、RA を含む実行ファイルの DWARF 重複が大きい。製品ビルドの CAS サイズや解析 RSS には換算しない。既存の [2.7c](step-27c-graph-llvm-handoff.md) と [生の計測](../../../formal/evidence/step-27c-build-cost_20261231.jsonl) では 71 項目で LLVM の束ね方を変え、項目単独に対して cold の対応差中央値 −2.604 秒、生成の実割当 434,176 → 196,608 B、無編集の生成 0。このゲインを 402 パッケージへ比例外挿しない。B で相殺すべきコストは標準ソース読込、解析・変換、追加事実の I/O と LLVM/RSS の競合。回収先は標準の型解析の共有と具体化時の再解決の削減、キャッシュヒットしたホスト作用、重複のない LLVM 実体・クラスタ、無変更時の再解析と再書き出しの削減。初回は同等成果物を出せる比較経路が必要で、現状は差分の符号まで決まらない。増分は read set が狭まり、閉包全体の推論や IR の再作成を回避する場合に有利。節目の計測で全体の差を評価する。

## 縮小実験と形式検査

[実験テスト](../../../crates/laminaria-ir/src/ra_frontend/tests.rs) は Serde `pub trait Deserialize<'de>: Sized` のヘッダーと build.rs の `to_string`、`var_os`、`unwrap_or_default` の型付けを最小宣言にした。`laminaria-bootstrap` `64562e124a0d` の Linux x86-64 で、既存 DB と RA 0.0.374 を使う一件が通過した。`direct_supertraits` が `marker::Sized`、`type_of_expr` が self の借用調整、`resolve_method_call` が具体 `impl ToString for Word`、`resolve_method_call_as_callable` が generic なメソッドの `OsString` 戻り値を返す。型や impl の所有元は表示文字列から逆引きせず、構造化した HIR 宣言から `surface@1` と定義パスを投影した。入力順を逆にし DB を組み直しても同じ期待値になった。具体 impl と trait item が同じ値だという仮定は初回実験で崩れた。`resolve_method_call` が既に実装へ解決する場合があり、取得した定義の container を検査する形に直した。

この例は実ファイルの該当形を使う縮約で、実 sysroot、Serde 本体、cfg を反映した元の build.rs、`unwrap_or_else` の発散クロージャ、const 引数や generic impl 複数候補、default/dyn の区別、完全な依存捕捉と A7 実体生成は次段の確認範囲。RA API の返す定義と型の形は利用可能で、通過・速度・ディスクの改善は未測定。

[TypedFrontendBoundary](../../../formal/tla/compiler/TypedFrontendBoundary.tla) は、解析中の変更・DB 再作成とキャッシュ復元を交差させ、最新の所有 fact と A7 の単一 producer を TLC で確認した。31,988 生成、6,610 相異状態、未探索 0。空スコープの依存省略、古い結果の公開、RA ID の保存、呼び出し側別の二重所有は反例を得た。[TLC の検査条件と結果](../../../formal/evidence/FM-compiler-typed-frontend_20270101_summary.md)

## 移行の合格条件

2.9b、2.9c、2.9c′ は小さな反例と固定版の実ソースで検証する。通過数の正式な比較は 2.9d の一回の読み取り専用レーンで行う。89 件と 402 件の母集団は [候補対応表](step-28c-candidate-comparison.tsv) のキーに固定する。A6 を通過し、依存内の script 失敗が 0 の候補を通過と数える。402 件の集計では `protoc-bin-vendored-*` の 8 件を分子から除き、分母は 402 のままにする。build.rs の反映は workspace 55 本について `SCRIPTS workspace applied` と同じ定義で数える。core 単独閉包の 3/9 は別集計とする。Linux の閉包と構成、既存の通過候補、反映済み script は各段で維持する。

| 段と Result | Consumes | Must preserve | Evidence | Enables |
| --- | --- | --- | --- | --- |
| **2.9b 着手前の設計** — `core` / `alloc` / `std` のソース版と配布方法を決め、標準の事実を共有する入力を固定する | RA と標準ソースの互換条件、対象の host/target、配布ライセンス | 同じ内容の取得と識別、ソースからの型解析 | 固定する版・内容ダイジェスト・取得と配布方法・ライセンス/NOTICE を記録し、2.9b で実物を再現できることを確認する | 2.9b が標準の項目を入力にして解析を共有できる |
| **2.9b 実装** — 固定版の実物の `core` / `alloc` / `std` と `serde_core` から、型付き事実を A7 の単一 producer と object まで通す | 着手前に固定した標準ソース、`serde_core` の実ソース、2.8c の cfg と作用 | 既存の通過 7/89、9/402 と反映 9/55、所有グラフの正準 ID と単一 producer | 二つの利用側と複数の成果物要求で同じ実体を使い、共有グラフの producer が一つであることを確かめる。成果物ごとに到達項目を LLVM へ渡し、一つの成果物内で重複なく object を生成する。クレートを指定したライブラリ出力と、ビルド済みネイティブライブラリのリンク入力を確認する。名前・impl の負の依存、解析中の編集、default body の静的呼び出しと dyn dispatch の区別を反例で検証する。DB 再作成後も正準出力は一致する。名前表の時間とピーク RSS を記録し、必要な本体だけを遅延解析して設定したメモリ上限を強制できることを確かめる | 型付き事実を host action と target ABI に使い、重複した推論・具体化・object 生成を省ける |
| **2.9c 実装** — build.rs の反映を **16/55 以上**に増やし、生成作用を共有する | 2.9b の型付き事実、2.8c の停止ログ、既存のホスト隔離と生成 CAS | 既存効果、直接の `DEP_*`、リンク順、A7 単一所有。無変更の RA/LLVM/host action を再利用する | `libc` と、`var_os` 系以外の少なくとも一つの別系統を含め、固定版 script の実行・反映・再利用を確認する。並行して属性・cfg・マクロに起因する 5 つの根を修正し、連鎖を追う（`libc` 37、`memchr` 17、`libm` 14、`typenum` 12、`unicode-ident` 9）。作用を変更しても無関係な A9 項目は再実行されない | 2.9d で生成ソースと cfg を使う依存閉包の進捗を比較できる |
| **2.9c′ 実装** — proc macro を LAMINARIA でビルド・実行し、展開結果を内容アドレスの CAS に保存して共有する | 2.9b の型付き項目、2.9c のホスト作用、境界停止 121 件（proc macro 自身 29 件、利用側 92 件） | host/target の区別、ABI、hygiene、展開の由来と依存、A7 単一所有 | 最初の対象は `tokio-macros`、`tracing-attributes`、`zerocopy-derive`。rustc の `proc_macro` クレートのブリッジと rust-analyzer の `proc-macro-srv` の実装を読み、互換境界と起動方式を設計する。実物の host macro と利用側で展開・再利用を確認し、入力変更が該当する展開だけに伝播することを示す | 2.9d で境界を通過する候補を確認し、展開の重複実行と重複保持を省ける |
| **2.9d 実装の節目** — 依存閉包で通過する候補を増やし、共有された型・生成作用・展開を検証する | 2.9c の反映結果、2.9c′ の proc macro と展開 CAS、固定候補表 | 固定版、固定 89/402/55、cfg と provenance。生成・型のキーと LLVM の作業単位を分離する | **20/89 以上、40/402 以上、build.rs 20/55 以上**。`serde_core`、`libc`、`libm`、`memchr`、`typenum`、`unicode-ident` の **6 件中 4 件以上**が通過し、境界停止 121 件のうち **10 件以上**が境界を越えて次の段へ進む。通過・次段の停止理由を候補ごとに記録する | 公開 CLI で通す閉包と、要求成果物に向けて残る阻害点が分かる |
| **2.9d′ 実装** — 公開 CLI の `build` を `ItemHandoff` 経路に切り替え、未対応の入力は診断で停止する | 2.9d の閉包記録、現行の `build` → `run_project_generation` → `run_and_record_with_doctor` → `prepare_cargo_wrapping` → `rustc_wrapper` | 公開 CLI が要求した成果物の契約、A7 の単一 producer、A12 の単一収束 | 公開 `build` で項目グラフから実行可能な成果物まで通る。未対応入力の診断と Cargo へのフォールバック 0 件をプロセス記録で確かめる。Cargo ベースライン計測とそのラッパーを `scripts/research/` など製品経路から独立した計測用の場所へ移す | 2.9e が製品と同じ入口で全体を計測できる |
| **2.9e 効率の節目** — 公開 `build` で alopexDB の要求成果物を生成し、全体時間と生成・保持ディスクを縮める | 2.9d′ の CLI、要求成果物の依存閉包、比較対象の同等成果物 | 2.9d の通過候補、成果物の ABI・機能、必要な build.rs 効果、A12 単一収束 | 必要な依存が全件通り、成果物が動くことを確認する。cold、無編集、代表編集を少数回ずつ実行し、host action から LLVM・リンクまでの wall time、ビルドのプロセスツリー全体のピーク RSS、生成と GC 後保持の論理サイズ・実割当を測る。各試行で **Cargo と `rustc` の起動が各 0 回**、全体のピーク RSS が計測前に定めた上限以下であり、同一成果物を作る比較経路より全体時間・生成量・保持量が縮むことを合格条件とする | LAMINARIA の共有グラフでのビルドを標準運用にする判断 |

2.9d の **20/89 と 40/402** は、基準の通過数から方式 B で増やせる余地の約 2 割を取り込む目標値であり、実測に基づく予測ではない。合格条件に届かない場合は停止理由を確認する。**13/89、27/402、16/55** のいずれかを下回った場合は、方式 B を見直す。2.9b で固定版の実ソースを正準型・選択・依存に写せない場合も、B を広げる前に原因を再評価する。共通の A6/A7 境界は C を採り直す場合にも利用できる。

## 旧経路の整理

2.9a（`7585745`）で、Cargo の metadata や `rustc` の dep-info/metadata とネイティブオブジェクトを扱うテスト専用 backend、専用の source projection と関連テストを削除した。所有経路では `ItemHandoff`、`LlvmIrBackend`、既存の CAS、Linux の build effect とリンクの検証を使う。`cargo_metadata` ライブラリはクロスエコシステムの入力取り込みで使う。

公開 CLI から到達するラッパーは 2.9a 時点で残っており、`run` と `self-build` の計測・bootstrap にも関わる。公開 `build` の切り替えと計測用ラッパーの移設は 2.9d′ で行う。[現行 CLI](../../../crates/laminaria-cli/src/main.rs) · [プロジェクト実行](../../../crates/laminaria-run/src/project_build.rs) · [計測の入口](../../../crates/laminaria-run/src/lib.rs)
