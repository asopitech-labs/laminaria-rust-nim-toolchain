# Step 2.8c Linux の依存閉包に build script の効果を渡す

alopexDB の Linux x86-64 GNU ビルドに必要な cfg、生成ソース、直接依存のメタデータとネイティブリンク入力を LAMINARIA の共有グラフで選ぶ。実装検証では小さな ELF と固定版の実ソースで経路を確認する。

| Result | Consumes | Must preserve | Evidence | Enables |
| --- | --- | --- | --- | --- |
| ホスト照会と定数評価の整合 | Serde、libc、crossbeam-utils の build.rs と対象 cfg | Linux GNU のターゲット定義、型が合う不変の格納領域、元のパッケージの内容 | 照会テスト、実物から取り出した定数、ホスト ELF | 同じ lowering 経路を複数の build script が使える |
| 直接依存の効果を公開 | script stdout、生成ファイル、manifest の `links` と解決済みの辺 | 成功した出力だけを公開、A7 の単一所有、A9 の項目再利用 | メタデータ経由での生成ファイルの読み取り、リンク入力の変更と再リンク | 生成物を共有し、無効化を値を読む build script と A12 へ限定する |
| Linux の候補から次の停止点を得る | alopexDB 固定版の manifest、lock、ローカルレジストリ | 読み取り専用、既定機能、cfg と target 指定、旧候補からの対応 | 候補対応表、script 実行・反映・失敗の個別記録 | 実プロジェクトに必要な lowering を次に選べる |

## 上流実装と照会水準

