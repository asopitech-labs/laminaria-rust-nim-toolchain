# TypedLookupWitness の TLC 検査

2027-01-01 JST。基点 `c8c2578`。第0段の後、実装を変更する前に TLC 2.19 で検査した。

```bash
java -cp "$TLA2TOOLS_JAR" tlc2.TLC \
  -config formal/scenarios/TypedLookupWitness.cfg \
  formal/tla/compiler/TypedLookupWitness.tla
```

96 状態を生成し、相異96状態、未探索0、深さ2。不変条件違反なし。
出力は作り直した場合と一致し、どの依存にも影響しない変更では DB を要求しない。

| `Fault` | 結果 |
| --- | --- |
| `publicAddition` | 配布の公開関数が1つ増えても古い公開面を返し、`Sound` に違反 |
| `secondGlob` | 空だった glob の候補が現れても一意な解決を再利用し、`Sound` に違反 |
| `eager` | 既存の明示ルートに影響しない変更でも DB を作り、`NoUnusedDatabase` に違反 |

設定ファイルの定数だけを差し替えて各変異を検査した。直接関数スコープと
既知の成果物ルートを仮定している。Rust の全探索経路や solver の内部依存は
このモデルの対象外であり、未捕捉の候補には別途保守的な照合を要求する。
