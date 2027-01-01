# TLC による型付き再利用キーの検査

2027-01-01 JST、`a2ae0d5` 上の再レビュー修正ツリーで実行した。Linux x86-64、OpenJDK 17.0.2、tla2tools 1.7.4（TLC 2.19、rev `5a47802`）。既存の入力差分モデルと、新しい選択・要求モデルをそれぞれ TLC で探索した。

```sh
java -XX:+UseParallelGC -cp "$TLA2TOOLS" tlc2.TLC -workers 2 \
  -metadir "$TLC_RUN_DIR" -config formal/scenarios/TypedSelectionKeys.cfg \
  formal/tla/compiler/TypedSelectionKeys.tla
```

変異ごとに `Fault` を設定したシナリオのコピーと、個別の作業ディレクトリを使った。

| シナリオ | 結果 |
| --- | --- |
| `none` | 生成 106,498、相異 13,112、未探索 0。3不変条件に違反なし |
| `type-head` | `UniqueItemKey` 違反。具象化の引数が同じでも二つの部分特殊化のヘッダーが衝突する |
| `slot` | `UniqueItemKey` 違反。ヘッダーからパラメータ位置を落とすと同じ形に潰れる |
| `owner` | `UniqueItemKey` 違反。異なる所有元の本体が同じキーを持つ |
| `substitution` | `UniqueItemKey` 違反。同じテンプレートへの二つの具象化が衝突する |
| `entry` | `MatchesClean` 違反。無編集で入口を切り替えた要求が旧選択を返す |
| `scope` | `RetainsOutputs` 違反。他の閉包の同名成果物が保持枠を上書きする |

`IncrementalTypedGraph` も同じ手順で確認した。基準は生成 50,300、相異 25,740、未探索 0。7変異をすべて検出した。`name`、`impl`、`dispatch-symbol`、`raw-header` は `Sound`、`glob` は `NegativeReads`、`eager` と `no-cutoff` は `Minimal` に違反した。

モデルは有限の impl ヘッダー、具象化、編集、成果物の要求順序を対象とする。Rust の解決器、LLVM、永続化の実装は縮小反例と増分／冷間の比較で確認する。
