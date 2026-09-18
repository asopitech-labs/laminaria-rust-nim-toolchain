# A6/A9キャッシュ無効化理由の構造化診断型（`InvalidationReason`）設計

issue #87（[A6/A9キャッシュ無効化理由の構造化診断型の設計](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/87)）の成果物。issue #83のクローズコメントで切り出された2issueのうち1つ。

## スコープ

issue #87の非ゴールに明記された通り、本ドキュメントとその実装コード（`crates/laminaria-ir/src/invalidation.rs`）は**型設計・方針確定に限定**する。

- キャッシュ機構自体の実装（実際にキャッシュを保持し、この理由型を使って無効化判断を下すロジック）には着手しない。
- issue #67（Rust IRを状態として持ち続けることの実現可能性検証）の結論を待たずに、キャッシュ本体の採用を決定しない。無効化理由の構造化は、キャッシュを採用するかどうかとは独立した診断品質の改善である。

## 前提として確認した既存合意

### A6/A9の責務範囲（issue #71）

issue #71（コメント[#5708677511](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/71#issuecomment-5708677511)、[#5708707335](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/71#issuecomment-5708707335)）が確定したエンティティモデル上のA6/A9の定義:

| Activity | 変換 | 開始条件 | 保証しないこと |
|---|---|---|---|
| A6（意味解析） | `SourceUnit` → `SemanticFact` | 対象`SourceUnit`自体の内容変更、または名前解決で参照する依存先の`SemanticFact`の変更 | 具体的型引数への単相化（A7の責務） |
| A9（コード生成準備、訂正版） | `InstantiationKey`群+`OptimizationDecision`+ターゲットパラメータ → `LoweredModule` | グルーピング対象の`InstantiationKey`集合の変化（新規追加・除去）、または確定済みターゲットパラメータの変化 | 実際の命令選択・レジスタ割当（A10の責務） |

A9はissue #71内で「`Cgu`の構造をそのまま名前だけ変えて再導入している」という巻き戻り検査を経て訂正されている（[#5708707335](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/71#issuecomment-5708707335)）。訂正後の定義は「`InstantiationKey`+`OptimizationDecision`+ターゲットパラメータ→`LoweredModule`」の1:1変換であり、CGU相当の粒度問題（実行単位の切り方）はA10のスケジューリング上の都合として完全に分離されている。本設計はこの訂正後の定義を前提とする。

### `InstantiationKey`の5要素キーとターゲットパラメータの帰属（issue #71追記）

issue #71の追記コメント（[#5724908869](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/71#issuecomment-5724908869)）が確定した通り:

- `InstantiationKey`は5要素キー：`(宣言識別子, 型引数, const generic値, ABI/ターゲット, 有効feature集合)`。
- `rustflags`（`RUSTFLAGS`/`RUSTDOCFLAGS`環境変数またはconfig値）・`config`・`compile_kind`（ターゲットトリプル自体を除く詳細設定）は、`InstantiationKey`自体の構成要素ではなく、**A9が読み取る「確定済みターゲットパラメータ」に属する**。
- この帰属の理由：単相化（A7）はコンパイルフラグに依存しない決定論的な処理であるべきという設計原則（依存クローズ全体で一意なキー）を維持するため。

issue #71自身がこの追記の中で「これにより、[A6/A9のキャッシュ無効化理由(`DirtyReason`相当)]にも、A9固有の無効化軸（ターゲットパラメータ変更）として`rustflags`/`config`の変更を含める設計になる」と明記しており、本issue #87の設計はこの予告を実現するものである。

### 既存の`Diagnostic`/`LoweringError`パターン（`crates/laminaria-ir/src/diagnostics.rs`）

`LoweringError`は「ソースが`Program`へのloweringに失敗した理由」を表す閉じたenum（`ParseError`/`UnsupportedConstruct`/`UnsupportedShape`/`PostconditionViolated`）で、`Diagnostic`（`severity`/`message`/`span`/`language`）に変換される。バリアントは全て「拒否（reject）」であり、文字列（`String`）ではなく型で理由を列挙することで、テストコードが「どの拒否が起きたか」を`match`で検証できる、という設計原則を持つ。

### 既存のRunレベル無効化理由（`crates/laminaria-run/src/reuse.rs`）

現状の`ReuseDecision::MustRebuild { reasons: Vec<String> }`は、`ArtifactIdentityKey`の4軸（`source_digest_sha256`/`toolchain_digest_sha256`/`command_identity`/`target_identity`）の差分を**人間可読な文字列**として返す実装。これはA6/A9より前段（Run全体の識別子比較）の粒度であり、A6/A9の活動単位の無効化理由ではない。本設計が目指す「文字列理由→構造化型」という置き換えの、直接の実例（と、まだ置き換えられていない先例）として参照した。

## 検討事項1：A6向け無効化理由の列挙

A6の責務範囲が示す2つの独立した開始条件を、そのままバリアントとして列挙する。

```rust
pub enum A6InvalidationReason {
    /// 対象SourceUnit自体の内容が変わった
    SourceUnitContentChanged { source_unit_id: String, span: SourceSpan },
    /// 名前解決で参照する依存先のSemanticFactが変わった
    ReferencedSemanticFactChanged {
        source_unit_id: String,
        dependency_source_unit_id: String,
    },
}
```

