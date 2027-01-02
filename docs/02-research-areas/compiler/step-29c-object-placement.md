# Step 2.9c のネイティブ作業単位とその読者

目的は、公開の影響問い合わせが、前回の A6/A7 共有グラフと発行済み A9 の配置から、変わりうるネイティブ作業単位を判定することである。編集後の型推論や生成計画は問い合わせの入力にしない。分割自体の変更は、増分と独立冷間の両方で同じ規則から決める。

## 宣言全体の予測と入力同値

宣言全体を返す予測は、編集後の独立冷間に存在し、その宣言に属するすべての実体を予測集合に加えて採点する。object はそれらの実体が所属する冷間 object の構成員を加える。完全な識別子を既に返した分は二重に数えない。追加した識別子は分母と過剰の計算に含め、ログの `unenumerated_a9` と `unenumerated_objects` にも残す。冷間に存在しない旧実体の削除は、公開予測の完全な識別子と照合する。

本体とシグネチャの残件には、実際に LLVM が読む値の同値を宣言の再検証と区別できていない例がある。局所名の変更と未使用リテラルの型注釈は、旧 A6 の `LocalId` と本体を比較し、A9 が残す局所の番号・値・型が同じと構文と名前解決から確認できる場合に絞る。宣言面と ABI が同じ本体編集は、呼び出し側について A9 の消去可否を読む辺まで伝播する。成果物への本体依存と、object が取り込む実装の依存は別に追う。

宣言差分がシグネチャに限られ、呼び出し側の本文、解決済み呼び出し先、呼び出し側と参照先の ABI がすべて同じ場合は、宣言を読んだ事実を A9 の変更に数えない。結果の消去可否を読む初期化子はこの規則から外す。引数名と使用位置を入れ替えた例では、呼び出される関数の本文と成果物が変わり、呼び出し側の A9 入力は変わらない。

末尾がリテラル引数を渡す直接呼び出しだけの本文は、展開や cfg で宣言面が変わっても、展開後の名前解決で旧実体を選び、呼び出し元と参照先のスカラー ABI と引数値を照合できれば同じ A9 入力と判定できる。型名は呼び出し先の展開ファイルの衛生情報を使って解決する。未解決のメソッドや実体候補は既存の安全側の予測を使う。

### `generic-discovery/signature/result` の終了値

`f3290da` の生成器が編集前後で共通に出す `answer<T>(_value: T) -> i32 { 9 }` と `relay<T>(value: T) -> T { value }` に、次のコードを組み合わせる。

| 版 | `make` | `main` の本文 | 独立冷間の `app` |
| --- | --- | --- | --- |
| 編集前 | `fn make() -> i32 { 12 }` | `let value: i32 = relay(0); let _other = answer(make()); answer(value)` | 終了値9、標準出力・標準エラー各0 B |
| 編集後 | `fn make() -> i64 { 12 }` | `let value: i64 = relay(0); let _other = answer(make()); answer(value)` | 終了値9、標準出力・標準エラー各0 B |

各版を別の空のCASでビルドし、`cache_loaded=false` と `database_built=true` を確認してから、生成した `app` を実行した。試験の `cold-exit` 行に実測値を記録する。どちらの版も `relay` が返す0と `make` が返す12を `answer` に渡し、各呼び出しは9を返す。最初の結果は `_other` に入り、`main` の末尾式は2回目の9だけを返す。期待値18は両結果を加える式に対応する。初期の二項式は `BIN_EXPR` として拒否され、受理された式には加算がない。終了値の期待は9とし、2箇所の型引数の変化は別に A7 と A9 を照合する。

#### フロントエンドの既知の未対応

型付き Rust フロントエンドの A6 への変換には、`generic-discovery` の結果推論ケースが使う、2つの呼び出し結果（どちらも `i32`）の加算が未対応として残っている。元の末尾式 `answer(make()) + answer(value)` は独立冷間ビルドで `unsupported typed expression BIN_EXPR` として拒否された。現在の終了値9の式は、この制約下で両方の呼び出しの型引数を検証するための暫定形である。 [型付き式の変換](../../../crates/laminaria-ir/src/ra_frontend/typed/lowering.rs) · [試験の生成器](../../../crates/laminaria-run/tests/llvm_ir_backend/typed_impact.rs)

