# Step 2.8b ホスト build script を共有グラフに接続する

alopexDB の依存閉包が必要とする生成ソース、cfg、check-cfg、コンパイル時環境を、実際の build.rs から取得する。A6 は生成物を読む。A9 は型、ABI、実装など各項目が消費した情報で再利用を決める。

| Result | Consumes | Must preserve | Evidence | Enables |
| --- | --- | --- | --- | --- |
| ホスト作用を確定する | ロック済みソース、ホストターゲット定義、明示環境、ビルド依存 | A6/A7 → A9 → LLVM → LLD、パッケージの読み取り専用アクセス | 実スクリプトの出力と、照会・隔離の反例 | 生成情報を本番とプローブで同じ経路から渡す |
| 観測済み入力で再利用する | ソース・include の内容と解決先、負のモジュール探索、照会応答、監視入力 | 成功時だけ公開し、同じ内容は共有する | 履歴再ヒット、共有ツリー、到達可能性 GC、TLC | ホスト lowering・LLVM・リンク・実行と生成物の重複を省く |
| 実際の閉包で下流の停止点を得る | 生成情報、実プロジェクトの固定リビジョン、外部候補 142 件 | 元ソースとレジストリの読み取り専用、旧プローブとの候補集合の一致 | 外部 frontend 指標と script 実行・反映数 | 次に実装する lowering 境界を特定する |

## コンパイラ照会、隔離、マクロの境界

Step 2.8a の Serde 個別処理を削除した。build.rs をホスト ELF として実行する。Linux の項目経路は、ターゲットとは別のホスト領域で既存の項目単位の LLVM/LLD 受け渡しを共有する。成功した作用の cfg、check-cfg、env、相対パスと生成ファイルのバイト列を出力アドレスに含める。A6 にはこのツリーを渡し、スナップショットが参照を保持する。下流の項目キーへ生成物ツリー全体のハッシュを混ぜることは避け、実際に使用した型や lowering 結果で再利用する。

