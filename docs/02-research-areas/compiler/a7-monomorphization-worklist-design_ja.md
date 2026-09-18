# A7単相化：rustcワークリストBFSアルゴリズムの型設計

issue #86（[A7単相化：rustcワークリストBFSアルゴリズムの具体的な型設計](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/86)）の成果物。issue #83のクローズコメントで切り出された2issueのうち1つ。

## スコープ

issue #86の非ゴールに明記された通り、本ドキュメントとその実装コード（`crates/laminaria-ir/src/monomorphization.rs`）は**A7単相化のワークリストBFSアルゴリズムの型設計・方針確定に限定**する。

- A7全体の実装着手（実際にMIR相当のボディを走査するロジック、既存のスケジューラ/実行パスへの組み込み）には着手しない。
- rustc本体への変更提案は行わない。

## 事実確認の限界（重要）

このセッションはネットワークアクセスができず、rustc本体の`rustc_monomorphize/src/collector.rs`を直接読むことができなかった。代わりに、**issue #83が既に一次資料（rustc本体のソースコード：`compiler/rustc_passes/src/dead.rs`、`reachable.rs`、`compiler/rustc_monomorphize/src/collector.rs`、rustc-dev-guide）を読んで調査した内容**を検証済み事実として採用する。issue #83の調査コメントは以下を確認済みとして報告している：

1. **ルート収集**（`collect_roots`）：公開非ジェネリック項目・エントリポイント・lang itemsをルートとする（lazyモードでは到達可能項目のみ）。
2. **ワークリストBFS**（`collect_items_rec`）：MIRを走査して使用箇所を発見、新規ノードが見つからなくなるまで再帰。
3. `visited`/`mentioned`/`usage_map`という3種の集合で処理済み・未使用可能性・使用元を追跡。
4. rustcのCGUパーティショニング（RFC 1298）は`(module_def_id, volatile)`単位でバケット化しており、粒度が粗い（rustc自身が`-Z fine-grained-generic-cgus`で後から対処中）という既知の未解決課題。

本設計はこの4点をissue #83の一次資料調査結果として信頼し、それ以上の詳細（`visited`/`mentioned`/`usage_map`の正確なデータ構造・APIシグネチャ等）はissue #83が明記していないため、**本設計自身の推論**として扱う（コード内のdoc commentで「rustc検証済みでなく本設計の推論」と明記した）。将来rustc本体を実際に参照できる環境で照合し、推論部分が実際のrustc実装と異なっていれば訂正が必要である。

## 前提として確認した既存合意

### `InstantiationKey`の5要素キー（issue #71）

issue #71（コメント[#5708484170](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/71#issuecomment-5708484170)とその後の訂正）が確定した`InstantiationKey`の構成：`(宣言識別子, 具体的型引数の組, const generic値, ABI/ターゲット, 有効feature集合)`の5要素タプル。「依存クローズ全体で一意」「クレート単位ではなくグローバルなキャッシュ」という設計原則を持つ（issue #52で確認した3,304個の重複コンパイルの解消がこの保証そのもの）。

### A7の責務範囲（issue #71）

- 開始条件：`GenericDefinition`の`SemanticFact`が変わった、または呼び出し側が要求する5要素キーの新規組み合わせが出現した。
- 終了条件：依存クローズ全体で一意な`InstantiationKey`が1つ確定して出力される。既存の(定義, 5要素キー)の組が既にキャッシュされていれば、新規生成せず既存のキーをそのまま返す。
- 保証すること：**重複を許さない**。同一の5要素キーに対しては、要求元クレート・要求元ワークスペースに関わらず常に同一の`InstantiationKey`を返す。共有スコープはワークスペースの区切りではなく、依存関係グラフ上の到達可能性で決まる。
- 保証しないこと：インライン化等の最適化判断そのもの（A8の責務）。

### `SourceUnit`/`GenericDefinition`の実装状況

`crates/laminaria-ir/src/types.rs`を検索した結果、`SourceUnit`/`GenericDefinition`いずれも実装されたRust型として存在しない（issue #71上の設計概念のみ）。本設計はこれらの型自体を定義しない（issue #86のスコープ外）——ワークリストが要求する最小限のインターフェース（安定した比較可能な識別子）のみを`GenericDefinitionId`として仮に`String`エイリアスで表現し、実際の型が定義された時点でその型自身の識別子フィールドに置き換えるべき、と明記した。

## 検討事項1：ルート収集の対応

rustcの`collect_roots`（公開非ジェネリック項目・エントリポイント・lang items、lazyモードでは到達可能項目のみ）を、`RootReason`という閉じたenumとして表現した：

```rust
pub enum RootReason {
    PubliclyVisible,
    EntryPoint,
    LangItemEquivalent,
    ReachableInLazyMode,
}
```

`LoweringError`/`InvalidationReason`と同じ「閉じたenum、bool一本で理由を表さない」設計原則を踏襲した。`ReachableInLazyMode`を他の3つと分離した理由：lazyモードはA7の実行モード切り替えであり、宣言自体が持つ性質（公開かどうか等）とは異なる軸だから——モードに依存しない3つの理由とモード依存の1つの理由を、将来の実装がモードを跨いでキャッシュする際に混同しないため。

