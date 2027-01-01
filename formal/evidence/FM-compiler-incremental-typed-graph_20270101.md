# IncrementalTypedGraph の TLC 検査

2027-01-01 JST。基点は `aff1c7d`。実装前に TLC 2.19 で検査した。

```bash
java -cp "$TLA2TOOLS_JAR" tlc2.TLC \
  -config formal/scenarios/IncrementalTypedGraph.cfg \
  formal/tla/compiler/IncrementalTypedGraph.tla
```

1,149 状態を生成し、相異627状態、深さ6、未探索0。不変条件違反なし。
結果は全作り直しと一致する。再解析は変更を読んだ項目か、変わった
インターフェースを持つ項目の利用側でのみ起きる。名前が空だった場合、
glob の入り口が空だった場合、実装がなかった場合の変化も検知する。

| `Fault` の設定 | 反例 |
| --- | --- |
| `name` | 空の名前に宣言が増えると lookup の再解析が欠け、`Sound` 違反 |
| `glob` | glob の入り口が変わっても lookup が dirty にならず、`NegativeReads` 違反 |
| `impl` | impl が増えて dispatch が古いままになり、`Sound` 違反 |
| `eager` | 無関係なノードも再解析し、`Minimal` 違反 |
| `no-cutoff` | 葉のインターフェースが変わらないのに caller を再解析し、`Minimal` 違反 |

変異は設定ファイルの `Fault` を一つずつ差し替えて同じコマンドで実行した。
このモデルでは必要な読み取り集合を独立した関数で宣言する。Rust の展開、
名前解決、solver が内部で行う読み取りの完全性は実装の検証対象である。

## 独立レビュー後の再検査

基点は `fd855ee`。修正設計を反映した作業ツリーで、Linux x86-64 の
`laminaria-bootstrap`（`64562e124a0d`）、OpenJDK 17.0.2、TLC 2.19
（`5a47802`）を使用した。上記のコマンドに `-workers 2`
と一時ディレクトリを指す `-metadir` を加えた。

| 設定 | 結果 |
| --- | --- |
| `none` | 50,300生成、相異25,740、未探索0、深さ6。3不変条件に違反なし |
| `dispatch-symbol` | `Sound` 違反。impl 側の上書きを選び直しても、既定本体と同じ記号を使うと旧本体が残る |
| `raw-header` | `Sound` 違反。生識別子でヘッダーの依存を落とすと旧結果のままになる |
| `name`、`impl` | それぞれ `Sound` 違反 |
| `glob` | `NegativeReads` 違反 |
| `eager`、`no-cutoff` | それぞれ `Minimal` 違反 |

基準モデルの終了コードは0、全7変異は12。モデルは選択経路と本体の
出典の違い、および字句差分と読み取りの一致を検査する。受理できる
Rust の組み合わせと生成した実行ファイルは評価テストで照合する。