この加算を受理できるようにした変更で、結果推論ケース（`generic-discovery/*/result`）の末尾式を `answer(make()) + answer(value)` に戻す。期待値を18に設定し、編集前と編集後をそれぞれ独立冷間ビルドして両方の終了値が18になることを確認する。編集後の増分ビルドでも終了値18と冷間ビルドとの一致を検証し、A7 と A9 の照合を続ける。

通常の採点で、既存182ケースと追加32ケースの取りこぼしは0件。宣言全体の予測から加えた識別子は既存182ケースで0件、追加32ケースで A9 と object に各1件で、後者の各1件は実際に変わった。未変更の実体と同居する構成員が過剰件数と分母に入ることは別の回帰試験で検査する。

第37ターンの既存182ケースでは、公開予測の過剰が成果物11/186、A9 22/449、object 268/625だった。trait の既定本体は A9 と object がともに6/15になり、事前上限の40%に入った。本体、シグネチャ、trait の上書き・メソッド追加、型配置の4種別には上限超過が残った。

### 論理の呼び出し辺とネイティブ入力

[末端編集2例の全148件](step-29c-terminal-object-audit.md) は `c826ba5` の公開予測を再実行した結果である。呼び出し辺編集の74件中71件は `shared127` との旧同居、署名編集の74件中70件は `shared127`・`shared63` との旧同居から入った。旧作業単位を広げる手前で参照先のABI・リンク名と本文コピーを区別できれば、どちらのケースもこの同居への展開は要らない。 `97a8379` で前者は0件、後者は実際にバイトが変わる `shared255` の1件になった。

`shared-region/terminal-edge/255` は論理の呼び出し辺を追加するが、同じ外部呼び出しを返す既存項目を参照している。冷間の A9 項目入力は1件変わり、object と成果物は同じだった。コード生成側の `normalize_forwarders` は、呼び出し元と先の ABI、同じ引数の転送、共有グラフでの呼び出し元の数を読み、同値な外部呼び出し本体を転送元に置く。固定版 rustc の CGU でも、コピーした入力とその CGU の依存ノードで再利用を判断する。公開予測では、旧配置で独立していた末端の ABI と旧本体、解決済みの新しい辺、旧来の呼び出し元と成果物要求の条件から、この置き換えが同じ入力を保持すると確認できる場合だけ、ネイティブ側の波及を止める。追加した辺によって別の転送が新たに成立し得る場合は安全側の予測を使う。

呼び出し側がすべて同じ整数リテラルを渡す引数の追加では、`project_arguments` が呼び出しの引数を消し、呼び出し先に値を埋め込む。旧版でリテラルの変更に対して安定だった作業単位が、今回の編集でこの形になる場合は、旧版のトークンの記録と新しい名前解決から、引数と値を除いた入力の同値を確認する。アドレスを観測する操作、未解決の呼び出し、直接呼び出し以外の参照、要求の違いがあれば、この同値判定を使わない。A9 の論理入力の予測には署名と呼び出しの差を残し、ネイティブ予測では値を受け取る定義の旧作業単位と、値をコピーしていた既知の読者を使う。

型配置の対照では、Rust の宣言索引が保持するフィールドの名前と型から、構築式のフィールドを漏れなく解決する。A6 の `zero_record` が保持するのは、drop のないゼロサイズ型の完全な型識別子である。新しい構築式で全フィールドが同じ純粋な単位構造体で初期化され、呼び出し先と ABI も旧版と一致するなら、フィールド名だけの差は A9 に現れない。構造体の宣言、構築式、末尾呼び出しを別々に照合し、フィールドの配置や型の影響を確定できない場合には従来の範囲を保つ。

