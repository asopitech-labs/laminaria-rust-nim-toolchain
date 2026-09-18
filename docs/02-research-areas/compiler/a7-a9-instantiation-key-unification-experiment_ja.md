# A7(単相化)ワークリスト×A9無効化理由の統合実験

issue #86（A7単相化ワークリストの型設計）とissue #87（A6/A9無効化理由の構造化診断型設計）は、issue #83からの切り出しにより並行してスコープされた独立issueとして実施した。両issueの成果物はいずれも`InstantiationKey`の5要素タプルを扱うが、それぞれが独立に field-identical な別の型（`monomorphization::InstantiationKey`と`invalidation::InstantiationKeyIdentity`）を定義していた。

ユーザーからの指摘「両issueは別の観点で検討している。それらを統合した実験をするべき」を受け、本実験を実施した。

## 実験の目的

「型を1つに統一するだけ」ではなく、**A7のワークリストが実際に観測したメンバーシップ変化から、A9の無効化理由を実際に生成できることを動かして検証する**。issue #86/#87それぞれの設計文書は、互いの成果物が組み合わさることを前提としたコメント（`usage_map`が`A9InvalidationReason`の説明に使われる、A9の無効化理由が`InstantiationKey`集合の新規追加・除去を表す等）を残していたが、実際に結線して動かしてはいなかった。

## 実験内容

### 1. `InstantiationKey`型の統一

`crates/laminaria-ir/src/invalidation.rs`の`InstantiationKeyIdentity`を削除し、`crate::monomorphization::InstantiationKey`を直接importして使うよう変更した。これにより`A9InvalidationReason::InstantiationKeyAdded`/`InstantiationKeyRemoved`が保持する`key`フィールドは、A7の`MonomorphizationWorklist`が実際に生成・追跡するのと**全く同じ型**になった（変換や再構築が一切不要）。

### 2. 結線モジュール`monomorphization_invalidation_link.rs`の新設

`diff_membership(before: &BTreeSet<InstantiationKey>, after: &BTreeSet<InstantiationKey>) -> Vec<A9InvalidationReason>`という関数を実装した。2つの`InstantiationKey`集合スナップショット（A7ワークリストの`visited`集合の前後比較を想定）を比較し、追加されたキーには`InstantiationKeyAdded`、消えたキーには`InstantiationKeyRemoved`を生成する。

この関数は意図的に`&MonomorphizationWorklist`ではなく`&BTreeSet<InstantiationKey>`を直接受け取る——`visited`はプライベートフィールドであり（`monomorphization.rs`自身のカプセル化方針）、本実験が内部レイアウトに依存しないようにするため。

### 3. エンドツーエンドのテストシナリオ

4つのテストで以下を検証した：

1. **型引数の新規追加**：`GenericDefinition`が`u32`で単相化された状態から、ソース編集で`u64`の呼び出しが追加された場合、A7ワークリストの`admit`/`mark_visited`を実際に呼び出して`visited`集合の前後スナップショットを取り、`diff_membership`が正しく`InstantiationKeyAdded { key: u64版のキー }`を1件だけ返すことを確認した。
2. **呼び出し箇所の削除**：逆に、あるキーが集合から消えた場合に`InstantiationKeyRemoved`が生成されることを確認した。
3. **無変化**：メンバーシップに変化がない場合、理由が1件も生成されないことを確認した（A9の開始条件「集合が変わった」が偽陽性を出さないことの検証）。
4. **同時追加・削除**：1つの呼び出し箇所が`u32`から`u64`に切り替わるようなケースで、`Added`と`Removed`の両方が独立して報告されることを確認した——issue #87が設計した「追加と削除を同一バリアントに潰さない」という設計判断が、実際の差分シナリオでも機能することを検証した。

## 結果

- `cargo build -p laminaria-ir`、`cargo build --workspace`：成功。
- `cargo test -p laminaria-ir monomorphization`（9件）、`cargo test -p laminaria-ir invalidation`（7件、結線テスト4件を含む重複カウント）：全件成功。
- `cargo fmt -- --check`、`cargo clippy --all-targets -- -D warnings`：問題なし。

型統一と結線は問題なく成立し、A7が観測したメンバーシップ変化がA9の無効化理由として過不足なく（追加/削除ちょうど1件ずつ、無変化ではゼロ件）生成されることを実証した。

## この実験が証明していないこと

- **キャッシュ機構の実装ではない**：`diff_membership`はいつスナップショットを取るか、スナップショットをどう永続化するかを一切決定しない。issue #86/#87双方の非ゴール（A7全体の実装着手、キャッシュ機構自体の実装着手）は維持している。
- **issue #67（状態保持実現可能性）の結論を先取りしていない**：`visited`集合のスナップショットが実行を跨いで実際に保持されるかどうかはissue #67が検証中の問題であり、本実験はメモリ上の2つのスナップショットを渡された場合の振る舞いのみを示す。

## 成果物

- `crates/laminaria-ir/src/invalidation.rs`（変更）：`InstantiationKeyIdentity`を削除し`monomorphization::InstantiationKey`を再利用。
- `crates/laminaria-ir/src/monomorphization.rs`（変更）：型統一に伴うdoc comment更新のみ、型定義自体は変更なし。
- `crates/laminaria-ir/src/monomorphization_invalidation_link.rs`（新規）：`diff_membership`関数と4件の結線テスト。
- 本ドキュメント。

## 次のフォローアップ（提案）

- `MonomorphizationWorklist`に`visited`集合の公開アクセサ（現状プライベート）を追加するかどうかは、A7全体の実装着手issueで検討する。
- `diff_membership`をどこで・いつ呼び出すか（A7の実行ループの一部にするか、A9の入力準備ステップにするか）は、issue #67の結論後、キャッシュ機構実装着手issueで設計する。

🤖 Generated with [Claude Code](https://claude.com/claude-code)
