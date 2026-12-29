# Issue #3 — 制御編集後の共通 IR と再ビルド

**判定は再定式化。** この実験で確認できたのは、依存のない小さな閉じた `i32` fixture で、制御編集に応じて共通 IR と検証結果を保持・再生成できること。実行して照合したのは終了値に限る。Cargo は通常の `main` と関数をコンパイル・リンクし、デバッグ情報を含む約 4.5 MB の実行ファイルを生成する。LAMINARIA は入口をビルド時に評価し、`generate_elf_x86_64_exit_object` で評価済みの値を返して終了する freestanding ELF を生成する。対象関数の実行時コードは出力しない。成果物の契約が異なるため、時間・容量の差から LAMINARIA の性能上の優位は判定できない。

## CP0 — 既存資産と比較対象を確定

`a15fc54` と #25/#27 は Rust/Nim の宣言済み subset を provenance 付きの `Program` に下ろし、#8 の Nim planner と Rust executor に受け渡す。#36 は依存追加と完了通知の増分 IPC を実装済み。#7/#12 の `reuse.rs` には内容で再利用を判定する基礎がある。#6 コメント4は引数名を除外したシグネチャと本体の分離を実証済み。ここではその分離を既存の IR が表せる関数名・引数幅の並び・返却幅に適用する。

#14/#51/#52/#54/#59/#60/#62/#64/#66/#71/#83 の時間・容量データは既存の workload の評価に使う。#94 は「現行 Cargo が実際に行う処理」を測定対象にする先例であり、固定 workload の重複単相化は編集後に Cargo が再利用していた。未統合の `da2856b` は macOS arm64 で共通 IR から通常の呼び出しを含む native コードを生成した実験。今回の Linux 経路は閉じた式をビルド時に評価するため、その数値とは直接比較できない。`434b7af` の増減理由は単相化キー集合向けで、今回の関数検証結果の保持には不要。既存の計測は再実施していない。 [#3](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/3) · [#6](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/6) · [#94 の証拠](issue-94-cargo-feedback-evidence.md)

既存の `incremental-semantic-edit` は複数クレートにまたがり、集約側に共通 IR が扱えない機能を含む。今回は `llvm-rediscovery-semantic-workload` と `laminaria-semantic-substrate-prototype` で扱った範囲に合わせ、呼び出し元と演算関数を含む依存なしの fixture を使う。Cargo は通常の `main` から結果を終了値に渡す。LAMINARIA は要求時に宣言した引数なしの `result` を入口とし、その結果の下位8ビットを終了値とする。標準ライブラリ全体や任意の `main` を再現する実験ではない。 [fixture](../../../fixtures/incremental-owned-ir/src/main.rs)

## CP1 — 実装と正しさの判定

1. 同じ resident builder に固定のソースパス・言語・関数集合・入口・出力先を与える。`reuse.rs` の SHA-256 による内容 ID が一致し、前回の実行ファイルがあれば、前回成功した IR、検証結果、評価済み終了値、実行ファイルを使う。
2. 内容が変われば #27 の source chain から #36 の Nim planner session を開始する。Rust executor が planner の ready を受けて source→IR→検証→評価を実行し、各完了を planner に返す。初期応答で blocked だった action も完了通知後に解決する。変更世代ごとに session を開始し、Rust 側の前回成功した IR と検証済み状態をプロセス内に持つ。
3. 検証の再利用キーは参照可能なシグネチャ集合と、対象関数の provenance 付き本体。型付きの比較で無効化を決め、シグネチャと本体の別々のハッシュを観測用に出す。全シグネチャが同一なら本体が変わった関数だけを明示的な `ValidateIr` で再検証する。シグネチャの変化では保守的に全関数を再検証する。両 frontend の lower には既存の全体検証が含まれるため、編集後は frontend の解析と検証も実行される。
4. 所有する評価器が入口を評価し、所有する ELF emitter が Linux x86_64 の終了処理を出力する。GNU `ld` がその object をリンクする。本体変更とシグネチャ変更では評価とリンクも再実行する。LAMINARIA 側の PATH は `ld` 一つに絞り、Nim planner はビルド済みバイナリを指定した。

