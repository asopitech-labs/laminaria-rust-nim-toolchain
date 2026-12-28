# 自動 CI 停止中のプラットフォーム検証

2026-09-15 のオーナー判断により、研究期間中の GitHub Actions CI は
手動実行を使う。通常の変更では、担当者が push 前に
[`scripts/local-ci.sh`](../../scripts/local-ci.sh) と Git hooks でローカル検証する。

## full matrix を実行する契機と担当

- マイルストーンの判定前と、対応プラットフォームについて新しい確認結果を公表する前に実行する。
- native コード生成・リンク、planner/executor の実行経路、プロセス起動・追跡、
  ツールチェーン・ブートストラップ、CI の検証範囲を変えたときに実行する。
  同じ検証対象に向けた変更はまとめ、判定対象のコミットを一つ固定する。
- 変更担当者が対象 SHA を記録し、既存 run の SHA と実行範囲を照合する。
  該当する run がなければ [CI](../../.github/workflows/ci.yml) を
  `gh workflow run ci.yml --ref main` で手動実行する。run の `headSha` と
  判定対象 SHA の一致を確認し、SHA、run URL、各 job の conclusion と
  失敗 step を対象 issue に記録する。
  マイルストーン担当者がその記録を判定に使う。

## 確認範囲と判定

| 対象 | 証拠 |
| --- | --- |
| Linux | `rust (ubuntu-latest)` の結果 |
| macOS | `rust (macos-latest)` の結果とログ上のアーキテクチャ。R1 の確認には arm64 上での planner/executor graph テストの結果も必要 |
| native Windows | `windows` のテスト、lint、build、CLI smoke の結果。WSL/WSLC は Linux 側の証拠として記録する |
| Docker bootstrap、nlvm | `docker-bootstrap` と `nlvm-experiment` の実行結果 |

Docker と nlvm の job は `changes` のパス判定で条件付き実行される。
skip 時は該当フィルタの結果と比較範囲を確認し、未実行と記録する。
必要な lane が skip されたら、同じ SHA を使い、Docker は job と同じ
image build と `doctor`、nlvm は Linux で job の asset 解決から fixture
検証までを補完実行する。GitHub 上で全 lane を明示実行できるようにする
場合は、手動 dispatch の入力で両フィルタを上書きできる設計を検討する。

結果は対象 SHA ごとに記録する。失敗時は失敗 step、具体的な原因、到達しなかった
確認を残し、修正済み・要修正・対応範囲外を明示する。修正済みの判定には修正後の
SHA と再検証結果を要する。対応範囲の判断はオーナーが行う。失敗、skip、環境不足の
ある platform は未確認項目を明示し、その項目に依存する対応判定を保留する。
同じ matrix 内の失敗で別の platform がキャンセルされた場合も、対象 SHA の
証拠を補完するまで未確認とする。

## 自動 CI の再開条件

研究フェーズの終了、あるいは手動契約では必要なプラットフォームの証拠を
継続して集められない事例を機に、オーナーが再開を判断する。直近の matrix
結果と所要時間を使い、対象ブランチ、発火条件、必須 lane、実行頻度、
許容待ち時間を決定してからトリガーを変更する。
