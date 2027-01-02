# Step 2.9c のネイティブ作業単位とその読者

目的は、公開の影響問い合わせが、前回の A6/A7 共有グラフと発行済み A9 の配置から、変わりうるネイティブ作業単位を判定することである。編集後の型推論や生成計画は問い合わせの入力にしない。分割自体の変更は、増分と独立冷間の両方で同じ規則から決める。

第32ターンの同一182ケースでは、object の所属項目の過剰予測は3,497件だった。呼び出し辺を変更した成果物の型付き到達集合全体への展開が1,465件、共有生成元が868件、旧 object への同居が798件を占めた。型付き到達集合には結果投影や生成元共有によってネイティブ定義が残らなかった項目も含まれる。

| 観測したケース | 実際の入力差と配置差 |
| --- | --- |
| `shared-region/call-edge/3` | `shared8` のネイティブ参照は共有生成元 `shared13` から `shared16` へ切り替わる。旧 object の `shared2, shared4, shared8` の所属は同じでも実体は変わる。 |
| `shared-region/call-edge/15` | `shared13` と `shared26` のネイティブ参照は同じだが、別 object から同居へ変化する。 |
| `shared-region/terminal-body/255` | 編集した末端だけの object が変わる。末端を呼ぶ旧領域まで再生成を予測したため、余分な所属項目が出た。 |