| 編集 | 保持した IR／検証結果 | 再生成したもの | 終了値 |
| --- | --- | --- | --- |
| no-op | 前回成功した `Program`、各関数の検証、評価済み終了値と ELF | なし。内容 ID 一致 | 21 |
| touch | no-op と同じ。mtime のみ変化 | なし。内容 ID 一致 | 21 |
| 本体 | 2 関数のシグネチャ、呼び出し元の provenance 付き本体の identity と明示検証結果 | source から `Program` 全体を lower。`compute` の明示検証、入口の評価、object、ELF を更新 | 22 |
| シグネチャ | 入口のシグネチャ | `compute` の引数を追加し、呼び出しを更新。IR、両関数の明示検証、評価、object、ELF を更新 | 23 |

Rust は Cargo と LAMINARIA の全試行で生成ファイルを実行した。Nim は同じ4遷移を別に確認し、終了値と実行集合を一致させた。呼び出し元を更新せず引数を増やす負例では arity を理由に拒否し、ELF を生成しなかった。 [collector](issue-3-incremental-ir-evidence/collect.py) · [raw samples](issue-3-incremental-ir-evidence/raw.json)

## CP2 — 終了値を揃えた二つのビルド経路の計測

hayabusa-dbook、Linux x86_64、`environment_class=container`。イメージは `laminaria-bootstrap` の `sha256:c3f9ea9945dd289b261696cb466b76a766cae634f189d4bc7f3550324830073d`。Cargo/rustc 1.98.1、LLVM 22.1.8、Nim 2.2.10、GNU ld 2.40。OS ページキャッシュは制御していない。対象は同じソース・終了値・target・依存なしの既定 feature。Cargo は dev profile の通常の増分ビルド。LAMINARIA の生成物は freestanding ELF で、Cargo のデバッグ情報や標準 runtime を含まない。

計測区間は、Cargo 側では Cargo + rustc + LLVM + linker による end-to-end の `cargo build`、LAMINARIA 側ではビルド要求から source lowering・検証・ビルド時評価・ELF 出力とリンクを経て応答するまでのパイプライン全体。依存のない fixture のため、実ワークスペースの依存解決や build script を含む負荷は扱っていない。増分 touch の 0.16 ms 対 88.50 ms、書き込み 0 B 対 4,653,056 B は、この二つの経路での観測値であり、成果物を揃えた高速化や実プロジェクトでの効果の証拠には使えない。

各行は8組。組の中で Cargo と LAMINARIA の先後を交互にした。各ルートは独立した出力先を用い、clean は空状態、incremental は編集前の出力を確認してから同じ編集を適用した。LAMINARIA の clean は resident builder の起動を含む。incremental は起動済みの builder に要求して結果を受け取るまで。Cargo は通常どおり毎回起動する。ソース編集・種ビルド・生成ファイルの実行・出力先の調査は測定区間外。両ルートともビルドツール本体のインストールやコンパイルは区間外。

先に別系列で普通の Cargo を反復し、`-v` の rustc 起動を独立に監査した。通常の増分 no-op では rustc の省略余地は 0。touch、本体、シグネチャ変更では同じクレートの rustc が起動し、通常の paired 系列でも Cargo の `compiler-artifact.fresh` が各試行で確認できる。rustc が再起動する場合の粗い上限は、起動・リンクを含む Cargo の経過時間をすべて削減できると仮定したもの。この上限で大きな差を排除できるかを先に確認し、個別の呼び出し元検証の節約量は別途、明示的な `ValidateIr` 全体の時間で制約した。

中央値 / 最小 / 最大。差は各組の Cargo − LAMINARIA を集計した。

