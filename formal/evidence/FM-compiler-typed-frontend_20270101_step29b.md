# Step 2.9b の型付き項目公開

Linux x86-64、TLC 2.19、Eclipse Adoptium 21.0.13.1 で `TypedFrontendBoundary.tla` を検査した。入力は Step 2.9b の作業ツリー。作業ディレクトリを tmpfs にし、既存の構成の `Fault` を各ケースの値に置き換えて実行した。

```sh
java -XX:+UseParallelGC -cp /tlc.jar tlc2.TLC -workers 2 \
  -config case.cfg -metadir states TypedFrontendBoundary.tla
```

| ケース | 生成 | 相異 | 深さ | 結果 |
| --- | ---: | ---: | ---: | --- |
| `none` | 81,125 | 15,839 | 11 | 違反 0、未探索 0 |
| `snapshot` | 60,385 | 14,491 | 11 | 違反 0、未探索 0 |
| `omit-snapshot-check` | 180 | 114 | 4 | `CurrentOwnedFact` 違反、終了コード 12 |

`snapshot` は全依存を捕捉できない型付き結果の公開・再生をモデル化する。編集を検出したら保留中の結果を現行入力に使わない。故障ケースでは、結果の捕捉、非公開部分の編集、古い結果の公開を順に行うと違反する。相異状態数の比較には、以前のモデルに加えた捕捉時のスナップショット状態も含まれる。型の妥当性、実際の候補収集、object の一意性は実コードの反例で検証する。