A6の「保証しないこと」（具体的型引数への単相化）に対応するバリアントは含めない——単相化起因の無効化はA9側の責務である。

## 検討事項2：A9向け無効化理由の列挙

A9の訂正後の定義が示す2つの独立した無効化軸（`InstantiationKey`集合の変化、ターゲットパラメータの変化）を、それぞれ別バリアント・別型として表現する。

```rust
pub enum A9InvalidationReason {
    InstantiationKeyAdded { key: InstantiationKeyIdentity },
    InstantiationKeyRemoved { key: InstantiationKeyIdentity },
    TargetParameterChanged { kind: TargetParameterKind },
}

pub enum TargetParameterKind {
    RustFlags,
    CompileConfig,
    CompileKind,
    ParallelismConfig,
    TargetCpuAbi,
}
```

`InstantiationKeyAdded`と`InstantiationKeyRemoved`を同一バリアントにまとめなかった理由：将来のキャッシュ実装が「集合の拡大」と「縮小」を異なる扱いにする可能性があるため（例：縮小のみでは残存する`InstantiationKey`群についてA8の最適化判断を再実行する必要は生じないが、拡大は生じうる）。

`TargetParameterKind`を`rustflags`/`config`/`compile_kind`/並列度設定/ターゲットCPU-ABIの5種に分けた理由：A9のエントリ条件が列挙する「確定済みターゲットパラメータ（コア数、CGU相当の分割設定、ターゲットCPU/ABI）」と、追記コメントが追加した`rustflags`/`config`/`compile_kind`を、閉じた集合として区別可能にするため。将来「なぜこの`LoweredModule`が再生成されたか」を診断する際、キー変更なのかパラメータ変更なのか、パラメータのどの軸かを`match`で一意に特定できる。

`InstantiationKey`自体の型（`GenericDefinition`起点のワークリストBFS構造）はissue #86（A7単相化の型設計）のスコープであり、本issueはその出力を「識別するために必要な最小限のフィールド」（`InstantiationKeyIdentity`）のみを定義する。issue #86の設計が確定した際、フィールド構成の整合を再確認する必要がある。

## 検討事項3：既存`LoweringError`との統合方針

**結論：`LoweringError`には追加せず、独立した新規モジュール（`crates/laminaria-ir/src/invalidation.rs`）に`A6InvalidationReason`/`A9InvalidationReason`として分離する。**

根拠：

1. **問う内容が構造的に異なる**。`LoweringError`は「なぜloweringが失敗したか」（拒否）を答える。無効化理由は「なぜ既に成功した結果がもはや信頼できないか」を答える——両方の計算（旧・新）が成功しうる状況でも発生する（例：依存先の`SemanticFact`が単に変わった）。
2. **`Diagnostic`の`span`契約と整合しない場合がある**。`Diagnostic::from_lowering_error`は常にソース上の1点を指す`span`を持つ設計だが、無効化理由の一部（feature集合の変更、ターゲットパラメータの変更）には対応する単一のソース位置が存在しない。
3. **エンティティモデル自身の区別と整合する**。A6/A9は「活動の入力に対する陳腐化・再実行の判断」であり、「ソース内容に対する拒否」ではない（`docs/02-research-areas/compiler/laminaria-entity-model_ja.md`が定めるActivity概念そのもの）。

一方で`LoweringError`から引き継いだ設計原則：

- **閉じたenum**（バリアントを尽くす、`String`一本で理由を表さない）——将来のキャッシュ実装のテストが「どの理由で無効化されたか」を`match`で断定できるようにする。
- `Severity`のような付随属性は今回は導入しない（`LoweringError`の`Severity::Error`固定と異なり、無効化理由は「エラー」ではなく「再計算が必要という事実」であり、重大度概念が現時点で必要とされていないため）。

`laminaria-run::reuse::ReuseDecision::MustRebuild`との関係：本設計はそのRunレベル識別子比較（4軸文字列理由）を置き換えるものではない。A6/A9の活動粒度は`reuse.rs`が扱うRun全体の粒度より細かく、両者は異なる抽象レベルに存在する。将来A6/A9キャッシュを実装する段階で、`reuse.rs`とこのモジュールの関係（Run全体の判断がA6/A9個別の判断からどう合成されるか）を別途設計する必要がある。

## 成果物

- `crates/laminaria-ir/src/invalidation.rs` — `InstantiationKeyIdentity`、`TargetParameterKind`、`A6InvalidationReason`、`A9InvalidationReason`の型定義（コンパイル可能、テスト付き、`cargo fmt`/`cargo clippy -- -D warnings`通過済み）。キャッシュ機構への組み込みは行っていない。

## 次のフォローアップ（提案）

- キャッシュ本体の実装着手は、issue #67の状態保持実現可能性検証の結論を待つ。
- issue #86（A7単相化の型設計）が`InstantiationKey`本体の型を確定した際、本設計の`InstantiationKeyIdentity`のフィールド構成との整合を再確認する新規issueまたはコメントが必要。
- `laminaria-run::reuse`の`ReuseDecision::MustRebuild`とA6/A9レベルの無効化理由をどう合成するかの設計は、キャッシュ機構実装着手時の別issueとする。

🤖 Generated with [Claude Code](https://claude.com/claude-code)
