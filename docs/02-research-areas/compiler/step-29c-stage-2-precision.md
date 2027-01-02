# Step 2.9c 段2の過剰予測と生成単位

段2の予測は、旧版と提案版の呼び出し辺を正規化できた段階で A9 項目入力の取りこぼしが0件になった。一方、A9 項目入力と object に同じ候補集合を割り当てていた。呼び出し側の逆到達、所有元の無効化、共有 producer の候補が、どの値を読んでいるかによらず各指標へ波及した。object の8件では同じ A6/A7 項目集合から異なる物理生成単位が作られていた。 [段2の旧評価](step-29c-stage-2-validation.md) · [8件の実測](step-29c-impact-misses.md#項目入力に差がない-object-の8件)


`472b163` の評価器は `predict_impact` から `predict_typed_impact` に替わった。同じ182ケースを `predict_impact` で再採点すると、A9 1661/2088、成果物133/308、object 1739/2088（取りこぼし8）、テスト110/127で変更前と同じだった。生成計画の差分で得た A9 0% は、増分で得た型付き入力と独立冷間の入力の一致を示す。影響範囲の検知は引き続き未合格。 [三つの評価表](step-29c-stage-2-validation.md)

## 公開の予測が読む情報

`6ad62ed` の採点は、実在した識別子を短い名前で予測へ補っていた。完全な識別子による採点と実行記録の扱いは、[識別子とテスト実行記録](step-29c-exact-impact.md)に記録する。

旧グラフの具体実体だけを列挙すると、新しい impl の選択や新しい型引数で生じる実体は列挙から漏れる。名前解決と宣言から選択先が確定する通常関数は項目名を返す。選択先が未確定の呼び出しには、影響を受けうる呼び出し側から、参照した名前の候補を返す。A9 と object の問い合わせは具体項目がその候補に入るかも判定できる。採点では旧版と新版の全項目を候補判定に掛け、結果が変化しなかった項目への過剰予測も数える。

object の分割は、公開時に前回の共有グラフに結びついた内容アドレスの fact として記録する。ビルドが返す個々のファイルパスを評価器で束ね直す方法は、差分の根拠を調べる用途に使う。公開の `predict_impact` が読む分割は公開済み fact にそろえる。

テストの正解は、旧版に対して終了状態・標準出力・標準エラー、または実行ファイルの命令セクションが変化するテスト。編集後の増分と独立冷間の双方を実行し、結果と命令セクションを照合する。旧カバレッジ不足による選択は安全側の予測に含め、結果も命令セクションも同じ候補は過剰予測に数える。命令セクションはリンク後のコードを比較する単位で、各実行で通過した命令列の記録とは区別する。

## 固定版で確認した読み取りの単位

| 実装 | 観測した境界 | LAMINARIA への適用 |
| --- | --- | --- |
| Zig | `InternPool` は名前空間全体と特定名の有無、宣言の値と型を別々に索引する。78行の `namespace_name_deps` は `NamespaceNameKey` から依存リストの先頭を引く。 | 予測では名前の追加・削除と署名に対応する観測を別に扱う。値の解決後に型を比較する `PerThread.zig` 1873–1904行は、ビルド前予測の根拠に含めない。 [InternPool の索引とキー](https://github.com/ziglang/zig/blob/24fdd5b7a4c1c8b5deb5b56756b9dbc8e08c86a8/src/InternPool.zig#L35-L78) |
| rust-analyzer | `Body::of` と `FunctionSignature::of` が別の tracked 値を返す。推論は `DefWithBodyId` の本文を読み、呼び出し可能項目の型は `CallableDefId` の署名を問い合わせる。ソース位置の表もそれぞれの意味値と分けて取得できる。 | 予測のために呼び出し全体を逆走する代わりに、実際に解決した本文・呼び出しの ABI・レイアウトをそれぞれの入力として投影する。推論されたシグネチャや layout が変わる場合は、その結果を読む項目へ伝わる。一時 HIR/Salsa ID を生成単位のキーにしない。 [Body](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-def/src/expr_store/body.rs#L90-L142) · [FunctionSignature](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-def/src/signatures.rs#L613-L638) · [型問い合わせ](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-ty/src/db.rs#L259-L278) |
| rustc | `hir_owner(LocalDefId)` と `fn_sig(DefId)` は異なる問い合わせ。`hir_body(BodyId)` は owner の bodies を読むため、`hir_owner` の入力に本文も入る。owner の変更をそのまま `fn_sig` の変更として伝えない。固定版の `function_interfaces.rs` では、戻り値 `()` の明記で owner の指紋が変わっても同じ署名が保たれるケースを検査する。 | 宣言キーや owner が同じかだけで判定せず、A9 と生成単位の入力を照合する。呼び出し辺だけに基づく候補は、選択先が判明する段階の情報として使う。レイアウト・const・推論結果の漏れを署名不変と仮定しない。 [クエリー](https://github.com/rust-lang/rust/blob/55c4dfed758e741620e3320ed472ff5c4140856a/compiler/rustc_middle/src/queries.rs#L1196-L1203) · [HIR body と宣言](https://github.com/rust-lang/rust/blob/55c4dfed758e741620e3320ed472ff5c4140856a/compiler/rustc_middle/src/hir/map.rs#L244-L265) · [増分の対照試験](https://github.com/rust-lang/rust/blob/55c4dfed758e741620e3320ed472ff5c4140856a/tests/incremental/hashes/function_interfaces.rs#L39-L50) |

## 型付き解析の後・LLVM の前の生成計画の差分

1. この差分は編集後の型付き解析を入力にする。ビルド前の影響範囲は構文、名前解決、import、展開後の名前と、前版の型付き受領書から別に求める。
2. 項目入力は、既存の A9 の本文、ABI、layout のアドレスを副作用のない形で計算して照合する。通常の呼び出しから別項目の本体へ一律に波及させない。副作用の有無や値の同値性を使って呼び出しを投影する箇所では、既存の投影器を適用して、その入力差を伝える。
3. object 分割は LAMINARIA 独自の処理である。object の予定は、共有実行ファイルの producer 投影、領域の分割と公開境界、端点の同値化、アダプターを含めて、ビルドで使う生成単位の構成処理を再利用する。項目が同じ領域に入る場合は所属 object の仕事を読む。名前が生きていても、投影後の呼び出しから外れた object は成果物の要求から除く。
4. 成果物は自身のリンク入力とアダプターの差を読む。LLVM が実行して初めて手に入る帰結や、十分なテスト通過記録がない場合には保守的な候補を残す。実行時の LLVM 依存がある経路は予測の未確定理由として記録する。比較の正解は独立冷間ビルドの実バイト列とテストの実行結果。
## 旧予測の過剰経路の抜粋

編集種別ごとに、旧予測の当該項目を含めた理由を記録から再構成した。矢印の向きは起点から読者への波及。種だけの行もある。本文、名前、選択のいずれかの観測が変わっても、その項目の A9 入力・object・成果物が実際に変わるとは限らない。

| 編集 | ケース | 過剰に含めた対象 | 記録された経路 |
| --- | --- | --- | --- |
| 本体 | `literal-control` | A9 `entry::main` | ソース本文またはヘッダーの差。`entry::leaf` → `entry::main`。 |
| 本体 | `local-rename` | 成果物 `app` | ソース本文またはヘッダーの差。`entry::main` → `app`（成果物の根または実行対象）。 |
| 本体 | `literal-control` | object `entry::main` | ソース本文またはヘッダーの差。`entry::leaf` → `entry::main`。 |
| 本体 | `shared-region/terminal-edge/255` | テスト `smoke` | 提案版の呼び出し辺の差。`entry::shared255` → `entry::shared127` → `entry::shared63` → `entry::shared31` → `entry::shared15` → `entry::shared7` → `entry::shared3` → `entry::shared1` → `entry::entry1` → `smoke`（成果物の根または実行対象）。 |
| シグネチャ | `type-annotation` | A9 `entry::main` | ソース本文またはヘッダーの差。`entry::main`。 |
| シグネチャ | `type-annotation` | 成果物 `app` | ソース本文またはヘッダーの差。`entry::main` → `app`（成果物の根または実行対象）。 |
| シグネチャ | `type-annotation` | object `entry::main` | ソース本文またはヘッダーの差。`entry::main`。 |
| シグネチャ | `native-arguments/effect` | テスト `second` | 共有 producer の候補を子孫から一括追加。`entry::shared` → `entry::second` → `second`（成果物の根または実行対象）。 |
| 可視性 | `matrix/visibility/local/cfg` | A9 `entry::main` | 所有元スコープを一括で種にした。`entry::main`。 |
| 可視性 | `matrix/visibility/local/cfg` | 成果物 `app` | 所有元スコープを一括で種にした。`entry::main` → `app`（成果物の根または実行対象）。 |
| 可視性 | `matrix/visibility/local/cfg` | object `entry::main` | 所有元スコープを一括で種にした。`entry::main`。 |
| 可視性 | `matrix/visibility/local/cfg` | テスト `sibling` | 所有元スコープを一括で種にした。`entry::sibling` → `sibling`（成果物の根または実行対象）。 |
| impl | `matrix/impl/dependency/direct` | A9 `entry::main` | 提案版の呼び出し辺の差。`dep::invoke` → `entry::main`。 |
| impl | `review/inherent/local/cfg` | 成果物 `sibling` | 所有元スコープを一括で種にした。`entry::sibling` → `sibling`（成果物の根または実行対象）。 |
| impl | `matrix/impl/dependency/direct` | object `entry::main` | 提案版の呼び出し辺の差。`dep::invoke` → `entry::main`。 |
| impl | `review/inherent/local/cfg` | テスト `sibling` | 所有元スコープを一括で種にした。`entry::sibling` → `sibling`（成果物の根または実行対象）。 |
| trait の既定本体 | `matrix/trait-default/local/direct` | A9 `entry::main` | ソース本文またはヘッダーの差。`entry::impl<entry::Read for entry::Tag>::default::read::<entry::Tag>` → `entry::main`。 |
| trait の既定本体 | `matrix/trait-default/local/cfg` | 成果物 `sibling` | 所有元スコープを一括で種にした。`entry::sibling` → `sibling`（成果物の根または実行対象）。 |
| trait の既定本体 | `matrix/trait-default/local/direct` | object `entry::main` | ソース本文またはヘッダーの差。`entry::impl<entry::Read for entry::Tag>::default::read::<entry::Tag>` → `entry::main`。 |
| trait の既定本体 | `matrix/trait-default/local/cfg` | テスト `sibling` | 所有元スコープを一括で種にした。`entry::sibling` → `sibling`（成果物の根または実行対象）。 |
| trait の上書き・メソッド追加 | `trait-impl-add` | A9 `entry::impl<entry::Tag>::read` | 所有元スコープを一括で種にした。`entry::impl<entry::Tag>::read`。 |
| trait の上書き・メソッド追加 | `trait-impl-add` | 成果物 `app` | 所有元スコープを一括で種にした。`entry::main` → `app`（成果物の根または実行対象）。 |
| trait の上書き・メソッド追加 | `trait-impl-add` | object `entry::impl<entry::Tag>::read` | 所有元スコープを一括で種にした。`entry::impl<entry::Tag>::read`。 |
| trait の上書き・メソッド追加 | `trait-impl-add` | テスト `sibling` | 所有元スコープを一括で種にした。`entry::sibling` → `sibling`（成果物の根または実行対象）。 |
| use | `use-add` | A9 `entry::neighbor::unaffected` | 所有元スコープを一括で種にした。`entry::neighbor::unaffected`。 |
| use | `use-add` | 成果物 `sibling` | 所有元スコープを一括で種にした。`entry::sibling` → `sibling`（成果物の根または実行対象）。 |
| use | `use-add` | object `entry::neighbor::unaffected` | 所有元スコープを一括で種にした。`entry::neighbor::unaffected`。 |
| use | `use-add` | テスト `sibling` | 所有元スコープを一括で種にした。`entry::sibling` → `sibling`（成果物の根または実行対象）。 |
| glob | `glob-remove` | A9 `entry::base::read` | 所有元スコープを一括で種にした。`entry::base::read`。 |
| glob | `glob-remove` | 成果物 `app` | 所有元スコープを一括で種にした。`entry::main` → `app`（成果物の根または実行対象）。 |
| glob | `glob-remove` | object `entry::base::read` | 所有元スコープを一括で種にした。`entry::base::read`。 |
| glob | `glob-remove` | テスト `sibling` | 所有元スコープを一括で種にした。`entry::sibling` → `sibling`（成果物の根または実行対象）。 |
| マクロ | `macro-definition` | A9 `entry::neighbor::unaffected` | 所有元スコープを一括で種にした。`entry::neighbor::unaffected`。 |
| マクロ | `macro-definition` | 成果物 `sibling` | 所有元スコープを一括で種にした。`entry::sibling` → `sibling`（成果物の根または実行対象）。 |
| マクロ | `macro-definition` | object `entry::neighbor::unaffected` | 所有元スコープを一括で種にした。`entry::neighbor::unaffected`。 |
| マクロ | `macro-definition` | テスト `sibling` | 所有元スコープを一括で種にした。`entry::sibling` → `sibling`（成果物の根または実行対象）。 |
| cfg・feature | `cfg` | A9 `entry::main` | 所有元スコープを一括で種にした。`entry::main`。 |
| cfg・feature | `cfg` | 成果物 `sibling` | 所有元スコープを一括で種にした。`entry::sibling` → `sibling`（成果物の根または実行対象）。 |
| cfg・feature | `cfg` | object `entry::main` | 所有元スコープを一括で種にした。`entry::main`。 |
| cfg・feature | `cfg` | テスト `sibling` | 所有元スコープを一括で種にした。`entry::sibling` → `sibling`（成果物の根または実行対象）。 |
| 依存の版 | `dependency-version` | A9 `entry::neighbor::unaffected` | 所有元スコープを一括で種にした。`entry::neighbor::unaffected`。 |
| 依存の版 | `dependency-version` | 成果物 `sibling` | 所有元スコープを一括で種にした。`entry::sibling` → `sibling`（成果物の根または実行対象）。 |
| 依存の版 | `dependency-version` | object `entry::neighbor::unaffected` | 所有元スコープを一括で種にした。`entry::neighbor::unaffected`。 |
| 依存の版 | `dependency-version` | テスト `sibling` | 所有元スコープを一括で種にした。`entry::sibling` → `sibling`（成果物の根または実行対象）。 |
| 型配置 | `struct-field` | A9 `entry::consume` | 所有元スコープを一括で種にした。`entry::consume`。 |
| 型配置 | `struct-field` | 成果物 `app` | 所有元スコープを一括で種にした。`entry::main` → `app`（成果物の根または実行対象）。 |
| 型配置 | `struct-field` | object `entry::consume` | 所有元スコープを一括で種にした。`entry::consume`。 |
| 型配置 | `struct-field` | テスト `sibling` | 所有元スコープを一括で種にした。`entry::sibling` → `sibling`（成果物の根または実行対象）。 |
| sysroot | `sysroot-edit` | A9 `apart::main` | 所有元スコープを一括で種にした。`apart::main`。 |
| sysroot | `sysroot-edit` | 成果物 `apart` | 所有元スコープを一括で種にした。`apart::main` → `apart`（成果物の根または実行対象）。 |
| sysroot | `sysroot-edit` | object `apart::main` | 所有元スコープを一括で種にした。`apart::main`。 |
| sysroot | `sysroot-edit` | テスト `apart` | 所有元スコープを一括で種にした。`apart::main` → `apart`（成果物の根または実行対象）。 |
| 無変更 | — | — | 過剰予測0件。 |
| 特殊化 impl | `specialization/concrete/local/coexist` | A9 `entry::impl<entry::W<i32>>::get` | ソース本文またはヘッダーの差。`entry::impl<entry::W<i32>>::get`。 |
| 汎用 impl の具象引数 | — | — | 過剰予測0件。 |
| 無編集の成果物要求切り替え | — | — | 過剰予測0件。 |

`signature-reader` では `leaf` の戻り型が `i32` から `i64` に変わった。旧予測は `main` の宣言読み取りから A9 入力の候補に入れたが、値の消費がなく呼び出しが投影から外れるため、どちらの版にも `main` の A9 にその ABI 辺はない。`shared-region/body/3` では `shared3 → shared6 → shared12 → shared25 → shared50 → shared100` を呼び出し先へたどり、`shared100` を共有候補として含めた。この例で変わった本文の読者は、`shared100` の生成元を使う全項目とは一致しない。

旧ログでは、名前の出現だけを原因とする種から A9 過剰になった例は0件だった。一方、型や署名の宣言が変わったという広い観測を種にする例があり、実際の A9 がその ABI を読むかの照合が必要だった。Zig の名前探索は公開・非公開の束縛を調べる前に該当名の依存を登録する。名前の有無は探索の再確認に使い、本文や object の変更の証拠には使わない。 [Zig の名前探索](https://github.com/ziglang/zig/blob/24fdd5b7a4c1c8b5deb5b56756b9dbc8e08c86a8/src/Sema.zig#L6094-L6135)

生成計画の差分は候補ソースを公開済み Snapshot の解析スロットに書き込まず、共有グラフの本文と ABI を解析の結果として取得する。製品のネイティブ計画と同じ関数で A9 アドレス、領域、アダプターを計算する。LLVM の要約や実際の再配置が必要なときは、それを読み得る成果物と、fuse の有無で所属・アダプターが変わり得る仕事の読者を追加する。 [ネイティブ計画](../../../crates/laminaria-run/src/llvm_handoff/items/native_impact.rs)