| モード | 編集 | Cargo wall ms | LAMINARIA wall ms | 組ごとの差 ms | Cargo 書込 B | LAMINARIA 書込 B | Cargo 保持 B | LAMINARIA 保持 B |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| clean | noop | 131.92 / 112.80 / 139.49 | 6.65 / 5.63 / 8.77 | 125.64 / 106.99 / 133.11 | 4,677,632 / 4,677,632 / 4,677,632 | 12,288 / 12,288 / 12,288 | 4,624,539 / 4,624,539 / 4,624,539 | 4,616 / 4,616 / 4,616 |
| clean | touch | 122.84 / 116.53 / 164.22 | 6.29 / 5.29 / 7.11 | 116.53 / 110.03 / 157.66 | 4,677,632 / 4,677,632 / 4,677,632 | 12,288 / 12,288 / 12,288 | 4,624,539 / 4,624,539 / 4,624,539 | 4,616 / 4,616 / 4,616 |
| clean | body | 133.40 / 118.99 / 155.61 | 6.75 / 5.49 / 11.16 | 126.53 / 112.95 / 144.45 | 4,677,632 / 4,677,632 / 4,677,632 | 12,288 / 12,288 / 12,288 | 4,624,539 / 4,624,539 / 4,624,539 | 4,616 / 4,616 / 4,616 |
| clean | signature | 148.57 / 130.53 / 165.46 | 7.40 / 5.82 / 19.64 | 134.81 / 124.31 / 159.63 | 4,677,632 / 4,677,632 / 4,677,632 | 12,288 / 12,288 / 12,288 | 4,624,774 / 4,624,774 / 4,624,774 | 4,616 / 4,616 / 4,616 |
| incremental | noop | 22.96 / 20.19 / 30.48 | 0.16 / 0.13 / 0.28 | 22.78 / 20.03 / 30.35 | 0 / 0 / 0 | 0 / 0 / 0 | 4,624,539 / 4,624,539 / 4,624,539 | 4,616 / 4,616 / 4,616 |
| incremental | touch | 88.50 / 80.44 / 117.35 | 0.16 / 0.14 / 0.26 | 88.29 / 80.26 / 117.20 | 4,653,056 / 4,653,056 / 4,653,056 | 0 / 0 / 0 | 4,728,649 / 4,728,649 / 4,728,649 | 4,616 / 4,616 / 4,616 |
| incremental | body | 93.28 / 81.48 / 126.62 | 7.19 / 5.94 / 9.09 | 85.65 / 74.57 / 118.02 | 4,665,344 / 4,665,344 / 4,665,344 | 12,288 / 12,288 / 12,288 | 4,734,287 / 4,734,287 / 4,734,287 | 4,616 / 4,616 / 4,616 |
| incremental | signature | 99.17 / 86.98 / 125.79 | 5.73 / 4.93 / 10.47 | 92.40 / 81.90 / 115.32 | 4,665,344 / 4,665,344 / 4,665,344 | 12,288 / 12,288 / 12,288 | 4,734,522 / 4,734,522 / 4,734,522 | 4,616 / 4,616 / 4,616 |

予備系列における touch の Cargo 増分ビルドの最大値は 112.60 ms。no-op の最速値を維持するモデルで、touch が発生させた全追加処理を取り除く楽観的な余地は 93.55 ms だった。個別の最適化の効果はこの予算からは特定できない。本体変更の明示検証については、clean 側で `ValidateIr` の全処理を省いても、同じ workload のサンプル上限は 10.16 µs（中央値 4.76 µs）。LAMINARIA の本体変更後の増分 wall は隣接試行間の絶対差の中央値が 971 µs で、呼び出し元の明示検証だけを省く効果はこの分解能では判定できない。

本体変更後の増分で、CPU 時間は Cargo 106.15 / 94.24 / 151.53 ms、LAMINARIA 6.19 / 5.40 / 8.29 ms。peak RSS は同順で 92.08 / 91.41 / 93.72 MiB と 4.34 / 4.27 / 4.37 MiB。LAMINARIA プロセスは応答後も 4.34 / 4.27 / 4.37 MiB を保持し、Cargo は終了する。RSS のピークは個々のプロセスの最大値であり、同時に動くプロセス群の合算値ではない。incremental の LAMINARIA のピークには seed の起動も含む。他の編集の CPU と RSS、実行ファイル単体の容量は raw から再集計できる。

書込は Linux `/proc/PID/io` の `write_bytes` の増分。待ち合わせ済みの子プロセスを含むストレージ層への書込計上で、デバイスへの永続化を同期して測った値ではない。`cancelled_write_bytes` と `wchar` も raw に記録した。保持は出力先の全通常ファイルの論理サイズを inode 単位で集計し、ハードリンクを重複計上しない。割り当て済みブロックの集計も raw にある。Cargo 側は executable、incremental cache、fingerprint、中間成果物を含み、LAMINARIA 側は ELF を含む。一時 object はリンクの後に削除し、書込の計上に残す。LAMINARIA の IR は resident builder のメモリにあり、ディスク保持量に入らない。

## CP3 — どの fact を保持するか