既に副作用を持つ共有領域への独立した外部呼び出しの追加は、その領域が読む引数と結果を変えない場合がある。旧配置に、ABI と呼び出し辺が同じなら他の生成元との共有が変わらない定義を記録する。公開予測では、追加した未使用の初期化を旧トークンの記録と照合し、旧版ですでに外部呼び出しが到達可能だったことを確認する。これらが成立する場合、旧作業単位とコピーの読者に範囲を絞れる。副作用が初めて加わる領域や、呼び出し結果の需要が変わる場合は従来の予測を維持する。

trait impl の追加や削除でも、以前の呼び出しが引き続き同じ inherent メソッドに束縛される場合がある。rust-analyzer の宣言索引から単位構造体の確定した名前と inherent 候補を読み、旧 A6 が記録した選択と照合する。Rust のメソッド探索では受け手の候補型ごとに inherent を trait より先に見るため、同名の trait が宣言する受け手に先行する候補があれば、この照合だけでは確定しない。前回と同じ単位構造体、共有参照の受け手、リテラルを返す本文、スカラーの戻り ABI を確認できる場合に絞る。候補の取得には宣言索引を使い、新しい呼び出し式の型推論や trait の選択は実行しない。

旧配置で消去済みの呼び出しは、同じ呼び出し先が編集後も副作用のないスカラー値を返すと宣言と本文から確認できれば、成果物と object に影響を伝えない。A9 が消去した旧呼び出し辺を読み、構文が一致する消費側と、編集後にリテラルまたは同じ型の引数だけを返す定義を照合する。テスト選択では実際の実行記録を論理 A9 入力の変更と照合する。共有用のネイティブ ABI だけが変わる候補は object の予測に使い、テスト選択をそれだけで広げない。

