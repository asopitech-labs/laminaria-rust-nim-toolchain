# TypedNativeDemand の設計検査

2027-01-01 JST。基点 `c5df707` の作業ツリーで、製品コードを変更する前に
TLC 2.19 で検査した。

```bash
java -cp "$TLA2TOOLS_JAR" tlc2.TLC \
  -config formal/scenarios/TypedNativeDemand.cfg formal/tla/compiler/TypedNativeDemand.tla
```

448初期状態、生成・相異1,344状態、未探索0。再検証した呼び出し前提から必要な
object を選び、不要な object の生成と成果物をまたぐ重複生成を避けられることを
確認した。公開はモデルの終端なので、TLC の deadlock 検査は無効にした。

| `Fault` | 検出した違反 |
| --- | --- |
| `stale` | 副作用がある版に変わっても前版の証明を再利用するため `SoundLink` |
| `ignoreDivergence` | 戻らない関数を不要として除外するため `SoundLink` |
| `omitArchive` | 配布要求の公開ルートを除外するため `SoundLink` |
| `excessLink` | 不要な object をリンク入力に残すため `MinimalLink` |
| `eager` | リンクに必要のない object まで生成するため `SingleProducer` |
| `repeat` | 同じ object を要求数だけ生成するため `SingleProducer` |

変異は設定の `Fault` を差し替え、TLC の不変条件違反の終了コード12を確認した。
LLVM の属性推論の正しさと実際の費用、ELF の参照抽出、既存の公開済み成果物の
保持はモデル外。とくに調査で確認した object の削減は、このモデルの成立だけ
では実測できない。

実装後の再実行でも生成・相異1,344状態、未探索0だった。ELF 参照と副作用のある
呼び出しについては製品経路のテスト、生成される object とリンク入力については
32成果物の比較で検証した。
