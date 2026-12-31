# FM-compiler-typed-frontend 検査結果

2027-01-01 JST、`4ccae1f` 上の Step 2.9a 作業差分を TLC 2.19、OpenJDK 17.0.2、Linux x86-64 で検査した。モデルと構成を一時ディレクトリに置き、標準ケースを次のコマンドで実行した。

```sh
java -cp /path/to/tla2tools.jar tlc2.TLC -workers 2 -metadir states-pass TypedFrontendBoundary.tla
```

`CurrentOwnedFact`、`CanonicalCache`、`OneA7Producer` に違反なし。31,988 状態生成、6,610 状態が相異、探索深さ 11、未探索 0。反例は構成の `Fault` を一つずつ変えて `-config` と専用の `-metadir` を指定した。各反例は不変条件違反の終了コード 12 を返した。

| 故障 | 検出した不変条件 | 反例の要点 |
| --- | --- | --- |
| `omit-negative-read` | `CurrentOwnedFact` | 空だった inherent method のスコープをキーから除くと、追加後も以前の trait dispatch が有効になる |
| `publish-stale` | `CurrentOwnedFact` | 解析後に入力が編集されると、再照合を抜いた公開が古い選択を登録する |
| `publish-ra-id` | `CurrentOwnedFact` | 一時 ID を宣言キーに使うと、公開したキーが A6 の所有する宣言と一致しない |
| `owner-per-caller` | `OneA7Producer` | 同じ置換の呼び出しを二つの利用側が要求すると、実体が二重所有される |

このモデルは結果を正しく変換できることを前提に、公開・再利用の条件を検査する。実装では、解決が参照する正負両方の依存を捕捉できる範囲を示し、範囲外の結果は入力閉包を再照合する。実際の型と境界データを観測する縮小例は [Step 2.9a](../../docs/02-research-areas/compiler/step-29a-typed-frontend.md) に記載した。
