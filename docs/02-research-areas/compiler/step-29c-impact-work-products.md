# Step 2.9c の object とテスト選択

第31ターンの `382de32` では、旧採点器の補完を外して公開の `predict_impact` を182ケースで照合した。`6ad62ed` の「取りこぼし0件」は旧版・冷間版の識別子から採点時に補完した値で、公開問い合わせの再現率の根拠にならなかった。以下の観測は補完を外した第31ターンの保存ログを再集計したもの。別途提示された178ケースと分母が異なるため、前後の比較には同一の182ケースを使う。

| 例 | 過剰予測からの抜粋 | 予測に入った経路 |
| --- | --- | --- |
| `shared-region/body/3` | object `entry::shared6`、`entry::shared12` | 戻り値の定数を変えた `shared3` から旧呼び出し先へ下り、共有生成元候補を144件選んだ。ABI を読む側まで追加する。 |
| `shared-region/body/7` | object `entry::shared14`、`entry::shared28` | `shared7` の定数変更をきっかけに共有生成元を63件選んだ。実際に object が変わった項目は `shared7`。 |
| `shared-region/terminal-body/255` | object `entry::shared100`、`entry::shared101` | 外部呼び出しの引数を変えた末端とその読者 `entry::shared127` を選び、読者が属する旧 object の全項目へ拡張した。 |
| `shared-region/call-edge/63` | object `entry::shared10`、`entry::shared100` | 呼び出し先を変更したため、分割変更の可能性を成果物の旧到達集合全体へ広げた。この経路に由来する過剰は388件。 |
| `matrix/visibility/local/cfg` | A9 `entry::neighbor::unaffected`、成果物 `sibling` | 所有元の設定差から名前の観測単位を越えて関数を種にした。 |
| `matrix/macro/local/cfg` | A9 `entry::neighbor::unaffected`、成果物 `sibling` | 展開結果を読む関数と、展開に関係しない直接定義が同じ所有元から選ばれた。 |
| `matrix/use/local/cfg` | A9 `entry::selected::a::read`、成果物 `sibling` | import の読者に加えて読み取りが異なる関数も所有元単位で選ばれた。 |
| `matrix/glob/dependency/cfg` | A9 `dep::invoke`、成果物 `sibling` | glob が変わると依存元まで所有元単位で広がった。 |

固定版 rustc の `place_mono_items` と `compute_codegen_unit_name` は宣言元モジュールと変動性から CGU を割り当てる。`determine_cgu_reuse` は前回の work product が存在し、当該 CGU の依存ノードが green の場合に再利用する。LAMINARIA は既存の共有 A6/A7 の object 分割を受領書とし、割り当てを決める入力が変わらないと証明できる編集で、変更した項目が属する単位へ予測を限定する。クレートを境界にした割り当ては共有領域を分断するため、前回の object 所属をそのまま使う。[rustc の配置](https://github.com/rust-lang/rust/blob/48a229ceaefd4985c50990b14116b6d856af0985/compiler/rustc_monomorphize/src/partitioning.rs#L191-L287) · [CGU 名](https://github.com/rust-lang/rust/blob/48a229ceaefd4985c50990b14116b6d856af0985/compiler/rustc_monomorphize/src/partitioning.rs#L633-L677) · [work product の再利用](https://github.com/rust-lang/rust/blob/48a229ceaefd4985c50990b14116b6d856af0985/compiler/rustc_codegen_ssa/src/base.rs#L1058-L1099)

戻り値の整数リテラルだけの編集は、既存の A6 受領書で型と位置を検証する。本文の構造、署名、呼び出しと観測の集合が変わらなければ、前段の A9 で呼び出し側の入力を変更する理由はない。固定版 rustc の `hello_world.rs` が、`xxxx` の整数の変更後も `yyyy` と `z` の問い合わせ値を `rustc_clean` で検査するパターンを、この照合に適用した。物理 object についてはさらに、戻り値が残り、同じ呼び出し先集合・戻り型・引数個数を持つ共有生成元の候補がなく、LLVM の需要証明に依存しない定義を前回の分割に記録する。安定を確認できた対象に限り、旧 object 所属で閉じる。呼び出し辺、結果の利用、生成元の等価性が変わりうる場合は従来の安全側の範囲を使う。[rustc の版別増分試験](https://github.com/rust-lang/rust/blob/48a229ceaefd4985c50990b14116b6d856af0985/tests/incremental/hello_world.rs)

テストの観測はテストごとに記録した完全な関数・実体 ID の集合である。Bazel の `rdeps` とテスト集合の積、Buck2 の依存と `testsof` の組み合わせを、観測した項目と影響項目が交わるテストの選択に適用する。影響項目には A9 の予測に加えて、共有のネイティブ ABI が変わりうる生成元とその直接の読者を含める。`native-arguments/effect` では別成果物の呼び出しの引数評価が変わると、編集前の A9 が同じ `second` にも共有 ABI の変化が波及する。単に同じ object に格納される項目から、実行依存を増やさない。新規・変更されたテスト要求と観測不足は別途選ぶ。rustc の増分試験と同様に複数の版を順に処理し、独立冷間ビルドとの照合で旧記録を使う判定を検査する。[Bazel の逆依存](https://bazel.build/query/language#rdeps) · [Buck2 の testsof](https://buck2.build/docs/users/query/uquery/#testsoftargets-target-expression) · [rustc の増分試験](https://rustc-dev-guide.rust-lang.org/tests/compiletest.html#incremental-tests)

名前空間が広く変化した場合も、旧本文の値と現在の宣言・署名を対応付けられる閉じたスカラー呼び出しはその対応を検査する。展開や型に依存する選択を照合できない項目には、従来の安全側の予測を使う。公開問い合わせの返却値、変更検知、型付き生成計画の差分を別々に採点する。

400項目の共有領域にある4か所の戻り値をそれぞれ編集し、公開問い合わせと冷間ビルドを照合した。object の予測は旧版の延べ255項目から4項目になった。4ケースとも実際に変わった object を拾い、余分な object は0件だった。呼び出し先の変更や外部呼び出しの引数変更は、この戻り値の証明の適用範囲に含まれない。
