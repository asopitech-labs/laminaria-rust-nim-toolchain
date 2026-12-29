# alopexDB CP1 検証記録

対象は Linux x86_64 の `/home/roomtv/works/alopex-db/alopex`、リビジョン `ff4148c2a906bfa221a1123a209549f22ee32088`。同じリビジョンを `git archive` で展開し、その中で標準ビルドと本体編集を実施した。元のチェックアウトは読み取り専用で参照した。

## 標準ビルド

`laminaria-bootstrap` の rustc 1.98.1（LLVM 22.1.8）で `cargo build --locked -p alopex-core -p alopex-sql -p alopex-cli -vv` を実行した。初回は `alopex-sql/build.rs` が vendored マニフェストに `static_library` がないため終了コード 101 で失敗した。プロジェクト指定の Nim コンテナと Nimble タスクから契約 0.25.0 の共有・静的ライブラリを作り、`NIM_SQL_PARSER_LIB_DIR` と `ALOPEX_NIM_PARSER_ALLOW_LOCAL_BUILD=1` で指定した。空のターゲットで clean ビルドを再実行し、CLI の `SELECT 1 AS cp1` が値 `1` を返すことを確認した。

増分では `RowKeyRange::new` 内の `if lower >= upper {` を `if upper <= lower {` に変更した。増分実行は取得済みレジストリを再利用し、`--offline` を付けた。時間は Bash の `time` による経過時間。clean には依存取得が含まれ、両計測中に LAMINARIA のローカル CI が同じホストで稼働していた。各条件一回の参考値とする。

| 項目 | clean | 本体編集後の増分 |
|---|---:|---:|
| 経過時間（秒） | 257.326 | 43.725 |
| `deps/`（`.rmeta` 除く） | 1,489,752,064 | 1,489,768,448 |
| `deps/*.rmeta` | 234,467,328 | 234,467,328 |
| `incremental/` | 1,102,954,496 | 1,656,705,024 |
| `build/` | 251,113,472 | 251,113,472 |
| 最終 CLI バイナリ | 519,290,880 | 519,286,784 |
| その他 | 438,939,648 | 438,943,744 |
| 合計 | 4,036,517,888 | 4,590,284,800 |

容量は `st_blocks × 512` の実割当バイト数。ディレクトリを含み、ハードリンクは同一デバイス・inode で一度だけ計上した。最終 CLI バイナリと `deps/` のハードリンクが同一 inode の場合は最終バイナリに計上した。増分の Cargo ログで `alopex_core`、`alopex_sql`、`alopex_cli` ライブラリ、`alopex` バイナリそれぞれの rustc 起動を 1 件確認した。

## LLVM 受け渡しと下流の再利用

同じ実クレートの Cargo が記録した rustc 呼び出しを再実行した。診断用に出力先を分け、`-C incremental` を外し、出力を `--emit=metadata,llvm-bc` に変更した。生成物は `.rmeta` と `.bc` が各 1 個、`.rlib` が 0 個だった。この出力契約で下流をビルドするには、Rust メタデータと LLVM から生成したネイティブ入力を最終リンクまで運ぶ経路が必要になる。

編集後の `alopex-core` をコンパイルし、clean で生成した `alopex-sql`・`alopex-embedded` とともに CLI の rustc に渡した。rustc は両方の既存クレートを `E0463` で拒否した。別の確認では同一の `--emit=metadata` 呼び出しを編集前後に実行し、`rustc -Zls=root` で crate hash と stable crate ID を読み取った。stable crate ID は一致し、crate hash は `7b779cb2da6f59a9f2902579924d10b3` から `7466dd8f666cce78d06036936e2f93f7` に変化した。メタデータ読込を伴う再利用には、依存先から観測できる A6 入力の同一性を保証し、実装本体を独立した A12 入力として扱う境界が必要になる。

CP1 は未達。共有グラフによる LLVM 実行、署名／本体の安全な分類、下流 A6/A10 のゼロ実行、A12 単独の再リンク、CAS と改善率は未実証。統合元 `434b7af` の `InstantiationKey`、`A6InvalidationReason`、`A9InvalidationReason` と連携モジュールを取り込んだ。統合元に `DirtyReason::BodyOnly` の定義はなく、実行時の判定は未実装。

## テストと後片付け

alopexDB の `row_key_range` 4 件と `nim_bridge_test` 38 件が通過した。LAMINARIA の `scripts/local-ci.sh` は一時ターゲットのパスに起因する2回の失敗後、既定のターゲット配置で完走し、fmt、Clippy、Rust ワークスペーステスト、Nim planner テストを通過した。CP1 未達のため変更は作業ツリーに残した。

元の alopexDB チェックアウトの `git status --porcelain=v1` は作業前後とも既存の `.github/copilot-instructions.md` のみ。測定用のソースコピー、ターゲット、パーサー出力、診断出力は `/tmp/laminaria-cp1.A0z8BXFS` に集約し、削除対象の一覧を JSON に記録した。

計測値、診断抜粋、検証結果は [JSON](alopexdb-cp1-evidence.json) に記載した。