`97a8379` の182ケースでは、公開予測の過剰は成果物0/175、A9 9/436、object 43/400、テスト0/18。取りこぼしは0件で、17種別すべてが事前に定めた合算とケース最大の上限を満たした。実際に変わった object は357件、LLVMへ再入力した項目は263件で、うち呼び出し辺変更4ケースは33件。CAS 全体の物理割当は合計で冷間15,052,800 B、編集後20,230,144 B、共有領域の実行ファイルは strip なしで最大8,192 Bだった。 [種別ごとの上限と実測](step-29c-change-and-impact.md#影響範囲の検知の表と事前の上限)

ワークスペース全体の試験で、128 MiB に制限した子プロセスはソース読込から `ErrorKind::OutOfMemory` を返して停止した。従来の判定はアロケータが直接中断するときの文言だけを認識していた。子プロセスが返却されたメモリ不足を終了値で伝えるようにし、いずれの形でも制限内で失敗することと、通常上限の子プロセスが成功することを確認する。

第32ターンの同一182ケースでは、object の所属項目の過剰予測は3,497件だった。呼び出し辺を変更した成果物の型付き到達集合全体への展開が1,465件、共有生成元が868件、旧 object への同居が798件を占めた。型付き到達集合には結果投影や生成元共有によってネイティブ定義が残らなかった項目も含まれる。

| 観測したケース | 実際の入力差と配置差 |
| --- | --- |
| `shared-region/call-edge/3` | `shared8` のネイティブ参照は共有生成元 `shared13` から `shared16` へ切り替わる。旧 object の `shared2, shared4, shared8` の所属は同じでも実体は変わる。 |
| `shared-region/call-edge/15` | `shared13` と `shared26` のネイティブ参照は同じだが、別 object から同居へ変化する。 |
| `shared-region/terminal-body/255` | 編集した末端だけの object が変わる。末端を呼ぶ旧領域まで再生成を予測したため、余分な所属項目が出た。 |

固定版 rustc は、項目の characteristic definition と変動性から CGU のホームを選ぶ。インライン候補は usage map をたどって各 CGU に内部コピーし、別のルートを経由する一般の呼び出しには展開しない。結合する CGU の名前は、元の名前をソートして作る。再利用には前回の work product と、その CGU の green な依存ノードが必要になる。[ホームとコピーの割り当て](https://github.com/rust-lang/rust/blob/48a229ceaefd4985c50990b14116b6d856af0985/compiler/rustc_monomorphize/src/partitioning.rs#L229-L310) · [CGU 名](https://github.com/rust-lang/rust/blob/48a229ceaefd4985c50990b14116b6d856af0985/compiler/rustc_monomorphize/src/partitioning.rs#L689-L733) · [結合名](https://github.com/rust-lang/rust/blob/48a229ceaefd4985c50990b14116b6d856af0985/compiler/rustc_monomorphize/src/partitioning.rs#L423-L458) · [再利用判定](https://github.com/rust-lang/rust/blob/48a229ceaefd4985c50990b14116b6d856af0985/compiler/rustc_codegen_ssa/src/base.rs#L1135-L1178)

共有グラフで同じ処理を行うには、物理バイトが偶然一致した object、同一 LLVM モジュールに入れた定義、生成元を共有する名前、別作業単位へコピーした本文を区別する。参照先の ABI とコピーした本文も別の入力である。発行時に実体を生成した名前、投影後の呼び出し、生成元の割り当て、転送本文と LLVM の戻り値証明の読者を記録する。問い合わせでは旧ネイティブの読者をたどり、定義が別の共有生成元に切り替わりうるときは対応する論理名を確かめる。

コンパクト領域の隣接併合は呼び出し元の数で境界が動く。値を返す投影済み定義のホームには完全な識別子を使い、副作用だけの定義は宣言元と同じリンク需要を持つ集合に割り当てる。呼び出し元の数は割り当ての入力から外す。各定義を個別に置く試行と固定2分割の試行は、共有領域の評価で実行ファイルの割当が12,288 Bになった。大きい領域の同居は現在のサイズ最適化に用いている。インライン化のためのクレート単位の複製は、共有インスタンスの単一所有と衝突するため採らない。

呼び出し辺の変更では、以前は結果を捨てていた呼び出しが値を返す場合がある。変更した呼び出し先から、旧本文が結果を読む辺だけをたどる。値が新しく必要ならその定義が候補になり、その定義から参照される旧生成元の公開境界も確認する。ABI と参照先の名前を保つ末端のリテラル引数の編集では、旧端末の内容だけが変わる。A12 が論理名を新しい実装に束縛するため、呼び出し側の object は同じ名前を参照する。

比較では第32ターンと同じ182ケースを採点する。公開問い合わせの出力を冷間ビルドの object バイトと完全な識別子で照合し、変更検知、公開の影響予測、型付き生成計画の差分を別々に出す。確認した配置と、編集後の型情報がなければ解けない共有生成元の切り替えは分けて記録する。

400項目の共有グラフで呼び出し辺を変更した4例では、object の予測対象は、それぞれ402項目から43・29・28・26項目へ減り、取りこぼしは0件だった。実行ファイルの最大割当は4例とも8,192 Bだった。実際に LLVM へ渡し直した定義は旧版の13・8・7・5項目から20・20・19・17項目に増えた。宣言元の共有作業単位で、公開するシンボルや本文が変わると同じ単位を再生成するためである。問い合わせの精度向上は、LLVM の作業量の削減を示すものではない。

## 独立レビューで見つかった推論入力の欠落

`answer(0_i32)` から `answer(make())` に変えると、旧実体の復元とリテラル・型注釈の列挙だけでは `answer::<i64>` が現れない。内側の `make` の名前は解決済みだが、その署名を外側の呼び出しの置換候補に使っていなかった。rustc の collector は参照先と置換を組にして利用辺を作る。Zig は汎用宣言の所有元と具象引数をインターンし、呼び出しの参照を実体へ記録する。両者の完全な実体の組を共有グラフの辺として扱う方式を流用する。公開問い合わせでは型付け済み MIR や AIR を要求できないため、編集後の構文と名前解決で確かめた署名から置換を確定できる呼び出しを先に扱う。[rustc の呼び出し収集](https://github.com/rust-lang/rust/blob/48a229ceaefd4985c50990b14116b6d856af0985/compiler/rustc_monomorphize/src/collector.rs#L815-L862) · [Zig の実体と参照](https://github.com/ziglang/zig/blob/24fdd5b7a4c1c8b5deb5b56756b9dbc8/src/Sema.zig#L7124-L7156)

`SourceNames::call_instance` は、呼び出し先の宣言にある型パラメータの位置と、引数・呼び出し結果にある具象型を対応付ける。`make()` のような式の型は解決した関数の署名から読み、単純な局所束縛は有効な宣言と初期化式までたどる。必要な置換を確定できれば、完全な識別子を伴う使用辺を追加する。複雑な式から置換を確定できない場合、公開予測は影響を受けた呼び出し側と汎用宣言の組を返す。`affects_item` と `affects_object` はその宣言の実体に適用できる。数え上げた識別子と宣言全体への予測は、評価ログで別に記録する。

`SourceNames::inherent_call` は型を明示したレシーバーと inherent impl の宣言ヘッダーを照合する。型別名を解決し、部分特殊化の型パラメータに具象引数を対応付ける。選択に trait 境界や現在の式の型が必要なら、引き続き候補として扱う。

通常のワークスペース試験では、署名変更・use・glob・inherent impl・trait・マクロ展開・cfg の7通りと、呼び出し引数・局所束縛・型注釈・戻り値の文脈の4通りを組み合わせる。直接の反例と実行されない分岐の回帰も含む。これらは公開問い合わせをビルド前に実行し、補完せずに独立冷間の結果と比べる。詳細記録を有効にした182ケースの検証にも同じ取りこぼしの判定を適用する。

テスト選択の正解は終了状態・標準出力・標準エラーの差と、独立に記録した実行項目やその項目の A9 入力の差を合わせた集合とする。型付き生成計画はテスト実行ファイルの生成を扱うため、終了状態・出力の差とリンク済み命令セクション全体の差で照合する。実行されなかった分岐の別関数が変わると、命令セクションにだけ差が出ることがある。実行項目を取得できないケースはログで区別し、公開予測では前回記録のないテストを安全側で選ぶ。

## 安定した作業単位と A9 の読み取り

第34ターンで増えた再入力41件の内訳は、呼び出し辺の4例で計43件増、副作用追加の1例で2件減である。呼び出し辺が変わると結果を読む鎖上で実体が変わり、残りの効果専用の定義も大きなホームと同じ A10 キーを持つため再入力された。分割の評価では、実際の再入力件数と、バイト列の変化から求めた影響集合を独立に見る。

| rustc 48a229c の参照箇所 | LAMINARIA への適用 | 管理する状態と副作用 |
| --- | --- | --- |
| [`collector.rs:260–306`](https://github.com/rust-lang/rust/blob/48a229ceaefd4985c50990b14116b6d856af0985/compiler/rustc_monomorphize/src/collector.rs#L260-L306)・[`collector.rs:564–570`](https://github.com/rust-lang/rust/blob/48a229ceaefd4985c50990b14116b6d856af0985/compiler/rustc_monomorphize/src/collector.rs#L564-L570) | `record_used` は実際に使う単相化済み項目を参照元と参照先の両方向で記録する。言及しただけの項目はこの表に載らない。LAMINARIA は `normalize_forwarders` が実際に本文を転送したときに読者と直接の提供元を記録する。 | A7 の完全な識別子で一時表を作る。 `artifact.rs` が公開済み共有グラフの `typed-object-partition` fact に配置と `NativePlacement.body_copies` の逆引きを記録する。従来の `CopyReaders` は読み出せる。 |
| [`mono.rs:28–50`](https://github.com/rust-lang/rust/blob/48a229ceaefd4985c50990b14116b6d856af0985/compiler/rustc_middle/src/mono.rs#L28-L50)・[`mono.rs:185–230`](https://github.com/rust-lang/rust/blob/48a229ceaefd4985c50990b14116b6d856af0985/compiler/rustc_middle/src/mono.rs#L185-L230) | `LocalCopy` は使用側 CGU に置く内部コピー、`GloballyShared` はリンクする単一定義。LAMINARIA では、通常の呼び出しは投影後の参照として保持し、実際に取り込んだ本文の辺だけを `copy_readers` がたどる。rustc の属性・最適化設定によるコピー方針は、単一所有と既存の共有配置を維持するため採らない。 | 中継元も本文の入力として記録する。作業単位を発行しなかった中継元でも、コピーの探索には使う。永続化するのはコピーの直接辺で、各読者の推移閉包は持たない。 |
| [`partitioning.rs:220–227`](https://github.com/rust-lang/rust/blob/48a229ceaefd4985c50990b14116b6d856af0985/compiler/rustc_monomorphize/src/partitioning.rs#L220-L227)・[`partitioning.rs:261–280, 300–312`](https://github.com/rust-lang/rust/blob/48a229ceaefd4985c50990b14116b6d856af0985/compiler/rustc_monomorphize/src/partitioning.rs#L261-L312) | `get_reachable_inlined_items` は通常の別ルートを越えず、コピーの連鎖を記録する。 `ObjectPartition::objects_reading_bodies` は旧配置の定義とコピーの読者を作業単位に展開する。引数投影を確認できた編集と末端引数の変更でこの経路を使う。 | 問い合わせは `NativePlacement::copy_readers` から旧グラフの受領書を読む。編集後の型推論、単相化、LLVM、CASへの書き込みは起動しない。本文コピーと戻り値証明を発行する処理は通常のビルドでだけ走る。 |
| `partitioning.rs:229–310` | `cluster::shared_regions` がホームを選び、`place_compact_home` が同じホーム内の使用辺から短い取り込み範囲を決める。複数の読者を持つ提供側は独立した作業単位の根にする。境界をまたぐ既存の私有コピーは `normalize_forwarders` と LLVM の戻り値証明で作り、読者を記録する。 | 割り当ては共有グラフから作るメモリ内の表。公開済みのコピーと読者は `ObjectPartition` に置く。単相化の所有権は A7 にある。 |
| `partitioning.rs:423–458` | `cluster::shared_regions` が構成員をソートし、`Job::shared_region` が公開境界を作業単位のキーに加える。 | キーには A9 入力の指紋も入る。分割中の状態はメモリ内の表にある。 |
| `partitioning.rs:689–733` | `cluster::shared_regions` は宣言の完全な識別子から所属を引き、同じ成果物集合を持つ定義を値 ABI と作用 ABI に分ける。 | rustc の `TyCtxt` や DefId の代わりに LAMINARIA の共有グラフ上の名前を使う。 |
| `base.rs:1135–1178` | `Job::new`、`Job::shared_region` と `ItemHandoff::compile` が、LLVM 設定・構成員の A9 入力・公開境界を入れたアクションの既存 work product を再利用する。 | object の読み書きは LAMINARIA の CAS に閉じる。発行済みの割り当ては共有グラフ側の `ObjectPartition` に載る。 |

従来は、本文コピーがある末端を引数リテラル変更の局所予測から外したため、通常の呼び出し側まで候補になった。また、転送の連鎖は最後の提供元しか記録しておらず、中継元からの本文コピーを独立にたどれなかった。引数だけが変わる末端では、旧定義と本文コピーだけをたどる。呼び出し辺そのものの変更は、ABI・到達集合・生成元が変わる可能性もあるため、配置を維持できることが事前に確かめられないときはそれらの候補も残す。

回帰試験では、同じ本文を実際に取り込む2段の転送に対し、末端のリテラルと中継元の本文をそれぞれ変更する。末端編集は3つの実際に変わった object をすべて予測し、同じ論理名とABIを参照する2つの入口の object を除外する。中継元編集は変わった2つを予測した。旧呼び出しが1本消えるため、配置への影響を確定できない3つのobjectも候補になった。両例とも公開問い合わせの集合を補完せず、編集の前後で独立して生成した object と成果物に照合する。 [回帰試験](../../../crates/laminaria-run/tests/llvm_ir_backend/typed_impact.rs)

同じホーム内で強連結成分を作り、ホーム内の読者が一つだけの成分を、その読者の作業単位に取り込む。長い鎖は共有境界から測った深さで区切る。上流側の読者が変わった場合も下流の同じ鎖を再利用できる。全員が公開を必要とする候補ホームは個別に発行する。`plan_shared_jobs` はこの候補も共有グラフに記録し、`place_object_impact` は旧生成元の需要が変わるときにその候補を読む。例えば節点15は旧作用実装 `shared26` への外部の辺を失い、`shared13` と `shared26` の同居が可能になる。rustc の使用辺をたどる考え方を、LAMINARIA の A9 の単一所有と既存の私有コピーに適用した。深さの区切りと候補ホームの受領書は LAMINARIA の処理である。

`Analysis::declaration_scope` は共有グラフの宣言IDからモジュールを取得する。実体名に付く型引数は配置の入力から外れるため、型引数のパスが宣言元として扱われることもない。

A9 入力は発行前の基本投影で読み取った本文、呼び出し先の署名と配置で決まる。成果物への到達や最終的な共有生成元は別の影響である。下表では、公開問い合わせの前回ログから、A9 に含まれたが独立冷間ビルドの A9 入力が一致した例を抜き出した。同じ項目に複数の経路があるときは、記録から復元できた経路を一つ示す。

`namespace::scalar_signature` は、普通の関数の引数と戻り値の構文、型名前空間での解決結果を、発行済みの A6/A7 の型と照合する。組み込みスカラーと unit に限定する。`predict` は ABI が一致した起点から A9 のために呼び出し鎖全体をたどる経路を打ち切る。基本投影が本文を読む局所初期化の呼び出しは、直接の読者を予測に残す。今回の `same_closed_body` は、スカラーのリテラルを返す本文、または引数なしの同じ関数へ転送する本文を、展開後の構文と解決結果から照合する。この証明は、可視性や sysroot が動いた場合にも A9 読み取りが同じかを項目ごとに検査する。成果物の到達性と、記録済みのネイティブ本文コピーをたどる経路はこの判定と独立している。

独立レビューが再集計した object の正解集合は `8da43e0` の357件から `30de385` の398件に増えた。`474be06` で作業単位を縮め、正解集合は357件に戻った。予測の過剰率と併せてこの件数を比較する。

| 同じ182ケース | 実際に変わった項目別object | LLVM再入力 | うち共有呼び出し辺4件 | 冷間CAS全体の合計 B | 編集後CAS全体の合計 B |
| --- | ---: | ---: | ---: | ---: | ---: |
| `8da43e0`（独立レビューの対照） | 357 | 263 | 33 | 15,048,704 | 20,226,048 |
| `30de385`（独立レビュー対象） | 398 | 304 | 76 | 15,052,800 | 20,230,144 |
| 独立レビュー修正 | 357 | 263 | 33 | 15,052,800 | 20,230,144 |

共有領域16例の最大実行ファイルは8,192 B。16例それぞれのCAS全体の割当は `474be06` と一致した。全182ケースのCAS合計は、独立レビューの最初の対照より冷間・編集後とも4,096 B大きい。

過剰率は事前の上限を維持して [設計表](step-29c-change-and-impact.md#影響範囲の検知の表と事前の上限) と照合した。残る超過は、本体、シグネチャ、trait の既定本体、trait の上書き・追加、型配置の5種別である。ネイティブ側で生成元や旧作業単位の読み取りを候補に広げる経路と、trait の選択や型配置が同一であることを公開問い合わせで証明できない経路が残る。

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
