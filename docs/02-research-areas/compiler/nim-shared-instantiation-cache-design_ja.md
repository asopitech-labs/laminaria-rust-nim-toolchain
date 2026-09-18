# Nim側`NimBuildInvocation`境界を越えた共有インスタンス化キャッシュの設計

追跡issue: [#84](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/84)。issue #83（フットプリント削減設計、対策4）から切り出された設計issue。

## 位置づけ：issue #67への従属

issue #84の本文は開票後に訂正されており、本設計が扱う「`NimBuildInvocation`境界を越えて生存する状態」は、issue #67「Rust IRを状態として持ち続けることは実現可能か」が実現可能性を検証している対象そのものである（[issue #84自身のコメント](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/84#issuecomment-5724711373)）。したがって本設計は**キャッシュキー設計・物理配置・無効化条件の整理に留め、採用（実装着手）の是非はissue #67の状態保持実現可能性検証の結論に従属する**。issue #67が「一定条件下でのみ省エネになる」という結論を出した場合はその条件を本設計へ反映し、「実現可能ではない」という結論が出た場合は本issue自体を「毎回再計算するが計算順序だけを最適化する」方針へ転換する必要がある。

さらにissue #84自身の追記コメントにより、本キャッシュの本質的な価値は**ディスク削減ではなくCPU削減**（キャッシュヒット時に単相化処理自体をスキップできること）であることが確定している。これはissue #67が検証する「状態保持コストが無効化/照合コストを上回らないか」と同じ形の問いであり、キャッシュヒット判定自体のコスト（ハッシュ照合）が、スキップできる単相化処理のコストを上回らないことが、この設計が実際に成立するための前提条件になる。

## Nimコンパイラ自身の実装史からの教訓

issue #84の調査により、Nimコンパイラ本体は過去に同種の状態保持機構（`compiler/ccgmerge_unused.nim`、生成済みCファイルのold/newセクション部分マージ）を実装していたが、現在は完全に放棄されている（Nim公式リポジトリのコミット`6c1c8f51b38c9bc570a70ec8d2836b823d3584cc`で参照が削除され、RFC #46「Incremental Compilation」のAST replay方式に完全に置き換えられたことを一次資料で確認済み）。

この実装史が示す教訓は具体的：**Cファイル（バックエンド最終成果物）レベルでの部分マージという低レベルすぎる粒度は実装難易度が高く放棄され、AST/意味解析レベル（`NimInstantiationKey`相当）での「変更検知→丸ごと再生成」という、より高レベルな粒度に後退して定着した**。本設計は、この教訓を踏まえ、**`GeneratedCModule`（Cファイルという生成済み成果物）を単位としてキャッシュするが、キャッシュの識別自体は`NimInstantiationKey`（意味解析レベルの3要素キー）に基づく**という、Nimの新IC方式に近い粒度を採用する——旧`ccgmerge`のような部分マージは行わず、キャッシュヒット時は生成済みファイル全体をそのまま再利用し、ミス時は丸ごと再生成する。

## 検討事項1：キャッシュキーの設計

`GeneratedCModuleCacheKey`として以下5要素で構成する（`crates/laminaria-run/src/nim_shared_instantiation_cache.rs`に型定義済み）：

1. `instantiation_key_digest`：issue #76が確定した`NimInstantiationKey`の3要素（宣言識別子・型引数・const generic値）のシリアライズ結果。**呼び出し元情報を含まない**——これがissue #76の巻き戻し検査で確定した必須要件（既存`nim c`実装が呼び出し元モジュール名を意図せず識別子に混入させ、Cgu問題と同型の不安定性を持っていたことの是正）。
2. `source_digest_sha256`：実際のNimソース内容のSHA-256（`crates/laminaria-run/src/reuse.rs`の`hash_source_roots`と同じ、content-based・mtime非依存の設計方針を踏襲）。`instantiation_key_digest`と分離した理由：同一の3要素キーでも、ジェネリック宣言自体のソース内容が変わればコード生成結果は変わりうるため。
3. `target_triple`：ターゲットトリプル。
4. `target_parameter_digest`：トリプル以外のターゲット詳細（Nimの`--cpu`/`--os`/`--mm`選択等、生成Cの形に影響する設定）。
5. `nim_compiler_digest_sha256`：解決済みNimコンパイラ実行ファイル自体のSHA-256（`reuse::ArtifactIdentityKey::toolchain_digest_sha256`と同じ理由——バージョン文字列ではなく実バイナリの同一性を要求する、issue #7のマルチバージョン安全則）。

**`reuse::ArtifactIdentityKey`を再利用せず新規型にした理由**：`ArtifactIdentityKey`は1つの`Run`（1回のビルド呼び出し全体）を識別する粒度であり、本キーは1つの`GeneratedCModule`（1つの`NimInstantiationKey`が生成する単位）を識別する、明確に細かい粒度である。2つの異なる抽象レベルを1つの型に混在させることは、このプロジェクトの既存方針（`laminaria-ir::InstantiationKey`と`laminaria-run`のRunレベル識別キーを分離している前例）と整合しない。

キー自体がコンテンツアドレス方式であるため、「無効化」という別個の操作は不要——異なる入力は構造的に異なるキー（＝異なるキャッシュスロット）を持つ。詳細は検討事項3参照。

## 検討事項2：キャッシュストアの物理配置と排他制御

`CacheScope`という閉じたenumとして`UserScoped`（`~/.cache/laminaria`相当、デフォルト）と`ProjectLocal`（プロジェクトローカル、CI等の永続ホームディレクトリがない環境向け）を定義した。デフォルトを`UserScoped`にした理由：issue #76が実測した通り、標準ライブラリ由来の`GeneratedCModule`は異なるプロジェクト間でバイト単位で同一であり、プロジェクトローカルにスコープを絞るとissue #83対策4が狙うクロスプロジェクト共有そのものを失うため。

物理レイアウトはコンテンツアドレスストアの標準的な設計（Gitのloose object store、`sccache`と同じ手法、issue #67の先行研究調査で既に参照済み）を採用：ダイジェストの先頭2文字でシャーディングしたディレクトリ配下に、生成Cファイルとキー情報のJSONサイドカーを配置する（`cache_entry_paths`関数として実装）。

**並行`NimBuildInvocation`の排他制御**：issue #82が確定したA11/N6の冪等性保証原則（「同一キーへの登録操作は冪等、複数の到達でも1回のみ確定」）がそのまま適用できる。本キャッシュのキーはコンテンツアドレスであるため、同一キーへ同時書き込みしようとする2つのプロセスは、構造上**同一バイト列**を書き込もうとしていることになる（キーにソースダイジェストが含まれるため、異なる内容が同一キーを持つことはない）。したがって完全なmutex/ロックファイルは正しさのためには不要——標準的な「一時ファイルへ書き込み後、同一ディレクトリ内でatomic rename」（POSIX `rename()`のアトミック性を利用）で十分。より保守的な代替（シャードディレクトリ単位のロックファイル、ネットワークファイルシステム等でrenameのアトミック性が保証されない場合の防御）も`ConcurrentWriteStrategy`として選択肢に残した。

## 検討事項3：キャッシュ無効化条件

コンテンツアドレス方式の直接の帰結として、「無効化」は既存エントリを陳腐化させる別個の機構ではなく、**異なる入力が構造的に異なる（当初は存在しない）キーを指す**という単純な事実に帰着する。`explain_miss`関数として、ソース内容・ターゲットパラメータ・Nimコンパイラバージョンのいずれの変化がミスを引き起こしたかを説明する閉じたenum（`CacheMissReason`）を用意した——issue #87の`A6InvalidationReason`/`A9InvalidationReason`と同じ「なぜキャッシュミスしたかを閉じた列挙で説明する」設計原則を、Nim側のこのより細かい粒度に適用したもの。

`nim_compiler_digest_sha256`が未解決（`None`）の場合は無条件でミス扱いとする——`reuse::decide_reuse`の「未知は安全側に倒す」ルールをそのまま踏襲した。

## 検討事項4：既存機構（`store.rs`）との整合

`crates/laminaria-run/src/store.rs`を実際に読んで確認した：`write_run`が書き込む`runs/<run_id>/`は、`runs_root`という呼び出し元が渡す任意のディレクトリ配下に構築される、`run_id`単位で完全に隔離されたディレクトリである。本キャッシュストアは`cache_root`関数が返す別の名前空間（`UserScoped`なら`<laminaria_home>/nim-instantiation-cache`、`ProjectLocal`なら`<project_root>/.laminaria-cache/nim-instantiation-cache`）に配置され、`runs`という名前を一切使わない——テスト`user_scoped_and_project_local_roots_are_distinct_and_do_not_collide_with_run_store`でこの構造的な非衝突を確認済み。ただし、これは「両者が異なる名前空間を使う設計になっている」という構造的な確認に留まり、実際の`runs_root`の設定値（呼び出し元が渡す実際のパス）を読んだ上での確認ではない——実装着手時に、実際の設定値同士が衝突しないことを別途確認する必要がある。

## 検討事項5：効果の再検証方法（設計のみ、実行は非ゴール）

issue #76/#81が使用したfixture（複数独立パッケージが同じ標準ライブラリを使うケース）に対し、以下の手順で再測定できる：

1. 各独立`NimBuildInvocation`が生成する`GeneratedCModule`について、`hash_generated_c_module_source`でソースダイジェストを計算し、独立invocationをまたいで同一のダイジェストが得られることを確認する（issue #76の「マングル名接頭辞以外バイト単位で同一」という既存実測の追試）。
2. 同一ダイジェストを持つ`GeneratedCModuleCacheKey`が実際に同一キーへ収束することを確認し、独立invocation数Nに対して実際にキャッシュへの書き込み回数が1（初回のみ）に収束するかを実測する。
3. issue #83が見積もった「1セットあたり≈500KB×N」というディスクコストが、キャッシュ導入後に「≈500KB×1」に収束するかをディスク使用量の実測で確認する。
4. CPU削減効果（本設計の本質的価値、issue #84追記コメント）を実測するには、キャッシュヒット時に実際に単相化処理（Cファイル生成）自体をスキップした場合の`nim c`全体の実行時間短縮を、issue #67の`cost_correlation_noise`実験が確立した方法論（単発測定を避け複数回繰り返し測定、変動係数の算出、独立複数バッチでの再現性確認）に従って実測する必要がある。

いずれも実装着手（本issueの非ゴール）後に行うべき実測であり、本設計文書はその実測手順の設計のみに留める。

## 成果物

- `crates/laminaria-run/src/nim_shared_instantiation_cache.rs`：`GeneratedCModuleCacheKey`、`CacheScope`、`cache_root`、`cache_entry_paths`、`ConcurrentWriteStrategy`、`explain_miss`/`CacheMissReason`の型定義とpure function（コンパイル可能、6テスト付き、`cargo fmt`/`cargo clippy -- -D warnings`通過済み）。既存の`nim_wrapper.rs`/`store.rs`/ビルドパスへの組み込みは一切行っていない。
- 本ドキュメント。

## 非ゴールの遵守

- 実装着手（実際にNimビルドパイプラインへ組み込むこと）は行っていない。
- issue #67の状態保持実現可能性検証の結論を先取りしていない——本設計は「採用されるならこの形」という設計案の整理に留め、採用が正当化されるとは主張していない。
- 複数ノードへの水平分散（`horizontal-distribution-research_ja.md`のスコープ）には触れていない。
- Rust側の同種キャッシュ機構の提案はしていない（Rust側はA7の依存クローズ全体一意キー設計により、この種の重複問題自体が生じない）。

## 次のフォローアップ（提案）

- issue #67の状態保持実現可能性検証が「一定条件下で省エネになる」という結論を出した場合、その条件（例：保持範囲の絞り込み方針、破棄機構の設計）を本設計のキャッシュエントリのeviction方針（現状は未設計）へ反映する新規issueが必要。
- 検討事項5の再実測手順を実際に実行し、issue #76/#81のfixtureで効果を検証する実装着手issue（issue #67の結論待ち）。
- `ConcurrentWriteStrategy`のうち、実際にどちらを採用するかの決定は、実装着手issueで単一ホスト前提の妥当性を再確認した上で行う。

🤖 Generated with [Claude Code](https://claude.com/claude-code)
