# Step 2.8a build script の生成物を A6 へ渡す

alopexDB の依存閉包で `serde_core` と `serde` の生成ソースを読めるようにする。build script の出力は内容で識別し、A6 が参照した定義と型だけを下流の項目に反映する。alopexDB 全体のビルド、時間、生成・保持ディスク量の測定はこのステップの対象外。

| 結果 | 入力 | 保持する条件 | 証拠 | 次に可能になること |
| --- | --- | --- | --- | --- |
| 実際の build script と効果を特定 | alopexDB のロック、manifest、対応するパッケージソース | checkout と registry を読み取り専用で扱う | 694 パッケージを照合した棚卸しと Linux resolver の結果 | ホスト実行、生成処理、ネイティブ依存の境界を判断できる |
| 生成物を内容で再利用 | script とビルド依存のソース、環境、観測した再実行条件 | 失敗や部分出力を A6 に公開せず、同じ出力を共有する | 監視入力の変更と復元、破損、隔離、失敗・修復の反例 | 生成ノードを既存の A6/A7 項目経路へ接続できる |
| Serde の生成ソースを解決 | 検証済みの Serde 1.0.228 の script、manifest、cfg | macro と型の診断を維持し、対象に Cargo/rustc を起動しない | 最終ソースによる前後比較と TLC | 閉包の次の lowering 阻害要因を特定できる |

## 棚卸し

alopexDB `ff4148c2a906bfa221a1123a209549f22ee32088` のルート `Cargo.lock` にある 694 パッケージを対象にした。workspace メンバーの実行時依存のほか、ロックに含まれる別ターゲット、オプション、ビルド・開発依存を含む。ローカルの manifest と registry の展開済みソース、キャッシュ済みアーカイブを読んだ。不足していた 22 アーカイブは一時領域で取得し、ロックのチェックサムを照合した。manifest の `package.build` と既定の `build.rs` を突き合わせ、`build = false` を除外した。パッケージの build script と、効果を判定するのに必要な補助モジュールを読んだ。

117 本を確認した。10 本に C/C++/アセンブリをビルドする分岐がある。ヘッダーから Rust バインディングを生成する分岐は `aws-lc-sys`、`libsqlite3-sys`、`zstd-sys`。ネイティブのビルド分岐だけを数えており、同梱済みアーカイブ、システムライブラリ、Nim パーサの参照や、ホストコンパイラへの Rust の機能照会は別に記載した。

`alopex-core` から辿ったロック上の閉包は 48 パッケージ、script 13 本。Linux x86-64 GNU の既定機能でプローブの A6 閉包に残る script は次の 7 本。C/C++/アセンブリのビルド分岐を持つものはない。

| パッケージ | 出力と外部コマンド |
| --- | --- |
| serde_core 1.0.228 | `private.rs`、条件付き cfg・check-cfg。コンパイラ版照会 |
| serde 1.0.228 | `private.rs`、追加の cfg、条件付き check-cfg。コンパイラ版照会 |
| crc32fast 1.5.0 | ARM CRC32 intrinsics の cfg・check-cfg。コンパイラ版照会 |
| libc 0.2.186 | Rust/ターゲット能力の cfg・check-cfg。コンパイラ版照会 |
| zerocopy 0.8.33 | Rust/ターゲット能力の cfg・check-cfg。コンパイラ版照会 |
| snap 1.1.1 | `tag.rs` と `crc32_table.rs`。外部コマンドなし |
| thiserror 1.0.69 | cfg・check-cfg。Rust probe を一時出力先でコンパイル |

ロック上で core から到達し、上の 7 本に含まれないものは `proc-macro2`、`quote`、`rustversion`、`valuable`、`wasm-bindgen`、`wasm-bindgen-shared`。詳細は全件表に含めた。

## 方式と入出力

Step 2.5c（`a09a866`）は script の起動、stdio 指示行、cfg と compile-time environment、`include!` を持っていた。Step 2.7b（`41f241b`）は script を項目グラフから LLVM と LLD へ送る経路を追加した。Step 2.6d の臨時投影でも Serde の `private.rs` が macro の次の障害まで進めることを確認していた。調査時に issue #50 の build effect 境界、#92 の owned 経路、2.7a–2.7c の設計・計測と作業履歴を確認した。rust-analyzer は build script の cfg/env/OUT_DIR と proc macro の dylib を別の結果として project model へ投影する。参照した取得経路は Cargo/外部コンパイラに依存するため、LAMINARIA は既存の項目グラフと locked derive provider を使う。[Step 2.6d](step-26d-shared-derive-expansions.md) · [Step 2.7b](step-27b-content-addressed-items-impl.md) · [Step 2.7c](step-27c-graph-llvm-handoff.md) · [issue #50](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/50) · [issue #92](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/92) · [rust-analyzer build dependencies](https://github.com/rust-lang/rust-analyzer/blob/master/crates/project-model/src/build_dependencies.rs) · [rust-analyzer proc macro API](https://github.com/rust-lang/rust-analyzer/blob/master/crates/proc-macro-api/src/lib.rs)

