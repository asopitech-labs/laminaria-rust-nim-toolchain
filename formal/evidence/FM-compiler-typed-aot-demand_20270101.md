# TypedAotDemand の TLC 検査

2027-01-01 JST。基点は `8be452d`。JIT 調査を反映した AOT 設計を、製品コードを変更する前に TLC 2.19 で検査した。

```bash
java -cp "$TLA2TOOLS_JAR" tlc2.TLC \
  -config formal/scenarios/TypedAotDemand.cfg formal/tla/compiler/TypedAotDemand.tla
```

初期224状態、相異448状態、未探索0。各要求は指定品質の現行本体をリンクする。
変更の影響を受けない要求外の A6 ルートは保持し、LLVM 入力は要求されたキャッシュミスの項目に限る。

| `Fault` | 反例 |
| --- | --- |
| `aliasProfiles` | 別品質の object を返し、`SoundLink` に違反 |
| `carryDirty` | 変更された本体を含む要求外ルートを現行扱いし、`SoundRetention` に違反 |
| `dropClean` | 有効な要求外ルートを捨て、`KeepClean` に違反 |
| `repeat` | bin とテストが共有する同じ本体を2回処理し、`MinimalCompilation` に違反 |
| `eager` | 要求外の LLVM 入力を発生させ、`MinimalCompilation` に違反 |

設定の定数を各変異に差し替えた。2品質、3成果物、2種類の編集を抽象化したモデルであり、
Rust solver の依存捕捉、生成コードの実行、ELF の内容同値性は検査範囲に含まない。
