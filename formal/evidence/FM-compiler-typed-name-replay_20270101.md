# TypedNameReplay の TLC 検査

2027-01-01 JST。基点 `4fdc960`。製品コードの編集前に TLC 2.19 で検査した。

```bash
java -cp "$TLA2TOOLS_JAR" tlc2.TLC \
  -config formal/scenarios/TypedNameReplay.cfg formal/tla/compiler/TypedNameReplay.tla
```

初期5状態、生成・相異10状態、未探索0。現行版の結果と冷間結果が一致し、分類した差分に不要な問い合わせを発行しない。

| `Fault` | 検出した違反 |
| --- | --- |
| `staleLiteral` | 数値編集後に旧本体を返すため `Sound` |
| `staleImpl` | 空だった候補への追加後に旧選択を返すため `Sound` |
| `eagerRoot` | 本体の再型付けに伴い、関係ないルートも解決するため `NoExtraQueries` |

各変異では設定の `Fault` を差し替えた。構文による差分の分類、出典位置の一致、
型幅の検査、Rust 全体の候補捕捉はモデル外であり、実装の反例と計測の対象になる。
