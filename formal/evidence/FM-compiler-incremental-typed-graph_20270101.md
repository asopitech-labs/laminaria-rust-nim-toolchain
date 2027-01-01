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