`RUSTC` はホスト用の照会先を指す。Rust の `Command::new`、`arg`、`output` が受け付けるのは、その照会先への `--version` / `-V`、`-vV` / `-Vv` / `--version --verbose`、`--print cfg` / `--print=cfg`。所定の `--target` 形式では現在のターゲットとの一致を検証する。応答は、版番号を解析するスクリプト向けの 1.85.0 の互換表記と、A6 と共通のターゲット定義から生成する。照会はホスト ELF 内で完結し、ほかのプログラム・引数への要求は I/O エラーになる。バージョン表記は照会プロトコルの値であり、対応する言語機能は項目の lowering で個別に確かめる。照会応答を含むすべての実行環境を実行キーに含める。 [rustc の版出力](https://github.com/rust-lang/rust/blob/1.96.0/compiler/rustc_driver_impl/src/lib.rs#L823) · [Rust の Command::output](https://github.com/rust-lang/rust/blob/1.96.0/library/std/src/process.rs#L1037) · [rust-analyzer の build script 出力境界](https://github.com/rust-lang/rust-analyzer/blob/master/crates/project-model/src/build_dependencies.rs)

ホスト ELF の起動時に Landlock と seccomp を適用し、入力パッケージと GNU ランタイムの読み取り、一時出力への書き込みを許可する。コンパイル時のモジュールと include の読み取り先も、パッケージおよび依存の公開済み生成ツリーへ制限する。環境は明示した変数と許可した追加変数から構築する。今回の照会と通過した ELF は、`clone`、`fork`、`getrandom`、`uname`、`getpid`、`clock_gettime` の直接 syscall を必要としなかった。これらと TCP/Unix ソケットを拒否する反例を実行した。任意の FFI とネイティブコンパイルは引き続き未対応。link 指示と、現在投影できない `DEP_*` 用の metadata は公開前に診断する。

rustc の matcher は一つの論理トークンを反復区切りとして扱う。rust-analyzer は句読点の並びを結合トークンとしてまとめて比較する。既存の LAMINARIA の stringify と同じトークン結合判定を matcher と転写に使い、`::` を途中まで消費する場合、`: :`、区切り付き `?` を拒否する。既存の構文木とスコープ、展開の出典をそのまま渡せるため、mbe 全体の差し替えは見送った。 [rustc の反復区切り](https://github.com/rust-lang/rust/blob/1.96.0/compiler/rustc_expand/src/mbe/quoted.rs#L367) · [rust-analyzer の matcher](https://github.com/rust-lang/rust-analyzer/blob/master/crates/mbe/src/expander/matcher.rs#L906)

## CAS とワーカー上限

実行前に、受領書が記録したコンパイラ入力の解決先・バイト列、存在しなかったモジュール候補、監視対象と応答を照合する。実行・出力の受領書が一致する場合はホスト lowering より先に戻る。実行は一時ディレクトリで行い、出力の内容を検証してから参照を公開する。同内容のツリーに対する二つのスクリプトのアクションは別々に保持できる。

GC は公開済み項目スナップショットのホストルート、残るビューの現在の参照、それぞれが指す出力から到達できるものを保持する。スナップショットのホスト参照は A9 のキーに加算しない。ホストルートを書いていない旧スナップショットでは、既存のビューをルートにする。GC は script 実行と同じ排他を取る。IR 出力は 34。キャッシュキーに入る IR 版の更新で旧コード生成物から分離する。

LLVM ワーカー上限は論理 CPU 数と ready job 数の小さい方とした。コンテナ CPU 制約を反映でき、A9 の受け渡し量もこの予算で制限される。各 LLVM ジョブのピークメモリを入力から予測できる根拠と、alopexDB 全体で同時実行を削る効果の測定はまだない。固定のメモリ係数を追加すると、小さい項目が多い場合の並列度まで下げるため、この検証フェーズでは変更を見送った。

## 検証結果

Linux x86-64 の `laminaria-bootstrap` イメージ `64562e124a0d` と alopexDB `ff4148c2a906bfa221a1123a209549f22ee32088` を使用した。Step 2.8a の棚卸しはロック上 694 パッケージ、build script 117 本、C/C++/アセンブリのビルド分岐 10 本。Linux の core 実行時閉包には build script 7 本がある。追加のビルド依存を解決した際には `proc-macro2` と `quote` の script も診断した。

`153ea3c` の候補選択コードから作られる外部候補は 24 件だった。Step 2.8a の保存ログの 142 件から [再実行する候補一覧](../../../scripts/research/alopex-probe-external-candidates.txt) を固定し、ロック内の版と照合して使用した。ベースラインと同じ外部ソース欠落 4 件を維持した。

### 読み取り専用プローブ 1 回の実測

| 指標 | Step 2.8a | Step 2.8b のプローブ実行時 |
| --- | ---: | ---: |
| core 検査モジュール / ファイル | 81 / 78 | 81 / 78 |
| core 検査診断 | 0 | 0 |
| 外部 frontend 通過 | 27 / 142 | 27 / 142 |
| 外部 frontend 停止 / 診断 | 104 / 110 | 104 / 110 |
| 外部 resolver / target-boundary 停止 | 8 / 3 | 8 / 3 |
| core 7 本の実行 / 反映 | 0 / 2 | 0 / 0 |
| 外部通過 27 件に属する script 18 本の実行 / 反映 | 0 / 0 | 18 / 2 |

外部の反映 2 本は `icu_normalizer_data` と `icu_properties_data`。生成効果は同一の出力アドレスを共有した。残る 16 本は実行したうえで Windows 用の `rustc-link-search` を診断した。外部 142 件全体の script は 27 本で、残り 9 本は主に実行前の Rust lowering で停止した。この実行で `cc` 等による C/C++/アセンブリのコンパイルや `DEP_*` metadata の公開に達した件数は 0。前段の棚卸しで `DEP_` の表記が見つかった build script は 5 ファイルあり、本レーンでは扱える metadata 辺が必要になる。

プローブ実行時には、`Command::output()` から `ExitStatus` のレイアウトまで辿って登録する処理が欠けていた。そのため Serde 2 本と `crc32fast` がホスト lowering で止まり、core の比較実測は `serde_core` の `OUT_DIR` 不足で停止した。この登録漏れは修正し、`status` を読まない回帰入力で検証した。

### 修正後の実物による局所検証

| core 実行時依存の script | 修正後に確認した出力または停止理由 |
| --- | --- |
| `serde_core 1.0.228` | 実行・反映。元のテンプレートと合う `private.rs`、check-cfg 10 件 |
| `serde 1.0.228` | 実行・反映。元のテンプレートと合う `private.rs`、cfg 1 件、check-cfg 11 件 |
| `crc32fast 1.5.0` | 実行・反映。cfg と check-cfg 各 1 件 |
| `libc 0.2.186` | プローブの最初の停止は `&[&str]` の定数評価 |
| `zerocopy 0.8.33` | プローブの最初の停止は所有コレクションの `for` |
| `snap 1.1.1` | プローブの最初の停止は `Box<dyn std::error::Error>` |
| `thiserror 1.0.69` | プローブの最初の停止は `process::exit` の発散型。スクリプトの Rust コンパイルプローブも未対応 |

3 本の実物を個別の空の CAS に通し、元の build.rs から確認した cfg・check-cfg と生成ファイルを照合した。生成済み `serde_core` だけを lowering する反例では `declare_error_trait!` の `::` の反復を越え、`self::core::f32` の名前解決まで進んだ。修正後の依存閉包と外部 142 件の再計測は未実施。全体ビルドの時間・生成量・保持量は効率検証の段階に残る。

TLC は新しい [HostScriptActions モデル](../../../formal/tla/compiler/HostScriptActions.tla) の 523 生成・194 異なる状態・未探索 0 を確認した。照会の応答をキーから除く反例は `CurrentCacheHit`、参照中の出力を回収する反例は `RootsReachable` に違反した。従来の SharedItemGraph は 766,301 生成・49,368 異なる状態・未探索 0 で通過。既存の 7 反例も検出した。改名 `f01 → renamed1` の再ビルド 3 件と group-only `{app::f00}` を固定した。

Linux コンテナの広い回帰検証では、同一ファイルへの異なる include パスが二重計上される回帰と、深い数値式の lowering でのスタック枯渇を検出した。公開する include ファイル一覧は正規化済みパスに戻し、キャッシュでは参照先の照合を引き続き行う。メソッド呼び出しと値位置の return の処理は別の関数に移し、式の再帰フレームを小さくした。修正後に LLVM backend 統合テスト 95 件と Nim 2.2.10 の計画・増分カーネル 43 件を確認した。コミットフックでは Step 2.5 の LLVM backend 回帰 19 件、Step 2.8 関連 7 件、結合トークン、旧 IR 版の無効化、共有インスタンスを指定した。