方式 **(c)** を採用した。通常の script は既存の A6/A7 → A9 → LLVM → LLD のホスト ELF として実行する。ホスト項目の CAS を共有する。Serde 2 本は版照会に `std::process::Command` を使い、現在の Rust subset ではその本体を lowering できない。1.0.228 の script 本文 SHA-256 が、棚卸しした値と一致したときだけ処理を投影する。上流リテラルに manifest の patch 版を差し込み、それぞれの `private.rs` を生成する。外部コンパイラ変数が無いときの早期 return に合わせ、`serde` だけが `if_docsrs_then_no_serde_core` を有効にする。上流の本文が変わった場合は通常経路の診断を返す。recipe の適用はホストプロセスの実行数に含めない。

- **実行キー**は IR 版、提供元、script とビルド依存のソース・include、manifest、edition、feature、生成入力、実行環境とホストツールの識別子から作る。`rerun-if-changed` のファイル内容と `rerun-if-env-changed` の有無・値を含む観測値で、対応する受領書を探す。指示がなければパッケージ直下の `.git`、`target` と CAS・scratch を除いたツリーが既定の監視対象。実行し直す際は、新たに宣言される監視先も含めてパッケージの前後を照合する。ホストソースの lowering は現在、実行キャッシュの検索前にも行う。
- **出力**は生成ファイルの相対パス・内容と、cfg、check-cfg、env、link 指示の内容で識別する。同じ出力は実行キーが異なっても同じツリーを共有する。成功時は検証した保存物を安定した `OUT_DIR` の参照先にし、受領書を公開する。失敗時は以前の参照を復元する。公開済みツリーの破損は再実行で修復する。A6 は `env!`、`concat!`、`include!` をこの構成で解決する。共有スナップショットの `generated-input` 行は出力ダイジェストを保持する。A9 キーには生成ツリー全体のダイジェストを混ぜず、項目が実際に使った型と lowering 結果で決める。
- **隔離**は Linux の Landlock ABI 3 以降と seccomp を使う。cwd は manifest のパッケージディレクトリで、パッケージと GNU ローダー・ランタイムは読み取り、書き込みは一時出力ツリーに許す。ソケット、子プロセスの生成、未宣言の FFI を拒否し、起動前の追加 fd を閉じる。環境は明示した `CARGO_PKG_*`、`CARGO_CFG_*`、feature、固定値と、`LAMINARIA_BUILD_ENV` の空白区切りリストで許可した値から作る。A6 のターゲット条件と script 用の `CARGO_CFG_*` は同じターゲット定義から得る。安定した結果は、ソースと宣言した監視入力が表す範囲で再利用する。
- **失敗**はパッケージ名、script パス、診断を返す。非ゼロステータスと標準出力・標準エラー、`cargo::error`、現時点で解釈できないネイティブ link 指示は下流の公開を止める。ネイティブツールと `DEP_*` metadata の実行・受け渡しは今後のグラフ入力になる。詳細な互換指示は [Cargo build script 仕様](https://doc.rust-lang.org/cargo/reference/build-scripts.html) と [環境変数の仕様](https://doc.rust-lang.org/cargo/reference/environment-variables.html) を参照した。

ホストの実行キャッシュヒットと出力ツリー共有で、省ける作業はホスト LLVM、ホストリンク、script の実行、および生成物の重複保存。型付き項目が同じ場合にはターゲット LLVM も省ける。現状の host CAS は過去のアクションと生成物を保持する。明示 GC がターゲットの索引だけを扱うため、複数 script の有効なルートを追跡する host GC が必要。全体ビルドの保持ディスク量はこの段階では判定していない。

## Step 2.7c の追加検証

LLVM ワーカーの既定上限は `available_parallelism()` と ready job 数の小さい方。取得失敗時は 1。CPU affinity やコンテナ制約を反映でき、待機中のジョブを処理するのに必要な数だけを使う。公開キューの上限も同じ予算で維持する。4 固定だった過去の計測値は変更前の記録として扱う。

32 関数チェーンの `f01` を境界が移る名前 `renamed1` に変更すると、再ビルドは 3 項目。うちコードと ABI が同じでも所属グループの変更で再ビルドされた項目は `f00` の 1 件で、ELF の結果は両方 33。この反例は改名の影響を検出・計数する。分割アルゴリズムは同じだが、項目 CAS の名前空間が境界用ハッシュにも入るため、IR 33 の試走では 2.7c と境界が異なる。

`chain_calls` は ELF 逆アセンブル上の静的な call/jump 数。`chain_dynamic_depth` は同じ型付きチェーンを入力 0 で一度実行したときの、エントリ以下の最大ネスト。基準は 64、辺を追加すると 65。5 方式のウォームアップ 1 ブロックで基準の静的件数は Whole 0、Items 64、Clusters 58、Workers 64、ClusterWorkers 58 だった。Workers と ClusterWorkers の cold では 12 ワーカーが起動した。時間とディスクの比較にはこの試走を使わない。インライン化や末尾呼び出しを含む LLVM 後の物理スタック深さはこの指標の対象外。

## 検証と読み取り専用プローブ

`scripts/local-ci.sh` はフォーマット、Clippy、Rust 765 件、Nim 2.2.10 の 43 件を通過した。Rust の内訳に `llvm_ir_backend` 95 件と `llvm_handoff_test` 33 件を含む。既定実行で ignored は 7 件。そのうち動的深さの試走 1 件を別途実行した。初回はコンテナ全体への `CARGO_TARGET_DIR` 上書きがある状態で既存テストが失敗したため、上書きを外した。次の実行で旧 IR と旧ワーカー上限を参照していた 2 つのアサーションを見つけ、修正後に全体を再実行した。デバッグ用インタプリタの深さ計測は専用スタックで再実行して通過した。

Linux x86-64 の `laminaria-bootstrap` イメージ `64562e124a0d`。Step 2.7c と同じ alopexDB リビジョン、ロック済み registry と `libc 0.2.186` アーカイブ。コンテナの対象ソースは読み取り専用でマウントし、生成ツリーは一時領域だけを使った。

| 項目 | Step 2.7c | Step 2.8a |
| --- | ---: | ---: |
| alopex-core 検査モジュール / ファイル | 81 / 78 | 81 / 78 |
| alopex-core 検査診断 | 0 | 0 |
| 外部候補が frontend lowering を通過 | 27 / 142 | 27 / 142 |
| 外部 frontend 停止 / 診断 | 104 / 110 | 104 / 110 |
| 外部 resolver / target-boundary 停止 | 8 / 3 | 8 / 3 |

プローブは各候補の script 名と投影済み script 名を表示する。上表の `pass` は frontend 指標で、27 件のうち 18 件に未投影の script がある。core の 7 本のうち投影は Serde の 2 本。閉包の lowering は `serde_core` の `OUT_DIR` と `include!` を越え、`serde_core/src/de/mod.rs:138:24` の `declare_error_trait!` で停止した。 `::` を反復の区切りとする構文を matcher が扱えない。閉包全体の lowering は未完了。ホスト実行側には `crc32fast` の版照会や `snap` のテーブル生成も残る。Rust の独自機能判定とネイティブ効果を共有グラフに追加する必要がある。

IR 33 では項目 CAS 名前空間を `item-handoff-v3` に変えた。旧名前空間に受領書を置く反例で cold から再開する。TLA+ では A6 が公開した生成入力を、消費する項目だけのキーに追加した。TLC 1.7.4 は 766,301 生成、49,368 異なる状態、深さ 23、未探索 0 で正常モデルを通過。生成入力の依存辺を外す反例と、生成物を使わない呼び出し側に混ぜる反例は、それぞれ `CurrentRegistration` と `ReuseUnchangedItems` に違反した。従来の 5 反例も検出した。

## 全件表

アーカイブ内で明示されたパスが `build.rs` 以外の場合は記載した。複数版の同じ挙動を 1 行にまとめた。cfg 欄には `rustc-cfg` / `rustc-check-cfg`、link 欄には `rustc-link-*`、env 欄には `rustc-env` を含めた。実際に発行する指示は feature、ターゲット、環境に依存する。

| パッケージ | 主な生成物・指示 | 外部コマンド、ネイティブビルド |
| --- | --- | --- |
| ahash 0.7.8 / 0.8.12 | cfg | version_check 経由の版照会 |
| alopex-py 0.8.12 | Python 拡張 link 引数と rpath | Python、python3-config、PyO3 環境照会 |
| alopex-server 0.8.12 | `OUT_DIR` の tonic/prost Rust ソース | 同梱 protoc |
| alopex-sql 0.8.12 | 検証済み Nim パーサの link 検索パス | 既成の静的・共有ライブラリを読む |
| anyhow 1.0.104 | cfg、Rust 診断機能 probe の一時出力 | Rust probe のコンパイル・版照会 |
| aws-lc-rs 1.17.1 | cfg、設定に応じた link 引数 | なし |
| aws-lc-sys 0.42.0 (`builder/main.rs`) | ネイティブライブラリ、ヘッダー、バインディング、cfg、link、metadata | C/C++/ASM、cc または CMake、構成により bindgen・NASM |
| blake3 1.8.5 | cfg、構成に応じた静的ライブラリと link | cc による C/ASM、pure 構成あり |
| borsh 1.8.0 | cfg aliases | なし |
| bytecheck 0.6.12 | cfg | なし |
| crc32fast 1.5.0 | cfg | コンパイラ版照会 |
| crossbeam-epoch 0.9.20 / crossbeam-utils 0.8.21 | cfg | なし |
| crunchy 0.2.4 | `OUT_DIR/lib.rs`、`CRUNCHY_LIB_SUFFIX` env | なし |
| flatbuffers 24.12.23 | cfg | なし |
| fs-err 3.3.1 | cfg と autocfg の一時出力 | autocfg 経由の Rust probe |
| generic-array 0.14.7 | cfg | version_check 経由の版照会 |
| getrandom 0.3.4 / 0.4.3 | cfg | 0.3.4 はコンパイラ版照会、0.4.3 はターゲット設定 |
| httparse 1.10.1 | SIMD cfg | コンパイラ版照会 |
| iana-time-zone-haiku 0.1.2 | ネイティブライブラリと link | cc による Haiku 用 C++ |
| icu_normalizer_data 2.1.1 / icu_properties_data 2.1.2 | baked data の cfg | なし |
| instability 0.3.11 | check-cfg | なし |
| jemalloc-sys 0.5.4+5.3.0-patched | jemalloc アーカイブ、ヘッダー、cfg、link、metadata | shell/configure、make、cc |
| jni 0.22.4 | cfg | なし |
| jni-macros 0.22.4 | cfg | rustc_version 経由の版照会 |
| libc 0.2.186 | cfg | コンパイラ版照会 |
| libm 0.2.15 | cfg と env | なし |
| libsqlite3-sys 0.28.0 | `OUT_DIR` の bindings、link、metadata | pkg-config/vcpkg または同梱 SQLite を cc、構成により bindgen |
| lz4-sys 1.11.1+lz4-1.10.0 | LZ4 アーカイブ、ヘッダー、link、metadata | cc |
| matrixmultiply 0.3.10 | cfg と autocfg の一時出力 | autocfg 経由の Rust probe |
| memoffset 0.6.5 / 0.7.1 / 0.9.1 | cfg と autocfg の一時出力 | autocfg 経由の Rust probe |
| minicov 0.3.8 | LLVM profiler runtime のアーカイブ、link | cc が clang を使用 |
| nix 0.29.0 / 0.30.1 / 0.31.3 | OS の cfg | なし |
| num-traits 0.2.19 | cfg と autocfg の一時出力 | autocfg 経由の Rust probe |
| numpy 0.29.0 | PyO3 設定に基づく cfg | PyO3 経由の環境照会 |
| objc2 0.6.3 | cfg | なし |
| object 0.37.3 | cfg | コンパイラ版照会 |
| oid-registry 0.7.1 | `OUT_DIR/oid_db.rs` | なし |
| parking_lot_core 0.9.12 | cfg | なし |
| paste 1.0.15 | cfg | コンパイラ版照会 |
| portable-atomic 1.15.0 / portable-atomic-util 0.2.4 | cfg | 同梱 version モジュールの版照会 |
| prettyplease 0.2.37 | check-cfg | なし |
| proc-macro2 1.0.105 | cfg、probe の一時出力 | コンパイラ版照会・Rust probe |
| prometheus 0.14.0 | gen feature で package の `proto/` に Rust ソース | protobuf_codegen の生成処理 |
| protobuf 3.7.2 | `OUT_DIR/version.rs`、cfg | なし |
| pulldown-cmark 0.13.4 | gen-tests feature でテスト用 Rust ソース | なし |
| pyo3 0.29.0 / pyo3-ffi 0.29.0 | cfg、Python ライブラリの link と構成 | PyO3 経由の Python・コンパイラ照会、構成依存 |
| quinn 0.11.11 / quinn-udp 0.5.14 | cfg aliases | なし |
| quote 1.0.43 | cfg | コンパイラ版照会 |
| radium 0.7.0 | atomics の cfg | なし |
| rayon-core 1.13.0 | 再実行指示 | なし |
| ref-cast 1.0.26 | `OUT_DIR/private.rs`、cfg | コンパイラ版照会 |
| rend 0.4.2 / rkyv 0.7.46 | cfg | なし |
| ring 0.17.14 | アーカイブ、生成ヘッダーやアセンブリ、link | cc、ar、構成により Perl/NASM、既成 ASM も使用 |
| rust_decimal 1.42.1 | `OUT_DIR/README-lib.md` | なし |
| rustix 0.38.44 / 1.1.3 | cfg、Rust probe の出力 | Rust probe のコンパイル |
| rustls 0.23.36 | feature 条件付き cfg | rustversion の版情報 |
| rustversion 1.0.22 (`build/build.rs`) | `OUT_DIR/version.expr`、cfg | コンパイラ版照会 |
| serde 1.0.228 / serde_core 1.0.228 | `OUT_DIR/private.rs`、cfg | コンパイラ版照会 |
| serde_json 1.0.149 | cfg | なし |
| signal-hook 0.3.18 | feature 条件付きアーカイブ、link | cc による siginfo ヘルパーの C |
| snap 1.1.1 | `OUT_DIR/tag.rs` と `crc32_table.rs` | なし |
| syn 1.0.109 | cfg | コンパイラ版照会 |
| system-configuration-sys 0.5.0 | Apple framework の link | システムライブラリ参照 |
| target-lexicon 0.13.4 | `OUT_DIR/host.rs`、cfg | コンパイラ版照会 |
| terminfo 0.8.0 | `OUT_DIR/names.rs` | なし |
| thiserror 1.0.69 / 2.0.17 | cfg、Rust probe の一時出力。2.0.17 は `OUT_DIR/private.rs` も生成 | Rust probe のコンパイル。2.0.17 は版照会も実施 |
| tiny-keccak 2.0.2 | feature 選択の検査 | なし |
| valuable 0.1.1 | atomics の cfg | なし |
| wasm-bindgen 0.2.126 | cfg・Wasm link 指示 | rustversion の版情報 |
| wasm-bindgen-shared 0.2.126 | schema hash と版文字列の env | git |
| winapi 0.3.9 | cfg、Windows link 指示 | 既成ライブラリを参照 |
| winapi-i686-pc-windows-gnu 0.4.0 / winapi-x86_64-pc-windows-gnu 0.4.0 | Windows GNU の link 検索パス | 同梱済み import library |
| windows_aarch64_gnullvm 0.48.5 / 0.52.6 / 0.53.1 | Windows link 検索パス | 同梱済み import library |
| windows_aarch64_msvc 0.48.5 / 0.52.6 / 0.53.1 | 同上 | 同上 |
| windows_i686_gnu 0.48.5 / 0.52.6 / 0.53.1 | 同上 | 同上 |
| windows_i686_gnullvm 0.52.6 / 0.53.1 | 同上 | 同上 |
| windows_i686_msvc 0.48.5 / 0.52.6 / 0.53.1 | 同上 | 同上 |
| windows_x86_64_gnu 0.48.5 / 0.52.6 / 0.53.1 | 同上 | 同上 |
| windows_x86_64_gnullvm 0.48.5 / 0.52.6 / 0.53.1 | 同上 | 同上 |
| windows_x86_64_msvc 0.48.5 / 0.52.6 / 0.53.1 | 同上 | 同上 |
| winreg 0.10.1 | Windows ターゲットの検査 | なし |
| wit-bindgen 0.46.0 | Wasm の既成アーカイブを `OUT_DIR` にコピー、link | 同梱済みアーカイブ |
| zerocopy 0.8.33 | cfg | コンパイラ版照会 |
| zmij 1.0.13 | cfg | コンパイラ版照会 |
| zstd-safe 7.2.1 | cfg | なし |
| zstd-sys 2.0.12+zstd.1.5.6 | zstd アーカイブ、ヘッダー、bindings、link、metadata | pkg-config または cc、構成により bindgen |