固定版 rustc は、項目の characteristic definition と変動性から CGU のホームを選ぶ。インライン候補は usage map をたどって各 CGU に内部コピーし、別のルートを経由する一般の呼び出しには展開しない。結合する CGU の名前は、元の名前をソートして作る。再利用には前回の work product と、その CGU の green な依存ノードが必要になる。[ホームとコピーの割り当て](https://github.com/rust-lang/rust/blob/48a229ceaefd4985c50990b14116b6d856af0985/compiler/rustc_monomorphize/src/partitioning.rs#L215-L290) · [CGU 名](https://github.com/rust-lang/rust/blob/48a229ceaefd4985c50990b14116b6d856af0985/compiler/rustc_monomorphize/src/partitioning.rs#L633-L677) · [結合名](https://github.com/rust-lang/rust/blob/48a229ceaefd4985c50990b14116b6d856af0985/compiler/rustc_monomorphize/src/partitioning.rs#L387-L426) · [再利用判定](https://github.com/rust-lang/rust/blob/48a229ceaefd4985c50990b14116b6d856af0985/compiler/rustc_codegen_ssa/src/base.rs#L1058-L1099)

共有グラフで同じ処理を行うには、物理バイトが偶然一致した object、同一 LLVM モジュールに入れた定義、生成元を共有する名前、別作業単位へコピーした本文を区別する。参照先の ABI とコピーした本文も別の入力である。発行時に実体を生成した名前、投影後の呼び出し、生成元の割り当て、転送本文と LLVM の戻り値証明の読者を記録する。問い合わせでは旧ネイティブの読者をたどり、定義が別の共有生成元に切り替わりうるときは対応する論理名を確かめる。

コンパクト領域の隣接併合は呼び出し元の数で境界が動く。値を返す投影済み定義のホームには完全な識別子を使い、副作用だけの定義は宣言元と同じリンク需要を持つ集合に割り当てる。呼び出し元の数は割り当ての入力から外す。各定義を個別に置く試行と固定2分割の試行は、共有領域の評価で実行ファイルの割当が12,288 Bになった。大きい領域の同居は現在のサイズ最適化に用いている。インライン化のためのクレート単位の複製は、共有インスタンスの単一所有と衝突するため採らない。

呼び出し辺の変更では、以前は結果を捨てていた呼び出しが値を返す場合がある。変更した呼び出し先から、旧本文が結果を読む辺だけをたどる。値が新しく必要ならその定義が候補になり、その定義から参照される旧生成元の公開境界も確認する。ABI と参照先の名前を保つ末端のリテラル引数の編集では、旧端末の内容だけが変わる。A12 が論理名を新しい実装に束縛するため、呼び出し側の object は同じ名前を参照する。

比較では第32ターンと同じ182ケースを採点する。公開問い合わせの出力を冷間ビルドの object バイトと完全な識別子で照合し、変更検知、公開の影響予測、型付き生成計画の差分を別々に出す。確認した配置と、編集後の型情報がなければ解けない共有生成元の切り替えは分けて記録する。

400項目の共有グラフで呼び出し辺を変更した4例では、object の予測対象は、それぞれ402項目から43・29・28・26項目へ減り、取りこぼしは0件だった。実行ファイルの最大割当は4例とも8,192 Bだった。実際に LLVM へ渡し直した定義は旧版の13・8・7・5項目から20・20・19・17項目に増えた。宣言元の共有作業単位で、公開するシンボルや本文が変わると同じ単位を再生成するためである。問い合わせの精度向上は、LLVM の作業量の削減を示すものではない。

## 実際の LLVM 再入力を減らす設計

第34ターンで増えた再入力41件の内訳は、呼び出し辺の4例で計43件増、副作用追加の1例で2件減である。呼び出し辺が変わると結果を読む鎖上で実体が変わり、残りの効果専用の定義も大きなホームと同じ A10 キーを持つため再入力された。分割の評価では、実際の再入力件数と、バイト列の変化から求めた影響集合を独立に見る。

| rustc 48a229c の参照箇所 | LAMINARIA への適用 | 管理する状態と副作用 |
| --- | --- | --- |
| `partitioning.rs:215–290` | `cluster::shared_regions` がホームを選び、`place_compact_home` が同じホーム内の使用辺から短い取り込み範囲を決める。複数の読者を持つ提供側は独立した作業単位の根にする。境界をまたぐ既存の私有コピーは `normalize_forwarders` と LLVM の戻り値証明で作り、読者を記録する。 | 割り当ては共有グラフから作るメモリ内の表。公開済みのコピーと読者は `ObjectPartition` に置く。単相化の所有権は A7 にある。 |
| `partitioning.rs:387–426` | `cluster::shared_regions` が構成員をソートし、`Job::shared_region` が公開境界を作業単位のキーに加える。 | キーには A9 入力の指紋も入る。分割中の状態はメモリ内の表にある。 |
| `partitioning.rs:633–677` | `cluster::shared_regions` は宣言の完全な識別子から所属を引き、同じ成果物集合を持つ定義を値 ABI と作用 ABI に分ける。 | rustc の `TyCtxt` や DefId の代わりに LAMINARIA の共有グラフ上の名前を使う。 |
| `base.rs:1058–1099` | `Job::new`、`Job::shared_region` と `ItemHandoff::compile` が、LLVM 設定・構成員の A9 入力・公開境界を入れたアクションの既存 work product を再利用する。 | object の読み書きは LAMINARIA の CAS に閉じる。発行済みの割り当ては共有グラフ側の `ObjectPartition` に載る。 |

同じホーム内で強連結成分を作り、ホーム内の読者が一つだけの成分を、その読者の作業単位に取り込む。長い鎖は共有境界から測った深さで区切る。上流側の読者が変わった場合も下流の同じ鎖を再利用できる。全員が公開を必要とする候補ホームは個別に発行する。`plan_shared_jobs` はこの候補も共有グラフに記録し、`place_object_impact` は旧生成元の需要が変わるときにその候補を読む。例えば節点15は旧作用実装 `shared26` への外部の辺を失い、`shared13` と `shared26` の同居が可能になる。rustc の使用辺をたどる考え方を、LAMINARIA の A9 の単一所有と既存の私有コピーに適用した。深さの区切りと候補ホームの受領書は LAMINARIA の処理である。

A9 入力は発行前の基本投影で読み取った本文、呼び出し先の署名と配置で決まる。成果物への到達や最終的な共有生成元は別の影響である。下表では、公開問い合わせの前回ログから、A9 に含まれたが独立冷間ビルドの A9 入力が一致した例を抜き出した。同じ項目に複数の経路があるときは、記録から復元できた経路を一つ示す。

`namespace::scalar_signature` は、普通の関数の引数と戻り値の構文、型名前空間での解決結果を、発行済みの A6/A7 の型と照合する。組み込みスカラーと unit に限定する。`predict` は ABI が一致した起点から A9 のために呼び出し鎖全体をたどる経路を打ち切る。基本投影が本文を読む局所初期化の呼び出しは、直接の読者を予測に残す。署名を確定できない起点、sysroot の変更、新規実体の候補には保守的な経路を使う。成果物の到達性と、記録済みのネイティブ本文コピーをたどる経路はこの判定と独立している。

| 編集 | ケース | 過剰に予測した項目 | 前回の共有グラフで追跡した経路 |
| --- | --- | --- | --- |
| 本体 | `body-expression` | `entry::main` | ソース本文またはヘッダーの差。`entry::leaf` → `entry::main` |
| 本体 | `generic-body` | `entry::second` | ソース本文またはヘッダーの差。`entry::answer::<i32>` → `entry::second` |
| 本体 | `matrix/body/local/cfg` | `entry::selected::run` | 所有元スコープを一括で種にした。`entry::selected::leaf` → `entry::selected::run` |
| シグネチャ | `type-annotation` | `entry::main` | ソース本文またはヘッダーの差。`entry::main` |
| シグネチャ | `review/raw-parameters/dependency/direct` | `dep::invoke` | 宣言変更を読むと判断した。`dep::invoke` |
| シグネチャ | `matrix/signature/local/cfg` | `entry::selected::run` | 所有元スコープを一括で種にした。`entry::selected::run` |
| 可視性 | `matrix/visibility/local/cfg` | `entry::main` | 所有元スコープを一括で種にした。`entry::selected::m::read` → `entry::selected::m::relay` → `entry::selected::run` → `entry::main` |
| 可視性 | `matrix/visibility/local/cfg` | `entry::selected::m::read` | 所有元スコープを一括で種にした。`entry::selected::m::read` |
| 可視性 | `matrix/visibility/local/cfg` | `entry::selected::m::relay` | 所有元スコープを一括で種にした。`entry::selected::m::read` → `entry::selected::m::relay` |
| impl | `matrix/impl/local/cfg` | `entry::main` | 所有元スコープを一括で種にした。`entry::selected::run` → `entry::main` |
| impl | `matrix/impl/dependency/cfg` | `dep::invoke` | 所有元スコープを一括で種にした。`dep::selected::run` → `dep::invoke` |
| impl | `matrix/impl/intermediate/cfg` | `middle::invoke` | 所有元スコープを一括で種にした。`middle::selected::run` → `middle::invoke` |
| trait の既定本体 | `matrix/trait-default/local/direct` | `entry::main` | ソース本文またはヘッダーの差。`entry::impl<entry::Read for entry::Tag>::default::read::<entry::Tag>` → `entry::main` |
| trait の既定本体 | `matrix/trait-default/local/cfg` | `entry::selected::run` | 所有元スコープを一括で種にした。`entry::selected::run` |
| trait の既定本体 | `matrix/trait-default/dependency/direct` | `dep::invoke` | ソース本文またはヘッダーの差。`dep::impl<dep::Read for dep::Tag>::default::read::<dep::Tag>` → `dep::invoke` |
| trait の上書き・メソッド追加 | `trait-impl-add` | `entry::impl<entry::Read for entry::Tag>::default::read::<entry::Tag>` | 旧呼び出しまたは新しい型依存候補。`entry::impl<entry::Read for entry::Tag>::default::read::<entry::Tag>` |
| trait の上書き・メソッド追加 | `trait-impl-add` | `entry::impl<entry::Tag>::read` | 所有元スコープを一括で種にした。`entry::impl<entry::Tag>::read` |
| trait の上書き・メソッド追加 | `trait-impl-add` | `entry::main` | 所有元スコープを一括で種にした。`entry::main` |
| use | `matrix/use/local/cfg` | `entry::main` | 提案版の呼び出し辺の差。`entry::selected::run` → `entry::main` |
| use | `matrix/use/dependency/cfg` | `dep::invoke` | 提案版の呼び出し辺の差。`dep::selected::run` → `dep::invoke` |
| use | `matrix/use/intermediate/cfg` | `middle::invoke` | 提案版の呼び出し辺の差。`middle::selected::run` → `middle::invoke` |
| glob | `matrix/glob/local/cfg` | `entry::main` | 提案版の呼び出し辺の差。`entry::selected::run` → `entry::main` |
| glob | `matrix/glob/dependency/cfg` | `dep::invoke` | 提案版の呼び出し辺の差。`dep::selected::run` → `dep::invoke` |
| glob | `matrix/glob/intermediate/cfg` | `middle::invoke` | 提案版の呼び出し辺の差。`middle::selected::run` → `middle::invoke` |
| マクロ | `macro-generated-definition` | `entry::main` | 所有元スコープを一括で種にした。`entry::f` → `entry::main` |
| マクロ | `matrix/macro/local/cfg` | `entry::selected::run` | 所有元スコープを一括で種にした。`entry::selected::read` → `entry::selected::run` |
| マクロ | `matrix/macro/dependency/direct` | `dep::invoke` | 所有元スコープを一括で種にした。`dep::read` → `dep::invoke` |
| cfg・feature | `cfg` | `entry::main` | 所有元スコープを一括で種にした。`entry::selected` → `entry::main` |
| cfg・feature | `matrix/cfg-feature/local/cfg` | `entry::selected::run` | 所有元スコープを一括で種にした。`entry::selected::read` → `entry::selected::run` |
| cfg・feature | `matrix/cfg-feature/dependency/direct` | `dep::invoke` | 所有元スコープを一括で種にした。`dep::read` → `dep::invoke` |
| 依存の版 | `matrix/dependency-version/dependency/direct` | `entry::main` | 提案版の呼び出し辺の差。`dep::invoke` → `entry::main` |
| 型配置 | `struct-field` | `entry::consume` | 所有元スコープを一括で種にした。`entry::consume` |
| 型配置 | `struct-field` | `entry::main` | 所有元スコープを一括で種にした。`entry::main` |
| sysroot | `sysroot-edit` | `apart::main` | 所有元スコープを一括で種にした。`apart::main` |
| sysroot | `sysroot-edit` | `entry::main` | 所有元スコープを一括で種にした。`entry::main` |
| sysroot | `sysroot-edit` | `entry::neighbor::unaffected` | 所有元スコープを一括で種にした。`entry::neighbor::unaffected` |
| 無変更 | — | — | A9 の過剰なし |
| 特殊化 impl | `specialization/concrete/local/coexist` | `entry::impl<entry::W<i32>>::get` | ソース本文またはヘッダーの差。`entry::impl<entry::W<i32>>::get` |
| 特殊化 impl | `specialization/concrete/dependency/coexist` | `dep::impl<dep::W<i32>>::get` | 旧呼び出しまたは新しい型依存候補。`dep::impl<dep::W<i32>>::get` |
| 特殊化 impl | `specialization/partial/local/direct` | `entry::impl<entry::P<$0,bool>>::get::<i32>` | 旧呼び出しまたは新しい型依存候補。`entry::impl<entry::P<$0,bool>>::get::<i32>` |
| 汎用 impl の具象引数 | — | — | A9 の過剰なし |
| 無編集の成果物要求切り替え | `artifact-request/partial/other` | `entry::impl<entry::P<$0,bool>>::get::<i32>` | 旧呼び出しまたは新しい型依存候補。`entry::impl<entry::P<$0,bool>>::get::<i32>` |
| 無編集の成果物要求切り替え | `artifact-request/partial/other` | `entry::impl<entry::P<$0,i32>>::get::<i32>` | 旧呼び出しまたは新しい型依存候補。`entry::impl<entry::P<$0,i32>>::get::<i32>` |
