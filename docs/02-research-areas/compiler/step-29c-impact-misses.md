# Step 2.9c 影響予測の取りこぼし台帳

段1の `LAMINARIA_STEP29C_QUERY_REPORT=1` による独立冷間182ケースの再実行。記録基準は[段1の検証記録](step-29c-stage-1-validation.md)。A9 項目入力の取りこぼし85件と object の取りこぼし93件を、ケースと項目で突き合わせた。○は該当する取りこぼし。

現行の予測は旧 `CachedItem` の有限集合を走査し、旧 `ItemEvidence.callees` の逆辺をたどる。旧読取列がすでに名前や候補の観測を持つケースでも、提案版の辺を同じキーで取り出さないため、読者や成果物を予測できても、新しい実体の名前までは出ない。変更検知は提案版を解析した値を旧グラフと比較するため、同じ編集で新しい実体と到達差を捉える。

## 欠けていた辺の記録単位

- **名前と import。** Zig は名前空間全体への依存と、名前空間の特定名への依存を持つ。空だった名にも依存を記録できる。rust-analyzer の DefCollector は import の候補を再解決し、転送先が確定するまで未解決の import を残す。LAMINARIA 側ではモジュール・名前空間・名前で読者を引き、提案版の転送先の差を照合する。依存別名は通常の名前空間の空振りと別の読み取りにする。 [Zig の通知単位](https://github.com/ziglang/zig/blob/e4cbd752c8c05f131051f8c873cff7823177d7d3/src/Zcu/PerThread.zig#L530-L570) · [DefCollector](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-def/src/nameres/collector.rs#L792-L875) · [rustc の extern prelude](https://github.com/rust-lang/rust/blob/55c4dfed758e741620e3320ed472ff5c4140856a/compiler/rustc_resolve/src/ident.rs#L994-L1042)
- **候補と選択。** rustc は trait の impl 候補を集め、義務の極性の合う候補を残す。空のバケットも読取対象にし、型ヘッドで候補の読者を引いた後、型の置換と義務まで含めて選択先を求める必要がある。名前の投影で回収できる通常の関数と、現在の式・型環境がなければ A7 キーを作れない実体を区別する。 [rustc の impl 候補](https://github.com/rust-lang/rust/blob/55c4dfed758e741620e3320ed472ff5c4140856a/compiler/rustc_trait_selection/src/traits/select/mod.rs#L1402-L1430)
- **呼び出しと成果物。** 旧グラフの逆辺だけで見えるのは既存の読者。入れ替わった呼び出しの新旧両端と、各成果物の根からの需要差が必要となる。逆引きにクレートの ID を持ち込む代わりに、内容アドレス付き A6/A7 項目で既存の逆依存走査を移植する。 [rust-analyzer の逆依存走査](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/base-db/src/input.rs#L543-L565)

## 各項目の原因

| ケース | 項目 | A9 | object | 変更検知で報告 | A6/A7 到達 | 旧 → 新の直接読者 | 欠けた辺 |
| --- | --- | --- | --- | --- | --- | --- | --- |
| `impl-add` | `entry::impl<entry::Tag>::read` | ○ | ○ | ○ | 無 → 有 | — → `entry::main` | I 受信型から inherent 候補集合への辺。候補優先順位の切替えによる新旧の実体を未投影。 |
| `impl-remove` | `entry::impl<entry::Read for entry::Tag>::default::read::<entry::Tag>` | ○ | ○ | ○ | 無 → 有 | — → `entry::main` | I 以前の inherent バケットから候補が消え、trait の既定実装に解決し直す辺。 |
| `trait-method-add` | `entry::impl<entry::Read for entry::Tag>::default::second::<entry::Tag>` | ○ | ○ | ○ | 無 → 有 | — → `entry::main` | T trait に追加されたメソッド名と、編集後の呼び出しから既定実装の A7 実体へ至る辺。 |
| `use-add` | `entry::alternate::read` | ○ | ○ | ○ | 無 → 有 | — → `entry::main` | U 名前空間付きの別名から明示 import の転送先への辺。提案版の LookupBinding の値が未投影。 |
| `use-remove` | `entry::base::read` | ○ | ○ | ○ | 無 → 有 | — → `entry::main` | U 名前空間付きの別名から明示 import の転送先への辺。提案版の LookupBinding の値が未投影。 |
| `macro-definition` | `entry::alternate::read` | ○ | ○ | ○ | 無 → 有 | — → `entry::main` | M マクロ定義・呼出しから展開済みの名前または本体、そこから呼び出し要求への辺。 |
| `macro-call` | `entry::alternate::read` | ○ | ○ | ○ | 無 → 有 | — → `entry::main` | M マクロ定義・呼出しから展開済みの名前または本体、そこから呼び出し要求への辺。 |
| `dependency-version` | `dep_v2::read` | ○ | ○ | ○ | 無 → 有 | — → `entry::main` | D 外部クレート別名から現行の依存キー、公開名を経て呼出先に至る辺。 |
| `macro-generated-body` | `entry::generated` | ○ | ○ | ○ | 無 → 有 | — → `entry::main` | M 追加された呼び出しから、既存のマクロ展開が導入した宣言への辺。マクロ定義と呼び出し自体は同じ。 |
| `review/trait-override/local/direct` | `entry::impl<traits::Read for entry::Tag>::default::read::<entry::Tag>` | ○ | ○ | ○ | 有 → 無 | `entry::run` → — | T 受信型・trait・義務の環境から impl 候補、既定または上書きの選択と A7 実体への辺。 |
| `review/trait-override/local/direct` | `entry::impl<traits::Read for entry::Tag>::override::read::<entry::Tag>` | ○ | ○ | ○ | 無 → 有 | — → `entry::run` | T 受信型・trait・義務の環境から impl 候補、既定または上書きの選択と A7 実体への辺。 |
| `review/trait-override/local/cfg` | `entry::impl<traits::Read for entry::Tag>::default::read::<entry::Tag>` | ○ | ○ | ○ | 有 → 無 | `entry::run` → — | T 受信型・trait・義務の環境から impl 候補、既定または上書きの選択と A7 実体への辺。 |
| `review/trait-override/local/cfg` | `entry::impl<traits::Read for entry::Tag>::override::read::<entry::Tag>` | ○ | ○ | ○ | 無 → 有 | — → `entry::run` | T 受信型・trait・義務の環境から impl 候補、既定または上書きの選択と A7 実体への辺。 |
| `review/trait-override/intermediate/direct` | `middle::impl<traits::Read for middle::Tag>::default::read::<middle::Tag>` | ○ | ○ | ○ | 有 → 無 | `middle::run` → — | T 受信型・trait・義務の環境から impl 候補、既定または上書きの選択と A7 実体への辺。 |
| `review/trait-override/intermediate/direct` | `middle::impl<traits::Read for middle::Tag>::override::read::<middle::Tag>` | ○ | ○ | ○ | 無 → 有 | — → `middle::run` | T 受信型・trait・義務の環境から impl 候補、既定または上書きの選択と A7 実体への辺。 |
| `review/trait-override-removal/local/direct` | `entry::impl<traits::Read for entry::Tag>::default::read::<entry::Tag>` | ○ | ○ | ○ | 無 → 有 | — → `entry::run` | T 受信型・trait・義務の環境から impl 候補、既定または上書きの選択と A7 実体への辺。 |
| `review/trait-override-same-crate/local/direct` | `entry::impl<entry::Read for entry::Tag>::override::read::<entry::Tag>` | ○ | ○ | ○ | 無 → 有 | — → `entry::main` | T 受信型・trait・義務の環境から impl 候補、既定または上書きの選択と A7 実体への辺。 |
| `review/glob-rename-shadow/local/direct` | `dep::original::read` | ○ | ○ | ○ | 有 → 無 | `entry::main` → — | G 名前空間付きの名前から glob 候補または遮蔽する明示名への辺。提案版の候補集合と到達差が未投影。 |
| `review/glob-rename-shadow/local/direct` | `entry::pick` | ○ | ○ | ○ | 無 → 有 | — → `entry::main` | G 名前空間付きの名前から glob 候補または遮蔽する明示名への辺。提案版の候補集合と到達差が未投影。 |
| `review/glob-shadow/local/direct` | `dep::pick` | ○ | ○ | ○ | 有 → 無 | `entry::main` → — | G 名前空間付きの名前から glob 候補または遮蔽する明示名への辺。提案版の候補集合と到達差が未投影。 |
| `review/glob-shadow/local/direct` | `entry::pick` | ○ | ○ | ○ | 無 → 有 | — → `entry::main` | G 名前空間付きの名前から glob 候補または遮蔽する明示名への辺。提案版の候補集合と到達差が未投影。 |
| `review/glob-shadow/local/cfg` | `dep::pick` | ○ | ○ | ○ | 有 → 無 | `entry::main` → — | G 名前空間付きの名前から glob 候補または遮蔽する明示名への辺。提案版の候補集合と到達差が未投影。 |
| `review/glob-shadow/local/cfg` | `entry::pick` | ○ | ○ | ○ | 無 → 有 | — → `entry::main` | G 名前空間付きの名前から glob 候補または遮蔽する明示名への辺。提案版の候補集合と到達差が未投影。 |
| `review/raw-inherent/local/direct` | `entry::impl<entry::Tag>::try` | ○ | ○ | ○ | 無 → 有 | — → `entry::main` | I 受信型から inherent 候補集合への辺。候補優先順位の切替えによる新旧の実体を未投影。 |
| `review/inherent/local/cfg` | `entry::impl<entry::Tag>::try` | ○ | ○ | ○ | 無 → 有 | — → `entry::main` | I 受信型から inherent 候補集合への辺。候補優先順位の切替えによる新旧の実体を未投影。 |
| `review/signature-impl-selection/local/direct` | `entry::impl<entry::Read for entry::Second>::override::read::<entry::Second>` | ○ | ○ | ○ | 無 → 有 | — → `entry::main` | A `make` の戻り型が `First` から `Second` に変わり、呼び出し側の受信型から別の trait impl と A7 実体を選ぶ辺。 |
| `matrix/impl/local/direct` | `entry::impl<entry::Tag>::read` | ○ | ○ | ○ | 無 → 有 | — → `entry::main` | I 受信型から inherent 候補集合への辺。候補優先順位の切替えによる新旧の実体を未投影。 |
| `matrix/impl/local/cfg` | `entry::selected::impl<entry::selected::Tag>::read` | ○ | ○ | ○ | 無 → 有 | — → `entry::selected::run` | I 受信型から inherent 候補集合への辺。候補優先順位の切替えによる新旧の実体を未投影。 |
| `matrix/impl/local/macro` | `entry::impl<entry::Tag>::read` | ○ | ○ | ○ | 無 → 有 | — → `entry::main` | I 受信型から inherent 候補集合への辺。候補優先順位の切替えによる新旧の実体を未投影。 |
| `matrix/impl/dependency/direct` | `dep::impl<dep::Tag>::read` | ○ | ○ | ○ | 無 → 有 | — → `dep::invoke` | I 受信型から inherent 候補集合への辺。候補優先順位の切替えによる新旧の実体を未投影。 |
| `matrix/impl/dependency/cfg` | `dep::selected::impl<dep::selected::Tag>::read` | ○ | ○ | ○ | 無 → 有 | — → `dep::selected::run` | I 受信型から inherent 候補集合への辺。候補優先順位の切替えによる新旧の実体を未投影。 |
| `matrix/impl/dependency/macro` | `dep::impl<dep::Tag>::read` | ○ | ○ | ○ | 無 → 有 | — → `dep::invoke` | I 受信型から inherent 候補集合への辺。候補優先順位の切替えによる新旧の実体を未投影。 |
| `matrix/impl/intermediate/direct` | `middle::impl<middle::Tag>::read` | ○ | ○ | ○ | 無 → 有 | — → `middle::invoke` | I 受信型から inherent 候補集合への辺。候補優先順位の切替えによる新旧の実体を未投影。 |
| `matrix/impl/intermediate/cfg` | `middle::selected::impl<middle::selected::Tag>::read` | ○ | ○ | ○ | 無 → 有 | — → `middle::selected::run` | I 受信型から inherent 候補集合への辺。候補優先順位の切替えによる新旧の実体を未投影。 |
| `matrix/impl/intermediate/macro` | `middle::impl<middle::Tag>::read` | ○ | ○ | ○ | 無 → 有 | — → `middle::invoke` | I 受信型から inherent 候補集合への辺。候補優先順位の切替えによる新旧の実体を未投影。 |
| `matrix/trait-override/local/direct` | `entry::impl<entry::Read for entry::Tag>::override::read::<entry::Tag>` | ○ | ○ | ○ | 無 → 有 | — → `entry::main` | T 受信型・trait・義務の環境から impl 候補、既定または上書きの選択と A7 実体への辺。 |
| `matrix/trait-override/local/cfg` | `entry::selected::impl<entry::selected::Read for entry::selected::Tag>::override::read::<entry::selected::Tag>` | ○ | ○ | ○ | 無 → 有 | — → `entry::selected::run` | T 受信型・trait・義務の環境から impl 候補、既定または上書きの選択と A7 実体への辺。 |
| `matrix/trait-override/local/macro` | `entry::impl<entry::Read for entry::Tag>::override::read::<entry::Tag>` | ○ | ○ | ○ | 無 → 有 | — → `entry::main` | T 受信型・trait・義務の環境から impl 候補、既定または上書きの選択と A7 実体への辺。 |
| `matrix/trait-override/dependency/direct` | `dep::impl<dep::Read for dep::Tag>::override::read::<dep::Tag>` | ○ | ○ | ○ | 無 → 有 | — → `dep::invoke` | T 受信型・trait・義務の環境から impl 候補、既定または上書きの選択と A7 実体への辺。 |
| `matrix/trait-override/dependency/cfg` | `dep::selected::impl<dep::selected::Read for dep::selected::Tag>::override::read::<dep::selected::Tag>` | ○ | ○ | ○ | 無 → 有 | — → `dep::selected::run` | T 受信型・trait・義務の環境から impl 候補、既定または上書きの選択と A7 実体への辺。 |
| `matrix/trait-override/dependency/macro` | `dep::impl<dep::Read for dep::Tag>::override::read::<dep::Tag>` | ○ | ○ | ○ | 無 → 有 | — → `dep::invoke` | T 受信型・trait・義務の環境から impl 候補、既定または上書きの選択と A7 実体への辺。 |
| `matrix/trait-override/intermediate/direct` | `middle::impl<middle::Read for middle::Tag>::override::read::<middle::Tag>` | ○ | ○ | ○ | 無 → 有 | — → `middle::invoke` | T 受信型・trait・義務の環境から impl 候補、既定または上書きの選択と A7 実体への辺。 |
| `matrix/trait-override/intermediate/cfg` | `middle::selected::impl<middle::selected::Read for middle::selected::Tag>::override::read::<middle::selected::Tag>` | ○ | ○ | ○ | 無 → 有 | — → `middle::selected::run` | T 受信型・trait・義務の環境から impl 候補、既定または上書きの選択と A7 実体への辺。 |
| `matrix/trait-override/intermediate/macro` | `middle::impl<middle::Read for middle::Tag>::override::read::<middle::Tag>` | ○ | ○ | ○ | 無 → 有 | — → `middle::invoke` | T 受信型・trait・義務の環境から impl 候補、既定または上書きの選択と A7 実体への辺。 |
| `matrix/use/local/direct` | `entry::b::read` | ○ | ○ | ○ | 無 → 有 | — → `entry::main` | U 名前空間付きの別名から明示 import の転送先への辺。提案版の LookupBinding の値が未投影。 |
| `matrix/use/local/cfg` | `entry::selected::b::read` | ○ | ○ | ○ | 無 → 有 | — → `entry::selected::run` | U 名前空間付きの別名から明示 import の転送先への辺。提案版の LookupBinding の値が未投影。 |
| `matrix/use/local/macro` | `entry::b::read` | ○ | ○ | ○ | 無 → 有 | — → `entry::main` | U 名前空間付きの別名から明示 import の転送先への辺。提案版の LookupBinding の値が未投影。 |
| `matrix/use/dependency/direct` | `dep::b::read` | ○ | ○ | ○ | 無 → 有 | — → `dep::invoke` | U 名前空間付きの別名から明示 import の転送先への辺。提案版の LookupBinding の値が未投影。 |
| `matrix/use/dependency/cfg` | `dep::selected::b::read` | ○ | ○ | ○ | 無 → 有 | — → `dep::selected::run` | U 名前空間付きの別名から明示 import の転送先への辺。提案版の LookupBinding の値が未投影。 |
| `matrix/use/dependency/macro` | `dep::b::read` | ○ | ○ | ○ | 無 → 有 | — → `dep::invoke` | U 名前空間付きの別名から明示 import の転送先への辺。提案版の LookupBinding の値が未投影。 |
| `matrix/use/intermediate/direct` | `middle::b::read` | ○ | ○ | ○ | 無 → 有 | — → `middle::invoke` | U 名前空間付きの別名から明示 import の転送先への辺。提案版の LookupBinding の値が未投影。 |
| `matrix/use/intermediate/cfg` | `middle::selected::b::read` | ○ | ○ | ○ | 無 → 有 | — → `middle::selected::run` | U 名前空間付きの別名から明示 import の転送先への辺。提案版の LookupBinding の値が未投影。 |
| `matrix/use/intermediate/macro` | `middle::b::read` | ○ | ○ | ○ | 無 → 有 | — → `middle::invoke` | U 名前空間付きの別名から明示 import の転送先への辺。提案版の LookupBinding の値が未投影。 |
| `matrix/glob/local/direct` | `entry::b::read` | ○ | ○ | ○ | 無 → 有 | — → `entry::main` | G 名前空間付きの名前から glob 候補または遮蔽する明示名への辺。提案版の候補集合と到達差が未投影。 |
| `matrix/glob/local/cfg` | `entry::selected::b::read` | ○ | ○ | ○ | 無 → 有 | — → `entry::selected::run` | G 名前空間付きの名前から glob 候補または遮蔽する明示名への辺。提案版の候補集合と到達差が未投影。 |
| `matrix/glob/local/macro` | `entry::b::read` | ○ | ○ | ○ | 無 → 有 | — → `entry::main` | G 名前空間付きの名前から glob 候補または遮蔽する明示名への辺。提案版の候補集合と到達差が未投影。 |
| `matrix/glob/dependency/direct` | `dep::b::read` | ○ | ○ | ○ | 無 → 有 | — → `dep::invoke` | G 名前空間付きの名前から glob 候補または遮蔽する明示名への辺。提案版の候補集合と到達差が未投影。 |
| `matrix/glob/dependency/cfg` | `dep::selected::b::read` | ○ | ○ | ○ | 無 → 有 | — → `dep::selected::run` | G 名前空間付きの名前から glob 候補または遮蔽する明示名への辺。提案版の候補集合と到達差が未投影。 |
| `matrix/glob/dependency/macro` | `dep::b::read` | ○ | ○ | ○ | 無 → 有 | — → `dep::invoke` | G 名前空間付きの名前から glob 候補または遮蔽する明示名への辺。提案版の候補集合と到達差が未投影。 |
| `matrix/glob/intermediate/direct` | `middle::b::read` | ○ | ○ | ○ | 無 → 有 | — → `middle::invoke` | G 名前空間付きの名前から glob 候補または遮蔽する明示名への辺。提案版の候補集合と到達差が未投影。 |
| `matrix/glob/intermediate/cfg` | `middle::selected::b::read` | ○ | ○ | ○ | 無 → 有 | — → `middle::selected::run` | G 名前空間付きの名前から glob 候補または遮蔽する明示名への辺。提案版の候補集合と到達差が未投影。 |
| `matrix/glob/intermediate/macro` | `middle::b::read` | ○ | ○ | ○ | 無 → 有 | — → `middle::invoke` | G 名前空間付きの名前から glob 候補または遮蔽する明示名への辺。提案版の候補集合と到達差が未投影。 |
| `matrix/dependency-version/dependency/direct` | `v2::value` | ○ | ○ | ○ | 無 → 有 | — → `dep::invoke` | D 外部クレート別名から現行の依存キー、公開名を経て呼出先に至る辺。 |
| `matrix/dependency-version/intermediate/direct` | `v2::value` | ○ | ○ | ○ | 無 → 有 | — → `middle::invoke` | D 外部クレート別名から現行の依存キー、公開名を経て呼出先に至る辺。 |
| `specialization/concrete/local/direct` | `entry::impl<entry::W<bool>>::get` | ○ | ○ | ○ | 無 → 有 | — → `entry::main` | S 受信型の具象引数・置換から選択された宣言と A7 実体への辺。旧実体の読取列だけでは提案版の置換を得られない。 |
| `specialization/concrete/local/coexist` | `entry::impl<entry::W<bool>>::get` | ○ | ○ | ○ | 無 → 有 | — → `entry::main` | S 受信型の具象引数・置換から選択された宣言と A7 実体への辺。旧実体の読取列だけでは提案版の置換を得られない。 |
| `specialization/concrete/local/alias` | `entry::impl<entry::W<bool>>::get` | ○ | ○ | ○ | 無 → 有 | — → `entry::main` | S 受信型の具象引数・置換から選択された宣言と A7 実体への辺。旧実体の読取列だけでは提案版の置換を得られない。 |
| `specialization/concrete/dependency/direct` | `dep::impl<dep::W<bool>>::get` | ○ | ○ | ○ | 無 → 有 | — → `entry::main` | S 受信型の具象引数・置換から選択された宣言と A7 実体への辺。旧実体の読取列だけでは提案版の置換を得られない。 |
| `specialization/concrete/dependency/direct` | `dep::impl<dep::W<i32>>::get` | ○ | ○ | ○ | 有 → 無 | `entry::main` → — | S 受信型の具象引数・置換から選択された宣言と A7 実体への辺。旧実体の読取列だけでは提案版の置換を得られない。 |
| `specialization/concrete/dependency/coexist` | `dep::impl<dep::W<bool>>::get` | ○ | ○ | ○ | 無 → 有 | — → `entry::main` | S 受信型の具象引数・置換から選択された宣言と A7 実体への辺。旧実体の読取列だけでは提案版の置換を得られない。 |
| `specialization/concrete/dependency/coexist` | `dep::impl<dep::W<i32>>::get` | — | ○ | — | 有 → 有 | `entry::main` → `entry::main` | O 未使用になった呼び出しと残存する機械コード参照の間の辺。型付きの呼び出しは残るが、リンク対象の object は消失。 |
| `specialization/concrete/dependency/alias` | `dep::impl<dep::W<bool>>::get` | ○ | ○ | ○ | 無 → 有 | — → `entry::main` | S 受信型の具象引数・置換から選択された宣言と A7 実体への辺。旧実体の読取列だけでは提案版の置換を得られない。 |
| `specialization/concrete/dependency/alias` | `dep::impl<dep::W<i32>>::get` | ○ | ○ | ○ | 有 → 無 | `entry::main` → — | S 受信型の具象引数・置換から選択された宣言と A7 実体への辺。旧実体の読取列だけでは提案版の置換を得られない。 |
| `artifact-request/concrete/other` | `entry::impl<entry::W<bool>>::get` | ○ | ○ | ○ | 無 → 有 | — → `entry::other` | R 成果物の根から、要求後に初めて到達する特殊化実体への A7 要求辺。 |
| `artifact-request/concrete/app` | `entry::impl<entry::W<bool>>::get` | ○ | ○ | ○ | 無 → 有 | — → `entry::other` | R 成果物の根から、要求後に初めて到達する特殊化実体への A7 要求辺。 |
| `specialization/partial/local/direct` | `entry::impl<entry::P<$0,bool>>::get::<bool>` | ○ | ○ | ○ | 無 → 有 | — → `entry::main` | S 受信型の具象引数・置換から選択された宣言と A7 実体への辺。旧実体の読取列だけでは提案版の置換を得られない。 |
| `specialization/partial/local/coexist` | `entry::impl<entry::P<$0,bool>>::get::<bool>` | ○ | ○ | ○ | 無 → 有 | — → `entry::main` | S 受信型の具象引数・置換から選択された宣言と A7 実体への辺。旧実体の読取列だけでは提案版の置換を得られない。 |
| `specialization/partial/local/alias` | `entry::impl<entry::P<$0,bool>>::get::<bool>` | ○ | ○ | ○ | 無 → 有 | — → `entry::main` | S 受信型の具象引数・置換から選択された宣言と A7 実体への辺。旧実体の読取列だけでは提案版の置換を得られない。 |
| `specialization/partial/dependency/direct` | `dep::impl<dep::P<$0,bool>>::get::<bool>` | ○ | ○ | ○ | 無 → 有 | — → `entry::main` | S 受信型の具象引数・置換から選択された宣言と A7 実体への辺。旧実体の読取列だけでは提案版の置換を得られない。 |
| `specialization/partial/dependency/direct` | `dep::impl<dep::P<$0,i32>>::get::<bool>` | ○ | ○ | ○ | 有 → 無 | `entry::main` → — | S 受信型の具象引数・置換から選択された宣言と A7 実体への辺。旧実体の読取列だけでは提案版の置換を得られない。 |
| `specialization/partial/dependency/coexist` | `dep::impl<dep::P<$0,bool>>::get::<bool>` | ○ | ○ | ○ | 無 → 有 | — → `entry::main` | S 受信型の具象引数・置換から選択された宣言と A7 実体への辺。旧実体の読取列だけでは提案版の置換を得られない。 |
| `specialization/partial/dependency/coexist` | `dep::impl<dep::P<$0,i32>>::get::<bool>` | — | ○ | — | 有 → 有 | `entry::main` → `entry::main` | O 未使用になった呼び出しと残存する機械コード参照の間の辺。型付きの呼び出しは残るが、リンク対象の object は消失。 |
| `specialization/partial/dependency/alias` | `dep::impl<dep::P<$0,bool>>::get::<bool>` | ○ | ○ | ○ | 無 → 有 | — → `entry::main` | S 受信型の具象引数・置換から選択された宣言と A7 実体への辺。旧実体の読取列だけでは提案版の置換を得られない。 |
| `specialization/partial/dependency/alias` | `dep::impl<dep::P<$0,i32>>::get::<bool>` | ○ | ○ | ○ | 有 → 無 | `entry::main` → — | S 受信型の具象引数・置換から選択された宣言と A7 実体への辺。旧実体の読取列だけでは提案版の置換を得られない。 |
| `artifact-request/partial/other` | `entry::impl<entry::P<$0,bool>>::get::<bool>` | ○ | ○ | ○ | 無 → 有 | — → `entry::other` | R 成果物の根から、要求後に初めて到達する特殊化実体への A7 要求辺。 |
| `artifact-request/partial/app` | `entry::impl<entry::P<$0,bool>>::get::<bool>` | ○ | ○ | ○ | 無 → 有 | — → `entry::other` | R 成果物の根から、要求後に初めて到達する特殊化実体への A7 要求辺。 |
| `generic-substitution/inherent` | `entry::impl<entry::G<$0>>::get::<bool>` | ○ | ○ | ○ | 無 → 有 | — → `entry::main` | S 受信型の具象引数・置換から選択された宣言と A7 実体への辺。旧実体の読取列だけでは提案版の置換を得られない。 |
| `shared-region/call-edge/3` | `entry::shared16` | — | ○ | — | 有 → 有 | `entry::shared8` → `entry::shared8` | O 呼び出し辺の変化から A10 で個別 object を出すかどうかへの辺。型付き項目が残ったまま個別 object が追加された。 |
| `shared-region/call-edge/3` | `entry::shared2` | — | ○ | — | 有 → 有 | `entry::shared1` → `entry::shared1` | O 領域外の呼び出し・需要から、共有領域の object への辺。所属と項目入力は同じだが同一 object のバイト列が変化。 |
| `shared-region/call-edge/3` | `entry::shared4` | — | ○ | — | 有 → 有 | `entry::shared2` → `entry::shared2` | O 領域外の呼び出し・需要から、共有領域の object への辺。所属と項目入力は同じだが同一 object のバイト列が変化。 |
| `shared-region/call-edge/3` | `entry::shared8` | — | ○ | — | 有 → 有 | `entry::shared4` → `entry::shared4` | O 領域外の呼び出し・需要から、共有領域の object への辺。所属と項目入力は同じだが同一 object のバイト列が変化。 |
| `shared-region/call-edge/15` | `entry::shared13` | — | ○ | — | 有 → 有 | `entry::shared6` → `entry::shared6` | O 呼び出し辺の変化から、共有領域の分割と物理 object の所属へ至る辺。2点の別 object が1点に統合された。 |
| `shared-region/call-edge/15` | `entry::shared26` | — | ○ | — | 有 → 有 | `entry::shared13` → `entry::shared13` | O 呼び出し辺の変化から、共有領域の分割と物理 object の所属へ至る辺。2点の別 object が1点に統合された。 |

旧・新の直接読者は双方の独立冷間ビルドが記録した順方向の呼び出し辺を反転して得た。`—` は項目への直接の読者がないことを表す。要求の追加では、成果物の根も別に確認した。原因欄は、観測した辺のうち旧予測が新側で照合または投影できなかった箇所を示す。

## 項目入力に差がない object の8件

下表の所属は、冷間ビルドで同じ物理 object を割り当てられたシンボルの集合。同じ集合の行でも object のバイト列が変わった。共有領域の入力は所属だけで決まらず、領域外の呼び出しや成果物の根に応じた公開集合も読む。どの ELF セクションが変わったかは採点データに含まない。特殊化の2件では A6/A7 の呼び出しが残っていて、生成後に辿る参照集合から旧実体が外れた。領域の決定と機械コード側の参照集合は別の辺として扱う。 [共有領域の構成](../../../crates/laminaria-run/src/llvm_handoff/items/cluster.rs#L20) · [生成後の参照集合](../../../crates/laminaria-run/src/llvm_handoff/items/artifact.rs#L572)

| ケース | 項目 | 旧 object の所属 | 新 object の所属 |
| --- | --- | --- | --- |
| `specialization/concrete/dependency/coexist` | `dep::impl<dep::W<i32>>::get` | `dep::impl<dep::W<i32>>::get` | — |
| `specialization/partial/dependency/coexist` | `dep::impl<dep::P<$0,i32>>::get::<bool>` | `dep::impl<dep::P<$0,i32>>::get::<bool>` | — |
| `shared-region/call-edge/3` | `entry::shared16` | — | `entry::shared16` |
| `shared-region/call-edge/3` | `entry::shared2` | `entry::shared2`、`entry::shared4`、`entry::shared8` | `entry::shared2`、`entry::shared4`、`entry::shared8` |
| `shared-region/call-edge/3` | `entry::shared4` | `entry::shared2`、`entry::shared4`、`entry::shared8` | `entry::shared2`、`entry::shared4`、`entry::shared8` |
| `shared-region/call-edge/3` | `entry::shared8` | `entry::shared2`、`entry::shared4`、`entry::shared8` | `entry::shared2`、`entry::shared4`、`entry::shared8` |
| `shared-region/call-edge/15` | `entry::shared13` | `entry::shared13` | `entry::shared13`、`entry::shared26` |
| `shared-region/call-edge/15` | `entry::shared26` | `entry::shared26` | `entry::shared13`、`entry::shared26` |

再現には `LAMINARIA_STEP29C_QUERY_REPORT=1` と `LAMINARIA_STEP29C_QUERY_WITNESSES=1` を指定して `step29c_edit_impact_against_clean_build` を実行する。予測には渡さない独立した冷間ビルドから、A6/A7 の到達と読者、A9 の入力および object の所属とバイト列を照合する。