rustc の名前解決はパスの途中で確定した名前空間を保持する。rust-analyzer の hir-def も、型名前空間と同名のモジュールを区別し、パスに応じて builtin を再探索する。LAMINARIA は利用中の hir-def と所有ランタイムの名前表にこの区別を写す。`std::*` と `core::*` から見える旧来の `f32`、`f64` モジュールを追加し、ローカルの `self::core` とプリミティブ型のスコープを保持した。診断属性は既知の形式を受け付ける。 [rustc_resolve](https://github.com/rust-lang/rust/blob/1.96.0/compiler/rustc_resolve/src/late.rs) · [hir-def 0.0.374 のパス解決](https://docs.rs/ra_ap_hir_def/0.0.374/src/ra_ap_hir_def/nameres/path_resolution.rs.html)

rustc の const eval は配列への参照からアドレスを引き継ぎ、長さを加えてスライスにする。hir-ty も配列の型・長さを評価して同じ形のポインタを作る。この処理を所有 IR に写し、配列、タプル、読み取り専用スライスの要素型を照合する。A7 の項目が参照するスライスには内容で識別した静的格納先を割り当て、LLVM に配列とアドレス・長さを渡す。借用の由来検査は維持した。 [rustc const eval](https://github.com/rust-lang/rust/blob/1.96.0/compiler/rustc_const_eval/src/interpret/cast.rs) · [hir-ty 0.0.374 の consteval](https://docs.rs/ra_ap_hir_ty/0.0.374/src/ra_ap_hir_ty/consteval.rs.html) · [hir-ty 0.0.374 の MIR evaluator](https://docs.rs/ra_ap_hir_ty/0.0.374/src/ra_ap_hir_ty/mir/eval.rs.html)

応答の互換水準を 1.85.0 から 1.63.0 に下げた。Serde 1.0.228 の build.rs は 1.64 で `core::ffi::CStr` と `alloc::ffi::CString` の使用を選ぶ。所有 frontend はこれらの使用を lowering できないため、照会水準をその直前に置く。Serde Core は `no_core_cstr`、`no_core_num_saturating`、`no_core_net`、`no_diagnostic_namespace`、`no_core_error` を出す。Serde derive の 1.61 の閾値と `target_has_atomic` の 1.60 の閾値は満たし、Linux の幅集合を照会・環境・cfg 評価で共有する。libc の manifest は最低版 1.65 を宣言している。実際の build.rs の版分岐は 1.80 以上で check-cfg を追加するもので、照会を下げても Linux の ABI 選択は同じ。版、照会からの cfg、A6 の cfg 評価を同じテストで比較する。 [serde_core 1.0.228 の build.rs](https://docs.rs/crate/serde_core/1.0.228/source/build.rs) · [libc 0.2.186 の build.rs](https://docs.rs/crate/libc/0.2.186/source/build.rs)

## 共有グラフの入力

- 書き出したファイルのパスとバイト列で生成ツリーを識別する。cfg、check-cfg と `rustc-env` はツリーを参照する frontend 入力になる。順序付きリンク指示とメタデータを足した出力全体は作用の受領書に残す。リンクやメタデータだけの変更では同じ生成ツリーが再利用される。IR 出力版は 35。
- `cargo:KEY=VALUE` と `cargo::metadata=KEY=VALUE` を読み、直接依存の `links` とキーから `DEP_*` 環境を組み立てる。消費側のアクションキーには投影した値が入る。`OUT_DIR` を指す値は生成ツリー相対で保存し、実行時に確定済みツリーを読み取り専用で渡す。TLC の HostScriptActions は標準ケースで 651 生成、240 異なる状態、未探索 0。メタデータを消費側のキーから外す反例は `CurrentCacheHit` に違反した。 [Cargo のメタデータ投影](https://github.com/rust-lang/cargo/blob/0.96.0/src/cargo/core/compiler/custom_build.rs) · [rust-analyzer の build script 入力境界](https://github.com/rust-lang/rust-analyzer/blob/master/crates/project-model/src/build_dependencies.rs)
- `rustc-link-lib`、`rustc-link-search`、`rustc-link-arg` 系統と `rustc-flags` の `-l` / `-L` を順序付きで保持する。Linux GNU の実行ファイルに属する指示から、探索先、ELF ライブラリ・アーカイブ、LLD 引数を決める。Mach-O framework、MSVC、Wasm 向けの指示は理由付きで記録する。バイナリ名や target 種別を指定する引数には適用範囲がある。A12 は選んだファイルの内容と順序付き引数を受け取り、LLVM の項目オブジェクトと一度の `ld.lld` で収束させる。ライブラリの変更だけでリンクをやり直し、A9 のオブジェクトを再利用する反例を実行した。 [rustc の native library 収集](https://github.com/rust-lang/rust/blob/1.96.0/compiler/rustc_metadata/src/native_libs.rs)
- Linux の既定閉包で `cc` をビルド依存に持つ script は 3 本。 `aws-lc-sys`、`ring`、`zstd-sys` の C/C++/ASM 生成は後続の作用として扱う。静的アーカイブの入力経路はテストで事前に組み立てたアーカイブで確認した。

## プローブと検証

Linux の `laminaria-bootstrap` イメージ `64562e124a0d` と alopexDB `ff4148c2a906bfa221a1123a209549f22ee32088` を使用。ルート workspace メンバーの既定機能から通常依存とビルド依存を辿る。manifest の `cfg(...)` とターゲット三つ組を評価する。開発依存は対象外。アーカイブを補うときはロックの SHA-256 を照合する。

外部候補は 402 件。旧 142 件のうち 89 件が共通、53 件が今回の閉包外、313 件が新規。Windows 専用の旧候補は閉包外になった。 [全候補の対応表](step-28c-candidate-comparison.tsv)

`SCRIPTS` は有効な script、プロセス実行、公開成功、frontend 構成への反映、失敗の件数を含む。`SCRIPT` はキャッシュヒットや実行前停止を記録する。`SCRIPT-FAIL` は理由を表示し、外部候補の `RESULT` にはその閉包の失敗本数を添える。上流に frontend 診断がある候補は `frontend-dependency` として数える。旧レーンとは候補集合と診断の集計方法が異なる。

実物の libc から `ALLOWED_CFGS`、`CHECK_CFG_EXTRA`、`MUSL_REDIR_TIME64_ARCHES`、crossbeam-utils から `NO_ATOMIC` を取り出し、一つの小さなホスト ELF で型・長さ・値を検査した。実行 1 本、反映 1 本。crossbeam-utils 0.8.21 は今回の Linux 既定閉包外。固定版の build.rs 本体を別に検証し、`split(...).collect()` の lowering が最初の停止点になった。

### 実行と反映

| 対象 | 有効 | 実行 | 公開成功 | frontend 反映 | 失敗 |
| --- | ---: | ---: | ---: | ---: | ---: |
| alopex-core 単独の通常・ビルド依存閉包 | 9 | 3 | 3 | 3 | 6 |
| workspace 全メンバーの既定閉包 | 55 | 8 | 10 | 9 | 45 |

workspace の公開成功には、先行する core レーンで公開した作用の再利用 2 本を含む。workspace の 1 本は build script として公開され、通常ライブラリの frontend 構成には適用されない。両レーンで公開されたリンク指示とメタデータはそれぞれ 0 件。現在の閉包でリンクに必要な build script は、その効果を作る前の型・構文・ビルド依存で停止した。実際のアーカイブの受け渡しと `DEP_*` の反映は小さな ELF で確認した。

core の構文・名前検査は 81 モジュール、78 ファイル、診断 0。core 全閉包の lowering は `crate_name` と `crate_type` の属性で停止した。Serde 2 本と crc32fast は core で実行・反映された。Serde Core の単独 lowering は `self::core::f32` を越え、`Deserialize<'de>: Sized` の trait semantics で停止した。libc の build.rs は定数スライスと `std::process::Output` の型を越え、次は `String::from_utf8`。このほか所有コレクションの `for`、`Box<dyn Error>`、`process::exit` の発散、`let-else`、Rust のコンパイル probe とネイティブコンパイルが残る。

Step 2.8c の回帰テストは 4 件。照会と A6 の cfg の一致、実物と同形の定数とモジュールのホスト ELF、メタデータ・ネイティブライブラリ変更時の再利用、Linux 三つ組と cfg による依存辺の選択を検証する。alopexDB 全体のビルド時間と生成・保持ディスク量は効率検証で計測する。