## 検討事項2：`visited`/`mentioned`/`usage_map`の3集合の型設計

`MonomorphizationWorklist`構造体として1つにまとめた（3つの独立コレクションとして関数シグネチャに散らばせなかった）。理由：`usage_map`に含まれる全ての`InstantiationKey`は`visited`または`mentioned`のいずれかに存在するという不変条件を、1箇所で保証するため。

```rust
pub struct MonomorphizationWorklist {
    visited: BTreeSet<InstantiationKey>,
    mentioned: BTreeSet<InstantiationKey>,
    usage_map: BTreeMap<InstantiationKey, BTreeSet<GenericDefinitionId>>,
    pending: Vec<InstantiationRequest>,
}
```

- `visited`：ボディが完全に走査済みの`InstantiationKey`。これがA7自身の重複排除保証そのもの——5要素キー全体をキーとするグローバルな集合として実装し、クレート/ワークスペース単位でスコープを区切らない（issue #71の「共有スコープは依存関係グラフ上の到達可能性で決まる」に対応）。
- `mentioned`：参照されているがまだボディ走査が確定していない`InstantiationKey`。「このシンボルは存在しなければならない」と「このシンボルのボディを走査してさらなる単相化を発見すべきか」を区別する。
- `usage_map`：各`InstantiationKey`に対して、それを要求した`GenericDefinitionId`の集合（複数要求元がありうるため`BTreeSet`）。診断（「このインスタンス化はXが呼び出したから存在する」）のために必要で、issue #87で設計した`A9InvalidationReason::InstantiationKeyAdded`/`InstantiationKeyRemoved`が「なぜ変化したか」を説明する際に参照する構造として位置づけた。

`admit`メソッドが返す`AdmissionOutcome`（`AlreadyVisited`/`AlreadyMentioned`/`NewlyQueued`）により、A7の重複排除保証を「呼び出し元が別途検証しなければならない副作用」ではなく「戻り値として確認可能な結果」にした。

`InstantiationKey`自体は`Ord`を導出し（`BTreeSet`/`BTreeMap`のキーとして使うため）、5要素タプルの完全一致でのみ等価とみなす——型引数だけが異なる2つのキーは常に別エンティティとして扱われることを、テスト`distinct_type_arguments_produce_distinct_keys_never_collapsed`で確認した。

## 検討事項3：CGU粒度問題の先取り

issue #83が確認した通り、rustcのCGUパーティショニングは`(module_def_id, volatile)`単位でバケット化するため、同一モジュール内の全インスタンス化が1バケットに落ち、1インスタンスの変更がバケット全体の再コンパイルを誘発する（rustc自身が`-Z fine-grained-generic-cgus`で後から対処中の既知の課題）。

本設計は、この問題を**後から対処するのではなく、最初から発生させない構造**にした：`MonomorphizationWorklist`はモジュール単位のグルーピングキーを一切導入しない。この構造の唯一の識別単位は`InstantiationKey`そのもの（5要素タプル全体）であり、`usage_map`も個々のキー単位で追跡する（モジュール単位ではない）。コード生成単位へのグルーピングは、issue #71 A9訂正版の定義（「`InstantiationKey`群+`OptimizationDecision`+ターゲットパラメータ→`LoweredModule`」、モジュールキーでの再バケット化ではない1:1変換）が示す通り、A9に完全に委譲する——本ファイルはA9が後から再導入しうるCGU相当の構造を一切定義していない。これがissue #71 A9訂正の1:1設計との整合そのものである。

## 成果物

- `crates/laminaria-ir/src/monomorphization.rs` — `InstantiationKey`、`InstantiationRequest`、`RootReason`、`MonomorphizationWorklist`（`admit`/`mark_visited`/`pop_pending`/`requesters_of`）の型定義（コンパイル可能、5テスト付き、`cargo fmt`/`cargo clippy -- -D warnings`通過済み）。ワークリストの実行ループ（実際にボディを走査するA7本体のロジック）は実装していない。

## `InstantiationKeyIdentity`（issue #87）との重複について

issue #87（A6/A9キャッシュ無効化理由の設計）が独立して`invalidation::InstantiationKeyIdentity`という同型のフィールド構成を持つ型を定義している。両issueは並行してスコープされた独立の設計issueであり、本設計は意図的に`invalidation.rs`に依存せず自身の`InstantiationKey`型を再定義した。両方が受理された後、どちらか一方に統一するフォローアップが必要（下記参照）。

## 次のフォローアップ（提案）

- issue #87の`invalidation::InstantiationKeyIdentity`と本設計の`InstantiationKey`を1つの共有型に統合する（`laminaria-ir`内のどちらか一方に正式に定義し、他方はそれを再利用する）。
- A7全体の実装着手（実際のMIR相当ボディ走査ロジック）は、本設計のワークリスト構造を土台として別issueで行う。
- 可能であればrustc本体の`rustc_monomorphize/src/collector.rs`を実際に参照できる環境で、本設計の推論部分（`visited`/`mentioned`/`usage_map`の正確な意味論）を照合し、差異があれば訂正する。

🤖 Generated with [Claude Code](https://claude.com/claude-code)