- 保持できた fact は、関数の宣言と呼び出しを照合するシグネチャ、位置参照で表す引数、provenance 付き本体、及び前回の検証結果。呼び出し元を再検証する条件から、呼び出し先の本体の内容を外せた。編集後の実行結果は入口を再評価して反映する。
- 最終 ELF には評価済みの終了値が入り、呼び出し列と source span は評価・検証時だけ参照する。resident builder が終了すると IR と検証結果も失われる。コンパイラをまたぐ永続キーとして今回の診断用ハッシュを使う契約はない。
- no-op と内容同一の touch では IR・検証結果・ELF を保持した。本体変更時は呼び出し元の明示検証結果を保持し、シグネチャ変更時は両関数を再検証した。この採否は fixture の機能面に限る。実プロジェクトで同等の成果物を作る際に省ける工程や容量は未判定。

## CP4 — Alopex への適用境界

#6 コメント2で使った `alopex-core` → `alopex-sql` に対し、参照チェックアウト `06cd95941857ea44e657de57289bcff41a3645e2` の `crates/alopex-core/src/row_key_range.rs` から `new` を要求した。Nim planner を経た Rust lowering が `unsupported shape: requested function 'new' is not declared in this file` を返し、実行ファイルは生成されなかった。`RowKeyRange::new` は `impl` の関連関数で、`Option<u64>` と `Result<Self, RowKeyRangeError>` を扱う。今回の入口は単一ファイルのトップレベル関数と固定幅 `i32` のみを扱い、公開メタデータを下流クレートに供給できない。

### 次の観測候補 — AlopexDB の実ビルド全体

#6 コメント2の `alopex-core::RowKeyRange::new` の等価な本体編集を起点にする。当時は `alopex-core` と下流の `alopex-sql` が再コンパイルされ、増分ビルドに 5.03 秒を要した。#14/#59 の LLVM・リンク・外部依存を含むクリティカルパスの観測と、#54/#62/#71/#83 のメタデータ・実行ファイル・中間成果物・キャッシュの容量記録を使い、候補が変え得る工程を絞る。既存系列は履歴証拠として引き継ぎ、新しい候補と同じ revision・構成で比較するために必要な対照だけを取る。 [#6](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/6) · [#14](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/14) · [#59](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/59)

現行 frontend の拒否は、共通 IR 経路だけではこの編集を含む実ワークスペースの互換成果物を供給できないことを示す。未統合の `product-persistent-ir` と既存の owned native 経路は、対応範囲内のコード生成・保持・リンクの資産として評価する。`issue67-real-artifact-comparison` の変更クレートと下流を rustc で再ビルドする試作は、既存 Cargo/rustc/LLVM に依存解決・解析・生成を明示的に委譲しながら、再実行範囲や中間成果物の扱いを変更する候補にできる。各候補について、実際に担当した工程と委譲先を記録し、AlopexDB の依存閉包・公開インターフェース・実行時挙動・対象プロファイルの成果物契約を満たせるかを先に確かめる。方式の選択はその観測に従う。

比較は同じ AlopexDB ワークロードの clean と同じ本体編集後の通常の増分を対象にする。開始から成果物完成までの wall time と、依存解決・build script・rustc frontend・codegen/LLVM・リンクの実行範囲を記録する。ディスクは `target/` 全体と候補が別の場所に生成するファイルを含め、中間成果物・キャッシュ・最終成果物の書き込み量と保持量を数える。この境界で同等性と効果を確認できた候補を評価する。

## 再現

標準 PATH でコンテナを起動する。

```sh
docker run --rm -v "$PWD:/workspace" --entrypoint bash laminaria-bootstrap -c '
  cargo build --release -p laminaria-run --example incremental_ir &&
  mkdir -p nim-planner/bin &&
  nim c -d:release --path:nim-planner/src --nimcache:nim-planner/nimcache \
    --out:nim-planner/bin/laminaria-incremental-planner nim-planner/src/laminaria_incremental_planner.nim
'
docker run --rm -v "$PWD:/workspace:ro" --entrypoint python3 laminaria-bootstrap \
  docs/03-work-items/design/issue-3-incremental-ir-evidence/collect.py > /tmp/issue-3-raw.json
python3 docs/03-work-items/design/issue-3-incremental-ir-evidence/collect.py \
  --summarize /tmp/issue-3-raw.json
```

検証はコンテナで `scripts/local-ci.sh` を実行する。OS・ハードウェア固有の性能値はこの比較の対象外。
