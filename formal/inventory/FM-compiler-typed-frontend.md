# FM-compiler-typed-frontend

- **所有と対象** — A6 が型付き事実と依存辺を、A7 が実体の所有を決める。対象は [Step 2.9a の境界設計](../../docs/02-research-areas/compiler/step-29a-typed-frontend.md) と、[Step 2.9b のスナップショット公開](../../crates/laminaria-ir/src/ra_frontend/typed.rs) から所有項目と単相化への投影。
- **モデル** — [TypedFrontendBoundary.tla](../tla/compiler/TypedFrontendBoundary.tla) と [構成](../scenarios/TypedFrontendBoundary.cfg)。同じ ABI の二つの利用側が同じ呼び出しを要求する。候補が空の inherent method スコープ、生成入力、feature を別々に編集できる。DB の再作成、非公開本体の編集、解析中の結果の破棄、公開、CAS からの復元と実体要求を交差させる。アドレスは衝突のない論理値に抽象化する。
- **不変条件** — `CurrentOwnedFact` は公開された選択と置換が現在のグラフ入力に一致すること、`CanonicalCache` は保存した宣言名が所有側の名前であること、`OneA7Producer` は二つの要求が現在のキーの一つの producer に収束することを検査する。型推論自体、依存の完全な捕捉、ABI、安全性、ディスク形式は実装検証に残る。
- **検査** — TLC で状態遷移を全探索する。完全な依存捕捉を置いた境界設計に加え、`snapshot` で観測が不完全な実装の公開と再生を検査する。 [2.9a の検査](../evidence/FM-compiler-typed-frontend_20270101_summary.md) · [2.9b の検査](../evidence/FM-compiler-typed-frontend_20270101_step29b.md)
- **状態** — active。依存スコープの選択、CAS への公開条件、A7 の所有が変わったらモデルと反例を更新する。将来の境界モデルがこの三つの条件と反例を引き継いだ時点で廃止できる。
