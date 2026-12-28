# Issue #96 プラットフォーム検証記録 — 2026-12-29

対象 SHA は `e62c6a8d0771c604fdbf54df43572add8c8443a8`。
作業開始時に `git fetch origin main` を実行し、ローカルの `main` と
`origin/main` が同じ SHA であることを確認した。

## Checkpoint A — hayabusa-dbook のローカル検証

`laminaria-bootstrap` image ID は
`sha256:c3f9ea9945dd289b261696cb466b76a766cae634f189d4bc7f3550324830073d`。
既存 checkout を bind mount した Linux x86_64 コンテナで、非 root の
`laminaria` ユーザーと Nim 2.2.10 を使用した。

```sh
rtk docker run --rm -v "$PWD:/workspace" -w /workspace --entrypoint bash laminaria-bootstrap \
  -c 'git rev-parse HEAD && uname -sm && nim --version && scripts/local-ci.sh'
```

| Step | 結果 |
| --- | --- |
| `cargo fmt --all -- --check` | 成功 |
| `cargo clippy --workspace --all-targets -- -D warnings` | 成功 |
| `cargo test --workspace` | 成功。R1 graph の実行テストも Linux x86_64 で成功 |
| `nim c -r --path:src --nimcache:nimcache tests/test_planning_kernel.nim` | 成功 |
| `nim c -r --path:src --nimcache:nimcache tests/test_incremental_kernel.nim` | 成功 |

再実行のコンテナ終了値は **0**。初回は workspace テスト通過後、
実行中のスクリプトのコメント変更による読み取り位置のずれで終了値 **127**
となり、Nim の単体テストに到達しなかった。対象 SHA のスクリプトを復元して
再実行し、上記の全 step を確認した。

## Checkpoint A — GitHub Actions

[run 52337704030](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/actions/runs/52337704030) は
対象 SHA を 2026-12-29 01:32 JST に `workflow_dispatch` で起動した。
run 全体は 01:37 JST に failure で完了した。

| Job | Conclusion | 失敗 step と内容 |
| --- | --- | --- |
| [rust (ubuntu-latest)](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/actions/runs/52337704030/job/161872709647) | failure | `cargo test` (101)。`g3_peak_memory::tests::e1_considered_candidates_and_obligations_stay_flat_across_scale_at_the_real_fixture` が必要とする `laminaria-g3-e0-or-e1-child` をテストが見つけられず停止。ログが案内する事前ビルドは `cargo build -p laminaria-experiment --bin laminaria-g3-e0-or-e1-child`。後続の Nim 単体テストと fixture 群は未実行 |
| [rust (macos-latest)](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/actions/runs/52337704030/job/161872709715) | cancelled | Ubuntu の matrix 失敗時にキュー中のままキャンセル。runner 名と step が空で、アーキテクチャも未確認 |
| [windows](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/actions/runs/52337704030/job/161872708768) | failure | `cargo test --workspace` (step exit 1)。`laminaria-experiment` の `feedback_pruning_is_supported_by_real_measured_evidence` が `rust_cross_layer_baseline.rs:569` で失敗。後続の clippy、build、CLI smoke は未実行 |
| [docker-bootstrap](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/actions/runs/52337704030/job/161872802354) | success | 失敗 step なし。bootstrap image build とコンテナ内の `doctor` が成功 |
| [nlvm-experiment](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/actions/runs/52337704030/job/161872802404) | success | 失敗 step なし。LLVM 22、直接リンクと境界実験、semantic substrate の cross-check まで実行 |

Ubuntu のテスト実行ファイルは `target/debug/build/laminaria-experiment/<hash>/out`
に置かれた。補助バイナリの探索はそのディレクトリと直上の 2 箇所に限られるため、
事前ビルドに加えて実際の配置と探索先の一致を確認する必要がある。
ローカル checkout では既存の補助バイナリを `target/debug/` に確認した。

Windows の分類は **要修正**。eager 側の `cargo build --workspace` に対して、
少なくとも一つの `unused-pkg-*` の実コンパイルを Cargo telemetry から確認する
assertion が成立しなかった。テストは `fresh == false` の Cargo artifact から
パッケージ名を取り出し、prune 対象と突き合わせる。今回のログには子 Cargo の
生 JSON と終了状態が含まれず、build、telemetry 収集、名前の抽出のどこで
証拠が欠落したかは未特定。対象テストを native Windows で再検証する際は
eager 側の `stdout.log`、`stderr.log`、Run の終了状態を保存する。
保持期限切れの run 34838481944 との原因の同一性も未確認。

[changes job](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/actions/runs/52337704030/job/161872709471) は
`before` のない dispatch で `git log --format= --no-renames --name-status -z -n 1`
にフォールバックし、576 ファイルを変更として列挙した。
`nlvm=true`、`docker_bootstrap=true` で、両 job とも実行された。Docker の実行時間は約 4 分 44 秒、
nlvm は約 1 分だった。

## Checkpoint A — macOS arm64 の R1 graph

`31ef6f2` は macOS arm64 での owned `fixture-bin` のリンク・実行を記録した。
Nim planner が検証した action graph を Rust executor で実行する経路は
後続の `61f2e1f` で統合された。
[R1 の設計記録](../03-work-items/design/issue-50-r1-generic-feedback.md#r1-native-artifact-action-graph) が
未実施としているのは後者の macOS arm64 実行である。

同じ SHA の arm64 runner で `artifact_feedback_joins_cargo_workspace_packages_to_fixture_generic_demand`
が成功すれば、テストの対象条件により graph 経路が実行された証拠になる。
このテストは実 Nim planner、eager/feedback 両方の dispatch と receipt、
生成された実行ファイルの Cargo oracle との照合を含む。今回の macOS job は
キャンセルされ、この証拠は得られなかった。macmini-mami には SSH で到達し、
`uname -m` は `arm64`、既存 checkout は `31ef6f2` だった。
作業場所の制約に従って別ホストの checkout は更新していないため、
対象 SHA の macOS arm64 graph は未検証。補完時は対象 SHA の arm64 環境で
`cargo test -p laminaria-run --test rust_cross_layer_test artifact_feedback_joins_cargo_workspace_packages_to_fixture_generic_demand -- --exact`
を実行し、SHA、`uname -m`、テスト結果を記録する。

## Checkpoint B — 検証契約を適用した事例

対象変更は `61f2e1f` の R1 native artifact action graph 統合。
native リンクを含む planner/executor 経路の変更にあたり、
[停止中の検証契約](../04-guides/platform-verification.md) の実行契機に該当する。
#96 の担当者が、この変更を含む判定対象 `e62c6a8` を固定し、すでに
dispatch 済みの同一 SHA の run を追跡した。上記の lane ごとの結果と
補完が必要な範囲がこの事例の実行記録である。Ubuntu の失敗で macOS の証拠も
失われたため、今後の matrix では `strategy.fail-fast: false` を検討できる。Windows と Ubuntu の失敗、
macOS の未検証が残るため、この SHA の全 platform 確認は保留する。
