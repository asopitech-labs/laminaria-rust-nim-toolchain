# Step 2.9c 変更の検知とビルド前の影響範囲

第18ターンの試作に対する独立レビューを経て、4回目のレビューで実装着手可となった設計。両機能は LAMINARIA の内容アドレス付き A6/A7 共有グラフを正本として読み、互いの結果を入力にしない。

| 到達点 | 入力 | 維持する性質 | 証拠 | 次に可能になること |
| --- | --- | --- | --- | --- |
| 変更の検知 | 旧版の項目受領書と新版の入力・成果物要求 | 全前提を照合する。単相化項目の単一所有と成果物別の LLVM 受け渡しを維持する | 独立冷間の A6・A7・LLVM 入力、旧 object の再利用と冷間 object の照合 | 変わらない解析結果・object の再利用 |
| 影響範囲の検知 | 読み取り専用で開いた旧グラフと編集案・成果物要求 | 使った前提ごとに逆引きし、分からない範囲を明示する。新版の型付き本文・LLVM の生成を要求しない | ビルド前に保存した予測と、編集前後に観測した成果物・項目・テスト結果・公開面 | 再ビルド範囲、テスト選択、呼び出し側と公開面のレビュー |
| 資源の確認 | 第11・13ターン、2.9b、実装後の同一条件 | 既定でシンボルを保持。LLVM と LLD、共有グラフの契約を維持する | 対にした計測と物理割当 | 正しさと精度を保った変更を取り込む |

## 出典ごとの研究メモ

論文・学位論文は考え方と境界、固定版ソースは実際のデータ構造・公開順・失敗経路、回帰テストと issue は観測された失敗の根拠として読む。V8、JavaScriptCore、Zig には各開発者の実装報告も使う。SELF の論文は V8・JavaScriptCore の実装証拠とは区別する。

### HotSpot C2 の CHA

- **記録の粒度。** Paleczny らの Server Compiler §5・§7 と Kotzmann らの Client Compiler §2.6 は、受信型の推測に伴う呼び出し先の決定と、実行時フレームの復元を区別する。固定版の `Dependencies` は前提を種類別に保持する。`unique_concrete_method` では文脈の型、期待したメソッド、解決に使った型とメソッドが入る。`encode_content_bytes` がメタデータ参照を圧縮して nmethod の依存部へ保存する。
- **向きと範囲。** クラス変更から `DepChange::ContextStream` が変更クラスと影響し得る上位クラス・インターフェースを列挙する。各 `DependencyContext` の nmethod の読者を走査し、`check_dependency_on` で破れた前提だけを失効させる。フレーム復元は別途 `fetch_unroll_info_helper` がコンパイル時のスコープ情報と退避値から行う。
- **過剰を抑える仕組み。** 型階層だけで候補を絞った後、読者ごとに具体メソッドの一意性を再確認する。インストール側で `validate_compile_task_dependencies` が各依存を再検証する。クラス変更側の `VerifyDependencies` は索引から漏れた nmethod がないか、処理対象になった集合を CodeCache の走査と照合する。 [インストール時の再検証](https://github.com/openjdk/jdk/blob/22a5f8e8717cbd0f6b1941c4f58e48b7498dc87a/src/hotspot/share/ci/ciEnv.cpp#L971-L1036)
- **失敗と転用。** PR #3727 の説明では、CHA がメソッド解決を別に近似したため、既定・抽象化されたインターフェースメソッドなどの例外が増えた。`DefaultRootMethod` と `AbstractRootMethod` はその境界を検査する。LAMINARIA では既存の選択器が読んだ候補探索を記録し、名前から別の選択器で推測し直すことを避ける。フレーム復元は実行済み JIT コード固有の仕事なので採らない。 [Server Compiler §5・§7](https://www.usenix.org/legacy/events/jvm01/full_papers/paleczny/paleczny.pdf) · [Client Compiler §2.6](https://www.complang.tuwien.ac.at/andi/java-hotspot.pdf) · [Dependencies][hotspot-issue] · [DependencyContext][hotspot] · [codeCache.cpp](https://github.com/openjdk/jdk/blob/22a5f8e8717cbd0f6b1941c4f58e48b7498dc87a/src/hotspot/share/code/codeCache.cpp#L1387) · [deoptimization.cpp](https://github.com/openjdk/jdk/blob/22a5f8e8717cbd0f6b1941c4f58e48b7498dc87a/src/hotspot/share/runtime/deoptimization.cpp#L524) · [PR #3727](https://github.com/openjdk/jdk/pull/3727) · [DefaultRootMethod][hotspot-case]

### V8 TurboFan／Maglev

- **記録の粒度。** Maglev 開発者報告の Speculation と Known Node Information では、観測した形状をその場で検査する場合と、安定した形状の変化を実行系から通知できる場合が分かれる。`CompilationDependencies` は種類と引数で同値判定する前提を記録する。公開時の `PendingDependencies` は依存先ヒープオブジェクトごとにグループのビット集合を集約する。
- **向きと範囲。** 変更したヒープオブジェクトから `DependentCode` のグループ集合と交差するコードを逆引きする。弱参照が消えた行を詰め、対象コードを deopt 用にマークする。後段の `Deoptimizer` が実行中・待機中のスレッドを走査し、該当フレームの再開点を変える。前提一件の失効と実行中フレームの変換は別の処理である。
- **過剰を抑える仕組み。** 形状安定性とプロパティ等の依存理由を分け、関係ないグループを失効させない。公開は検証、準備、再検証と登録の順。準備自体が形状を変え得るので再検証が要る。
- **失敗と転用。** `concurrent-proto-change.js` は並行最適化の途中に prototype を変え、旧前提の結果が公開されないことを検査する。`PrototypePropertyDependency::PrepareInstall` から `EnsureHasInitialMap` を呼んで別の安定形状前提を崩し得ることもソースに明記されている。成果物要求・マクロ投影・候補選択を前提別に追い、公開直前にも読み取った版を確認する。GC やスタック検査に依存する V8 固有の例外は、本設計の入力証明には使えない。 [Maglev 開発者報告](https://v8.dev/blog/maglev) · [SELF の研究 §3–4](https://bibliography.selflanguage.org/_static/dynamic-deoptimization.pdf) · [CompilationDependencies][v8] · [DependentCode][v8-groups] · [Deoptimizer](https://github.com/v8/v8/blob/40df2d08a0652958ef7c87d6ed9209fd16487f14/src/deoptimizer/deoptimizer.cc#L427) · [並行公開の回帰テスト][v8-case]

### JavaScriptCore の watchpoints

- **記録の粒度。** Pizlo の Speculation の Watchpoints 節では、構造の変化を監視して最適化時の検査を省く例を示す。実装では `WatchpointSet` を Clear・Watched・Invalidated の三状態と購読リストで表し、`InlineWatchpointSet` は購読リストが要るまで状態をインラインで持つ。DFG は構造、プロパティ、シンボル表、バッファなどの対象別に `DesiredWatchpoints` を集める。
- **向きと範囲。** 書き手が当該集合を発火させ、登録済みの `CodeBlockJettisoningWatchpoint` が依存している CodeBlock を退役させる。最終化は `reallyAdd` の前後で妥当性を確認する。バッファの watchpoint は登録の際に発火することもある。
- **過剰を抑える仕組み。** 対象を実際に使った最適化の前提に限る。変更 `17d76f` は、生成したコードが依存していない場合にも退役していたため、構造の監視を DFG の明示的な `tryWatch`／`watch` に寄せた。変更の説明には不用な登録が残り得ることも記されている。
- **失敗と転用。** `Watchpoint.h` は `isBeingWatched()` が偽という理由で発火を省くと、並行コンパイラの準備中に変更を取りこぼす順序を示す。「空を確認済み」と「未観測」を分け、未登録を根拠に安全扱いしない。実行時 watchpoint は不要。問い合わせには公開済みグラフの観測だけを使う。 [Pizlo の実装解説](https://webkit.org/blog/10308/) · [SELF の研究 §3–4](https://bibliography.selflanguage.org/_static/dynamic-deoptimization.pdf) · [Watchpoint.h の競合例](https://github.com/WebKit/WebKit/blob/71e9303e830ac6c503d30b01887e96933758e76a/Source/JavaScriptCore/bytecode/Watchpoint.h#L430-L461) · [DFGPlan.cpp](https://github.com/WebKit/WebKit/blob/71e9303e830ac6c503d30b01887e96933758e76a/Source/JavaScriptCore/dfg/DFGPlan.cpp#L554-L630) · [不用な登録を減らした変更の記録](https://www.mail-archive.com/webkit-changes%40lists.webkit.org/msg252770.html)

### GraalVM／Truffle の Assumption

- **記録の粒度。** Daloze の学位論文 §3.4.2 では、コンパイル時定数の Assumption を検査する分岐を除き、生成コードとそのオブジェクトを登録する。固定版の `OptimizedAssumption` は登録ごとに Entry を持ち、登録後・コード設置前の保留状態と、設置されたコードへの強参照を区別する。
- **向きと範囲。** Assumption の所有者が失効を起こし、登録リスト上の対象に `onAssumptionInvalidated` を通知する。保留中なら登録処理の完了を待つ。コンパイラは設置前に登録し、すでに失効していた場合は設置せず再試行できる失敗を返す。
- **過剰を抑える仕組み。** 登録は各コードが利用した前提に限る。常に有効な前提は特別扱いし、存続しないエントリはリストの増加に応じて除去する。`CyclicAssumption` は旧オブジェクトを再有効化せず新しい Assumption と交換する。
- **失敗と転用。** `TruffleCompilerImpl` が登録後に失敗すると、すでに得た通知先にも `null` を渡す。完了通知がなければ失効側が保留エントリを待ち続けるという実装上の失敗経路である。運用例として公式ガイドは同じ位置で再最適化と脱最適化が繰り返される deopt cycle を記録する。CAS では内容一致と公開権限の世代を別の条件にし、失敗した公開は到達可能な受領書を残さない。JIT スレッドの待機リストは採らない。 [Truffle の論文](https://2013.splashcon.org/details/onward-2013-papers/6/One-VM-to-Rule-Them-All) · [Daloze §3.4.2](https://eregon.me/blog/assets/research/thesis-thread-safe-data-representations-in-dynamic-languages.pdf) · [OptimizedAssumption][graal] · [TruffleCompilerImpl](https://github.com/oracle/graal/blob/ccf20099c36fddb67dd1522535f1c3a02360849d/compiler/src/jdk.graal.compiler/src/jdk/graal/compiler/truffle/TruffleCompilerImpl.java#L875-L930) · [CyclicAssumption](https://github.com/oracle/graal/blob/ccf20099c36fddb67dd1522535f1c3a02360849d/truffle/src/com.oracle.truffle.api.utilities/src/com/oracle/truffle/api/utilities/CyclicAssumption.java) · [deopt cycle の診断](https://github.com/oracle/graal/blob/ccf20099c36fddb67dd1522535f1c3a02360849d/truffle/docs/Optimizing.md)

### LLVM ORC JIT

- **記録の粒度。** ORCv2 の Materialization and Dependencies と Kim の実装報告を照合した。`JITDylib` は名前ごとの定義と解決状態を持ち、materialization unit と責任オブジェクトが生成対象と失敗を管理する。シンボルの解決、機械コードの発行、依存も使える Ready を分ける。lazy reexport の呼び出し口は生成済み関数の物理アドレスと別である。
- **向きと範囲。** lookup が必要な unit の生成を要求し、依存グループが Ready になるまで問い合わせを待たせる。`Core.cpp` の `failMaterialization` は失敗したシンボルから依存中のシンボルと問い合わせへ伝える。`ReOptimizeLayer::rt_reoptimize` は要求版を照合して同時更新を抑え、差し替え先を生成した後にリダイレクトする。
- **過剰を抑える仕組み。** 解決するシンボルと待つグループを列挙し、問い合わせが要求しない materialization の起動を避ける。これは実行時の準備状態の管理であり、命令や ABI の内容同値の判定は LAMINARIA 側に必要である。
- **失敗と転用。** `FailureInDependency`、`AddDependencyOnFailedSymbol` が、依存先の生成に失敗しても待機側を成功させないことを検査する。Kim の報告では clang-repl と ELF ORC の静的初期化のタイミングが違い、以前はライブラリへの `dlopen` で新設した静的初期化子が実行されたが、新しい ELF ORC runtime では実行されず、扱いは報告時点で議論中だった。A9 の論理項目と対象別 LLVM 入力、A12 のリンク完了を別に観測し、リンクや初期化で初めて現れる差も成果物の実測に含める。間接 stub と実行中の差し替えは採らない。 [ORCv2 設計](https://llvm.org/docs/ORCv2.html) · [Kim の実装報告 pp.2–4](https://compiler-research.org/assets/docs/Sunho_Kim_GSoC23_Report.pdf) · [Core.cpp](https://github.com/llvm/llvm-project/blob/3623fe661ae35c6c80ac221f14d85be76aa870f1/llvm/lib/ExecutionEngine/Orc/Core.cpp) · [LazyReexports.cpp](https://github.com/llvm/llvm-project/blob/3623fe661ae35c6c80ac221f14d85be76aa870f1/llvm/lib/ExecutionEngine/Orc/LazyReexports.cpp) · [ReOptimizeLayer.cpp][orc-reopt] · [CoreAPIsTest.cpp](https://github.com/llvm/llvm-project/blob/3623fe661ae35c6c80ac221f14d85be76aa870f1/llvm/unittests/ExecutionEngine/Orc/CoreAPIsTest.cpp#L736-L832)

### PyPy の trace guard と quasi-immutable

- **記録の粒度。** Schneider と Bolz の論文 §3–4 では、ガード失敗時に復帰するインタープリタ状態を、記号値・仮想オブジェクトとフレームのスナップショットで共有する。本件に近い固定版の `QuasiImmut` はインスタンスのフィールドにひも付く前提で、値を定数として読んだトレースの LoopToken を弱参照で持つ。
- **向きと範囲。** フィールドの書き換えから旧 `QuasiImmut` の読者を失効させる。橋渡しトレースも対象に含む。`QuasiImmutDescr.is_still_valid_for` は値に加えて旧前提オブジェクトが現在も同じかを確認する。通常のガード失敗で interpreter や bridge へ移る処理とは別である。
- **過剰を抑える仕組み。** 書き手は当該フィールドの登録済みトレースだけを扱う。最適化器は必要な場所に `GUARD_NOT_INVALIDATED` を置き、`test_dont_emit_too_many_guard_not_invalidated` が不用な重複を検査する。
- **失敗と転用。** #1080 の回帰テストは同じフィールドでも観測したオブジェクトが変わるループを検査する。`test_invalidate_bridge` は同じオブジェクトの値を A→B→A と書き換え、橋渡しの先まで失効する条件を検査する。単相化や展開の孫の読者も前提の種類ごとに見つけ、旧候補だけを保存して新しい候補の不在を記録し忘れる反例を作る。ランタイムの trace、guard 復元情報とインタプリタは採らない。 [ガードの論文 §3–4](https://stups.hhu-hosting.de/downloads/pdf/schneider_efficient_2012.pdf) · [QuasiImmut][pypy] · [回帰テスト][pypy-test] · [PyPy #1080](https://github.com/pypy/pypy/issues/1080)

### Zig の増分コンパイル

- **記録の粒度。** Matthew Lugg の実装報告の分析単位と依存先を 0.15.2 と 0.16.0 のソースで追った。`InternPool` は `Dependee` の種類別に連結した読者リストを持ち、分析単位側から旧依存を取り外せる。`namespace_name`、名前空間全体、ソース断片、宣言の型と値、型レイアウト、構造体の既定値などが独立している。`Sema.lookupInNamespace` は ZIR の宣言命令で追跡できる名前空間について、公開・非公開マップを引く前に名前への依存を宣言する。見つからなかった検索にも依存が残る。
- **向きと範囲。** `PerThread` が編集ファイルの旧・新 ZIR の命令を対応付ける。追加・削除・公開性変更では該当名の `namespace_name` を通知し、列挙の読者向けに `namespace` も通知する。Zcu は依存先から読者を逆引きし、確実に古い単位と古い可能性がある単位を区別する。値を再計算して一致した場合は `markPoDependeeUpToDate` で未確定分を落とす。この値による短絡を採る先は変更の検知である。
- **過剰を抑える仕組み。** 存在するかを一名だけ調べた読者に、他の名前の増減で通知する必要はない。型更新と既定値、ABI と本文を分けることでも、実際にその値を読む計算に限れる。型解決改修の開発記録は、解析順と型依存の過剰解析が問題だったことも説明する。
- **失敗と転用。** #25872 は、構造体を構築するコードで既定値を変更しても増分バイナリが古い値を表示した報告である。報告の現象と 0.16.0 の個別の `struct_defaults` 依存を確認した。個別変更が同 issue の原因修正とまでは確定できない。`add_decl_namespaced`、`make_decl_pub`、`change_fn_type`、`type_dependency_loop` を、ローカル宣言・アクセス・ABI・循環に写す。Rust のトークンマクロについては以下の rust-analyzer の仕組みを参照する。ZIR のインターン番号とインプレースリンクは採らない。 [Lugg の実装報告](https://mlugg.co.uk/posts/incremental-compilation-internals/) · [公式開発記録](https://ziglang.org/devlog/2026/) · [0.15.2 PerThread][zig] · [0.16.0 配布元](https://ziglang.org/download/0.16.0/zig-0.16.0.tar.xz) · [InternPool](https://codeberg.org/ziglang/zig/src/commit/24fdd5b7a4c1c8b5deb5b56756b9dbc8e08c86a8/src/InternPool.zig) · [Sema](https://codeberg.org/ziglang/zig/src/commit/24fdd5b7a4c1c8b5deb5b56756b9dbc8e08c86a8/src/Sema.zig#L6094) · [PerThread](https://codeberg.org/ziglang/zig/src/commit/24fdd5b7a4c1c8b5deb5b56756b9dbc8e08c86a8/src/Zcu/PerThread.zig#L930-L975) · [Zcu](https://codeberg.org/ziglang/zig/src/commit/24fdd5b7a4c1c8b5deb5b56756b9dbc8e08c86a8/src/Zcu.zig#L3114) · [増分テスト](https://codeberg.org/ziglang/zig/src/commit/24fdd5b7a4c1c8b5deb5b56756b9dbc8e08c86a8/test/incremental/add_decl_namespaced) · [Zig #25872](https://github.com/ziglang/zig/issues/25872)

0.16.0 のソースは公式配布の SHA256 `43186959edc87d5c7a1be7b7d2a25efffd22ce5807c7af99067f86f99641bfdf` と照合した。 [公式配布索引](https://ziglang.org/download/index.json)

### rustc の dep graph と red-green

- **記録の粒度。** Nolander の学位論文 §2.3.1.1 と rustc の `dep_graph` では、問い合わせ種別・安定したキーの指紋と、計算された値の指紋を分ける。`DepNode` と読み取りの並びを保存する。前版と現版の内部インデックスは別で、`SerializedDepGraph` の読み込み時に安定キーで対応させる。
- **向きと範囲。** `try_mark_previous_green` が、要求されたノードから前版の読んだ依存を読み取り順に検証する。変わった前提が見つかったら旧依存の検証を切り上げて問い合わせを実行し直す。実行結果の指紋を比べて色を決め、今回の読み取りをグラフに記録する。途中で分岐が変わるため、古い読み取り順を並べ替えて先の依存を強制しない。
- **過剰を抑える仕組み。** 再計算して結果が同じなら読者まで再計算する必要が減る。`tests/incremental/hashes` の `call_expressions`、`function_interfaces`、`exported_vs_not` は、呼び先、型、公開面と本文が各内部値に同じようには波及しないことを `rustc_clean` と例外で明示する。依存の更新と結果同値は別々に観測する。
- **失敗と転用。** Rust 1.52.1 は増分グラフの指紋検証で問題が表面化し、既定の増分利用を一時無効にした。#85019 は `item_children` の不安定な指紋を報告している。独立冷間との対照と、入力順や DB 再生成に対する指紋の決定性を検査する。MIR・HIR の依存ノードや CGU の粒度を A6/A7 に移植する理由はない。 [Nolander §2.3.1.1](https://www.diva-portal.org/smash/get/diva2%3A1783240/FULLTEXT01.pdf) · [graph.rs][rust] · [dep_node.rs](https://github.com/rust-lang/rust/blob/55c4dfed758e741620e3320ed472ff5c4140856a/compiler/rustc_middle/src/dep_graph/dep_node.rs) · [serialized.rs](https://github.com/rust-lang/rust/blob/55c4dfed758e741620e3320ed472ff5c4140856a/compiler/rustc_middle/src/dep_graph/serialized.rs) · [Rust 1.52.1 の告知](https://blog.rust-lang.org/2021/05/10/Rust-1.52.1/) · [rustc #85019](https://github.com/rust-lang/rust/issues/85019)

### Salsa 0.28.7 の early cutoff と durability

- **記録の粒度。** Nolander の §2.3.1.3、Build Systems à la Carte §2.3 と、`MemoHeader`、`QueryRevisions` を照合した。計算ごとのメモに結果、最後に結果が変わった revision、検証した revision、入力から継承した durability、今回の読み取りなどを持つ。durability ごとに書き込み時刻を保持する。
- **向きと範囲。** 需要のある問い合わせから読み取りを検証する。`check_durability` がメモの検証後に該当レベルを変更する書き込みがないことを確認できれば、読み取りの再訪を省く。必要な再計算後に `backdate_if_appropriate` が値の更新時刻を据え置いても、新しい読み取りは新しいメモに残る。
- **過剰を抑える仕組み。** `synthetic_write` のテストは書き込みがあっても旧メモを検証できる場合を観測する。差分を反映した後に値が等しければ、その値だけを使う下流の再実行を短絡できる。影響予測では、この再実行の省略を精度の改善に算入しない。
- **失敗と転用。** `backdate.rs` は暫定値をさかのぼらせたときに再検証されなかった事例を記し、循環中や前回が暫定値の場合を除外する。durability が下がった場合も、読者の検証条件が変わるので同値だけでは backdate しない。`cycle_recovery_dependencies` は循環回復関数内の読み取りを、その回復を行う問い合わせに記録し、呼び出し元へ直接漏らさないことを確かめる。外側は回復結果を返す問い合わせの値に依存する。採るのは値と検証履歴の区別。Salsa の同値判定・検証のコードは移植し、外部 DB の内部 ID と revision は A6/A7 の検証に使わない。 [Nolander §2.3.1.3](https://www.diva-portal.org/smash/get/diva2%3A1783240/FULLTEXT01.pdf) · [Build Systems à la Carte §2.3][build] · [Memo](https://github.com/salsa-rs/salsa/blob/18f1f7c12bd9f9b87f19abc02958943ada377d1e/src/function/memo.rs) · [maybe_changed_after](https://github.com/salsa-rs/salsa/blob/18f1f7c12bd9f9b87f19abc02958943ada377d1e/src/function/maybe_changed_after.rs) · [backdate][salsa] · [synthetic_write][salsa-test] · [循環の回帰テスト][salsa-cycle]

### rust-analyzer の名前解決とマクロ

- **記録の粒度。** `Cargo.lock` にある `ra_ap_hir_def`・`ra_ap_hir_expand`・`ra_ap_hir`・`ra_ap_base_db` 0.0.374 の公開アーカイブをロックのチェックサムと照合した。付属の VCS 情報はすべて `28ea28964d5e8630bceedf6edb1bc86b325add4a`。この版の `file_item_tree_query` はファイルまたは展開結果から型付け前の項目・属性・公開性を投影する。`macro_arg` は引数をトークン木と展開の文脈に落とし、`macro_expand` は解決した定義と引数等で展開する。同じ綴りでもマクロ定義、呼び出し位置・文脈、cfg が異なり得る。
- **向きと範囲。** `DefMap` の `DefCollector` はモジュールのスコープ、未解決 import、未展開マクロを保持する。名前を種類別に管理し、`resolve_imports` と `resolve_macros` を反復する。展開で項目と import が増えるため、glob の連鎖も同じ解決規則で収束させる。逆方向の検索では `transitive_rev_deps` はクレート候補を絞る機構で、`ide_db::search` はテキスト候補を意味上の参照で照合する。後者は別途取得した同一リビジョンの比較用ソースである。
- **過剰を抑える仕組み。** `typing_inside_a_function_should_not_invalidate_def_map`、`typing_inside_a_macro_should_not_invalidate_def_map`、`typing_inside_an_attribute_should_not_invalidate_def_map` は本文・展開の変化が同じ宣言投影を返す場合の再計算を検査する。名前解決自体について、すべての名前を個別に追跡する実装であるとは言えない。LAMINARIA では**項目投影の境界を RA から、名前ごとの存在・不在の読者を Zig から**採り、同じ所有元の別名まで広がる問題を扱う。
- **失敗と転用。** #10027 は proc macro の実装を更新しても展開が更新されなかった事例。作者の解説は非決定的な展開がソース位置の再取得で別の構文木を作る問題を説明し、#18631 は build script・マクロ更新時の再索引が広がる事例を報告する。入力が揃った展開だけを再現性のある投影として使い、追跡不可能な展開は呼び出し位置とそこから宣言を公開するスコープに未知を付ける。RA の FileId・MacroCallId・intern 番号や DefMap は境界の内側だけで使う。 [Three Architectures for a Responsive IDE](https://rust-analyzer.github.io/blog/2020/07/20/three-architectures-for-responsive-ide.html) · [IDEs and Macros](https://rust-analyzer.github.io/blog/2021/11/21/ides-and-macros.html) · [item_tree.rs](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-def/src/item_tree.rs#L124-L180) · [DefCollector](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-def/src/nameres/collector.rs) · [macro_arg と macro_expand](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-expand/src/lib.rs#L532-L805) · [名前解決の増分テスト](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-def/src/nameres/tests/incremental.rs) · [参照検索](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/ide-db/src/search.rs) · [RA #10027](https://github.com/rust-lang/rust-analyzer/issues/10027) · [RA #18631](https://github.com/rust-lang/rust-analyzer/issues/18631)

### Bazel Skyframe

`IncrementalInMemoryNodeEntry` の `setValue` と再評価状態を追うと、SkyKey ごとに値・直接依存・逆依存・評価時刻・値の変更時刻を持つ。同じ値の場合は `lastChanged` を維持して `lastEvaluated` を進める。依存を照合して clean に戻せる場合は関数実行を省く。評価器が正しさを保証できるのは SkyFunction が入力を依存として申告した範囲である。例えば直接ファイルを読み、存在しなかった探索先を依存に入れないと、そのファイルが作られても読者を検証できない。LAMINARIA では観測記録を介して入力を取り、値が一致した再評価もその版の読取で更新する。 [Skyframe の仕様](https://bazel.build/reference/skyframe) · [setValue][bazel]

### Shake

Build Systems à la Carte §2・§5 の `need` は依存が実行中に分かる場合を示す。Shake の `Build.hs` は、記録された依存を評価してからオーナーのキーを再実行する。例えば前半で読んだ設定で後半に読むファイルを切り替えるルールでは、旧ルールの依存を先に全部強制すると、不要になったファイルを読んでしまう。存在確認も記録できる別キーにする。順序付きの旧読取を最初に変わった値まで検証し、残りを現行ルールの実行で記録する。 [Build Systems à la Carte][build] · [Shake の Build.hs][shake]

### Adapton

PLDI 2014 §4–5 の demanded computation graph は、書き込みから依存の逆方向に dirty を伝え、`force` を受けた計算だけで値と観測を再検証する。途中の計算の値が同じなら、呼び出し側の再実行を抑えられる。論文の eager との比較では利用者が一部の出力しか要求しない操作が主な条件であり、変更を各出力に直ちに反映する条件へ倍率を移さない。再利用の正しさを別の初期状態から求めた値で判定する from-scratch consistency を採る。A6 の論理キーと読み取りで同じ性質を検査する。 [Adapton §4–6][adapton-paper] · [clean_comp][adapton] · [既存の増分研究 §2](step-29c-incremental-prior-art.md#2-ビルドシステムと自己調整計算)

### Rothermel–Harrold の回帰テスト選択

§2–4 では、新旧の制御フローグラフを同じラベルの辺で並べ、行き先や文が変わる箇所を dangerous edge として扱い、旧テストが通った辺から `TestsOnEdge` でテストを選ぶ。実際に結果が変わるかまでは予測器に要求せず、変更箇所を通ったテストが結果同じ場合も候補に入り得る。実行入力を固定する前提と旧版の正確な実行情報が必要で、静的な呼び出し辺で代用した場合に同じ精度は保証されない。本件の検査は旧・新の全テストを実行して結果差を確定し、候補の安全性も精度もその集合で採点する。 [Rothermel–Harrold §2–4][rst]

参照した論文・報告と Zig の該当節・関数の内容は [オフライン読解資料](step-29c-change-impact-offline.md) に添付した。本文の設計判断と、原文から確かめた観察を対応させている。LuaJIT、.NET、Live++、kpatch の実行中のコード差し替えは、版と公開を分ける対照として残す。 [LuaJIT][luajit] · [.NET tiered compilation][dotnet-tier] · [ReJIT][dotnet-rejit] · [Live++][livepp] · [kpatch][kpatch]


## 正本と読み取り境界の監査

| 読み取り経路 | 実際の状態・識別子 | 監査結果 |
| --- | --- | --- |
| `Snapshot::detect_changes` → `analyze_for_cache` → `Cache::compare_results` | 論理項目名、`FnFact`、`InstantiationKey`、呼び出し ABI・レイアウト、`Dependency` の観測を比較する。成果物の比較は要求と型付き根の段階 | RA/Salsa の DB や ID を前版の状態として比較していない。現行の型付き比較だけで LLVM 入力の一致は証明できない |
| `Snapshot::predict_impact` → `Inputs::capture` → `predict` | RA の構文解析は入力の採取に使用。逆引きの入力は旧 `Cache` の項目、`ItemEvidence` の論理的な呼び先、A6 のスコープ観測、成果物の根 | 逆引きは問い合わせ時に再構成する。Salsa の dependency graph は読み出していない |
| 型付き結果の公開と復元 | `Analysis` が所有型 `RustItemGraph` と成果物ルートを公開する。CAS 保存では manifest と項目本文・観測・来歴を分けて内容アドレスで参照し、`restore_cache` が復元する | A7 のキーは宣言 ID・型引数・const 引数・ABI 対象・feature の組。RA の HIR/DB 内の ID は解析中に用い、`canonical_path` や宣言の lowering で LAMINARIA の名前と型に変換する |
| 試作の `ItemHandoff::predict_typed_impact` → `read_typed_cache` → `snapshot` | `ItemHandoff::new` は LLVM ワーカーを準備する。`lock()` は `blobs/`、`facts/` と lock ファイルを作成して排他ロックを取る。`snapshot` は破損した `current.json` を見つけると新しい epoch を発行する | 問い合わせが書き込みと LLVM の準備から独立する契約を満たしていない |

監査は現行差分の経路を読んだ結果。次の実装では、同じ共有グラフを別プロセスで復元し、ファイルや項目の投入順を振って RA の一時 ID を変えても、永続項目キー・予測・変更判定が一致することを確認する。読み取り専用 API はワーカーを作らず、既存の lock ファイルを読み取り専用で開いて共有ロックを取る。ディレクトリも lock ファイルも作らない。固定した manifest と、その版が参照する fact をロック保持中に読み切る。協調する公開・GC は排他ロックによって待つ。lock や fact が外部から削除された場合は、lock のファイル同一性と manifest の世代・内容を確認し直し、世代交替なら一度だけ読み直す。参照先の欠損が残る場合や同じ世代で壊れている場合は未知として理由を返し、別世代の fact を混ぜたり修復したりしない。初回の manifest 欠損、破損、旧スキーマも区別し、修復はビルド側が行う。問い合わせ前後で CAS のファイル集合と内容が一致することも確認する。 [change.rs](../../../crates/laminaria-ir/src/ra_frontend/typed/incremental/change.rs) · [impact.rs](../../../crates/laminaria-ir/src/ra_frontend/typed/incremental/impact.rs) · [Cache と ItemEvidence](../../../crates/laminaria-ir/src/ra_frontend/typed/incremental.rs#L681) · [InstantiationKey](../../../crates/laminaria-ir/src/monomorphization.rs#L66) · [CAS の取得と保存](../../../crates/laminaria-run/src/llvm_handoff/items/artifact.rs#L239) · [ワーカーとスナップショット](../../../crates/laminaria-run/src/llvm_handoff/items.rs#L617)

## 段2独立レビュー後の採点境界

`472b163` では182ケースの採点関数を `predict_impact` から `predict_typed_impact` に変更した。前者を再採点すると A9 1661/2088、成果物133/308、object 1739/2088（取りこぼし8）、テスト110/127で変更前と一致した。後者の A9 過剰0%は増分解析と冷間解析の一致を示す。この差分は編集後の型推論、メソッド選択、単相化、項目入力の計算を行うため、影響範囲の検知の合否に含めない。

ビルド前の問い合わせが読むのは提案版の構文、名前解決、import 解決、展開結果に現れる名前、前版の共有 A6/A7 の型・選択・置換と、前版の A9 項目・object の分割である。前版の結果が無効になりうるときは名前スロットと署名を起点に候補を残す。object 分割は LAMINARIA 独自の処理である。型付き解析後の生成計画の差分は別表で検証する。 [段2の訂正と評価](step-29c-stage-2-validation.md)

## 外部部品の利用と流用済みコード

対象は Step 2.9c の Rust 共有グラフ経路と、そこで使う名前解決・展開・型推論、および同じ RA アダプタを使う既存の derive・名前解決入口。依存境界を追うために、関連する A9–A12 と入力準備も記載する。全ワークスペースの汎用ライブラリと比較計測ツールの依存一覧は [Cargo.lock](../../../Cargo.lock) と [第三者ライセンス一覧](../../../THIRD_PARTY_LICENSES.md) が正本。

前節の監査は永続化の監査だった。CAS には外部 DB は保存されていない。一方、`Snapshot::analyze_with` が `Replay::restore` で再生できない場合、`database::build_configured` が全入力のための DB を作り、`effective::capture`、`artifacts::resolve`、`lowering::lower` が RA の問い合わせ結果を解析中の判断に使っている。その状態を A6/A7 上に移すことが今回の置き換え対象である。別の `Resolution::new` も `crate_def_map` を使い、derive 登録済みの経路では同じ RA DB が展開を保持する。型付き入口が現在渡す derive 登録は空であり、この二つの呼び出し経路を区別して切り替える。 [型付き入口](../../../crates/laminaria-ir/src/ra_frontend/typed.rs#L307) · [名前解決入口](../../../crates/laminaria-ir/src/ra_frontend/resolution.rs#L142) · [既存の機能一覧と依存](../../../crates/laminaria-ir/Cargo.toml)

### 利用中の部品と状態・副作用

| 外部部品と利用箇所 | 現在の状態と寿命 | 副作用の範囲・共有グラフへの境界 |
| --- | --- | --- |
| `ra_ap_base_db`・`ra_ap_hir-ide`・Salsa。ローカル `database.rs` の `Database`、`SourceDatabase` と `impl_hir_database!` | **状態を管理。** `Storage<Database>`、入力、VFS のファイルとルート、crate graph と内部 ID、query memo、依存、DB nonce と revision。通常は `Closure` の寿命 | `ChangeWithProcMacros::apply` がファイル・ルート・crate graph・マクロ登録を更新し、読み取りでもメモと依存を変更する。cwd の取得は入力準備にある。製品の意味計算・検証でこの状態を使う箇所を置き換え、入力準備は共有グラフのソース名・設定・内容を渡す |
| `ra_ap_hir_def`・`ra_ap_hir`（名前側）。`resolution.rs`、`typed/effective.rs`、`typed/artifacts.rs`、lowering のパス解決 | **状態を管理。** ItemTree、crate/block の DefMap、名前空間別バインディング、prelude、import/glob、診断。RA の `ModuleId` 等は DB 内。Semantics にもソース→定義とマクロ呼び出しの局所キャッシュ | 解決順序や候補の有無が成果物入口・公開面と呼び先を変える。現行は `canonical_path` と `SelectedDeclaration` で一部を A6 に写す。解決器が実際に読んだ名前と探索の失敗まで A6 の同一記録経路へ移す |
| `ra_ap_hir_expand`・`ra_ap_mbe`。宣言・本文の展開、`resolution.rs::project_derives` | **状態を管理する層を含む。** マクロ定義と呼び出し、`MacroCallId`、衛生の文脈、展開の memo は RA DB。matcher の探索状態・転写は呼び出し内だが、この版の matcher は database 引数を受ける | 展開が宣言・import・マクロ定義を追加し、名前解決へ戻る。組み込みマクロは cfg・env・VFS の入力を読む。既存アダプタで登録した derive は in-process 関数を使う。DB が提供する展開状態と解決の往復を移し、matcher と転写は利用可能なコードをそのまま基にする |
| `ra_ap_hir_ty`・`ra_ap_hir-analysis`・`ra_ap_hir`（型側）。`Semantics::{type_of_expr, resolve_path_with_subst, resolve_method_call_as_callable}` 等 | **状態を管理。** 署名・型・式ごとの結果と選択を DB が memo 化。`InferenceContext`／`InferenceTable` は一つの本体で型変数、制約、調整、候補、trait obligations を保持。`ExprId` 等は本文内の arena | 表現上は読み取りでも推論・選択・インターン・メモが走る。型、型調整、フィールド・メソッドの選択、置換が lowering と A7 の単相化要求へ影響する。本文内の作業状態は局所でよく、再利用する推論結果と読み取りは A6 が所有する |
| `ra-ap-rustc_next_trait_solver`・`ra-ap-rustc_type_ir` 等（RA 経由の固定 0.170.1） | **状態を管理する接続を含む。** solve の探索グラフ・候補・暫定値は goal 評価内。`DbInterner::with_global_cache` は外部 RA のスレッドローカル `GlobalCache` を DB nonce と Salsa revision で区切る。同じファイルの `GLOBAL_DB` に現在の DB 参照を一時的に登録する。正規化型や引数は RA 側でインターン | キャッシュのヒット、候補探索・循環の扱いが選択結果を左右する。solver の汎用アルゴリズムと Interner の接続を分け、LAMINARIA の型・環境・候補観測を使う接続へ移す。RA のスレッドローカルキャッシュを共有グラフ上の再利用に使わない |
| `ra-ap-rustc_lexer`・`ra-ap-rustc_parse_format` 0.180.0、`ra_ap_parser`・`ra_ap_syntax`、`syn` | **コンパイル状態を管理しない入口。** トークン、パーサーの探索、構文木は渡した文字列と版から呼び出し側が保持する。構文木のアロケーションや実装内部の共有はある | 入力文字列・edition からトークン・構文木・診断を作る。依存ライブラリとして残す。Salsa に接続した `parse_or_expand` はこの行のパーサー入口に含まない |
| `ra_ap_cfg`・`ra_ap_span`・`ra_ap_tt`・`ra_ap_syntax-bridge`・`ra_ap_intern`、`proc-macro2`・`quote` | **接続により異なる。** cfg 評価、トークン木変換、quote は呼び出し入力で実行できる。RA の `Symbol` はプロセスのグローバル intern 表を使い、`EditionedFileId` や展開の衛生文脈には DB と結び付く型がある | 文字列・スパン・トークン木の変換は流用を続ける。intern のアドレスや内部番号を共有グラフ ID として比較・保存しない。状態を参照するスパン・衛生・ファイル API は owned な来歴へ変換し、必要なら該当する変換コードを移植する |
| 移植済みの `serde_derive` 1.0.228 と `thiserror-impl` 1.0.69。ローカル `vendor` と `derives.rs` | **展開関数自体は呼び出し内。** `syn` 入力から生成トークンを返すローカル移植済みコード。`ProcMacroExpander` の現行登録表と展開の memo は RA DB 側 | 展開結果と診断を返す。製品の展開関数は外部 DB・環境引数を参照せず、テスト時のみ呼び出しカウンターを持つ。登録・来歴記録・再利用を A6 に移し、既存の展開ライブラリを呼ぶ |
| `ra-ap-rustc_abi` のレイアウト演算、`serde`／`serde_json`・`sha2`・`miniz_oxide`・`object` の利用 | **演算・変換の作業状態。** 入力の型配置、値、bytes、object 書き出しに対する演算。実際の型レイアウト memo は HIR の問い合わせ、CAS の索引・公開権限は LAMINARIA 側 | 同じロジックを流用し、必要な型構造・対象レイアウトを owned な問い合わせから渡す。直列化・圧縮・ハッシュや object 変換のライブラリは CAS のキー・公開・無効化を決めない |
| 固定した rust-src・serde_core の入力、`tar`、LLVM ワーカー、`ld.lld` | **ファイル・プロセスの作業状態。** `typed/sources.rs` は検証済み archive を呼び出し元の scratch に展開し、ソースを `OwnedCrate` に読む。LLVM は対象別入力から job を処理し、LLD が A12 のリンクを書き出す | 入力準備は FS を読み、一時ファイルを作る。生成側は object と完成ファイルを作る。名前解決や増分の正本は保持しない。A9 の切り出しと CAS 公開は LAMINARIA が担当する |

上流側で確認した入口は、RA の `impl_hir_database!`、`DefMap`、`SemanticsImpl`、`infer_query_with_inspect`、`InferenceTable`、`DbInterner` と `tls_cache`、`Symbol::intern`、`mbe::matcher::match_loop`。この監査では該当する RA 一式の配布アーカイブを `Cargo.lock` と照合した。RA は `28ea28964d5e8630bceedf6edb1bc86b325add4a`。Salsa の実際の 0.28.7 配布元の VCS 情報は `429aa6c052b686d5710bbec0a12f6ba802beadf1`。前節の研究用リビジョン `18f1f7c…` と比較すると `backdate.rs` と上記二つのテストは同一、`maybe_changed_after.rs` は差がある。移植元はロックした配布版を基準にする。 [HIR の DB マクロ](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-ide/src/impl_db_macro.rs) · [Semantics](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir/src/semantics.rs#L162) · [HIR の型推論](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-ty/src/infer.rs#L121) · [InferenceTable](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-ty/src/infer/unify.rs#L146) · [solver の DB 接続](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-ty/src/next_solver/interner.rs#L1016) · [Symbol の intern 表](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/intern/src/symbol.rs#L133) · [MBE matcher](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/mbe/src/expander/matcher.rs#L624) · [次世代ソルバーの配布ソース](https://docs.rs/crate/ra-ap-rustc_next_trait_solver/0.170.1/source/src/solve/search_graph.rs) · [ロックした Salsa の検証経路](https://github.com/salsa-rs/salsa/blob/429aa6c052b686d5710bbec0a12f6ba802beadf1/src/function/maybe_changed_after.rs)

### 流用済みのソースと、ライブラリ使用との区別

| 現行コード | 流用したもの | 現在の状態との関係 |
| --- | --- | --- |
| `ra_frontend/database.rs` | RA の `hir-ide/src/test_db.rs` の `TestDB` 由来のソース DB ストレージ・委譲メソッド。第2.6aで適応 | ローカルにコードはあるが、フィールドは `salsa::Storage` と RA の `Files`・`CratesMap`。状態まで移した例ではない |
| `vendor/serde_derive`・`vendor/thiserror_impl` | 上流の Rust の展開コードをホスト関数に適応。第2.6cの `0b8a1d8` で導入 | 局所作業状態を持つ実装の移植例。RA の登録・展開キャッシュは上表のとおり残る |
| `rust_frontend` の matcher・公開範囲投影、`typed/incremental.rs`・`reads.rs` の再生 | Step 2.8b の論理トークンの扱い、Step 2.9c の観測・再生は上流との比較を経た LAMINARIA 側の実装 | 参照した規則や既存ライブラリを使うことと、上流実装のコードを移植したことを区別する。調べた経路と出典記録では rustc の red-green、Salsa の early cutoff、RA の推論本体のコード移植は確認できなかった |

[ローカル DB 実装](../../../crates/laminaria-ir/src/ra_frontend/database.rs#L18) · [上流 TestDB](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-ide/src/test_db.rs#L20) · [derive の導入記録](step-26c-proc-macro-derives.md) · [トークンの調査記録](step-28b-host-build-actions.md)

## A6/A7 上への移植計画

コード流用を基本とする。移植する関数は、固定版のソースを起点に制御フロー・比較順・診断や曖昧性の扱いを確認する。内部の DB 読み書き・インターン・キャッシュを呼び出し箇所まで追い、LAMINARIA の読者 API と保存先に書き換える。移植単位ごとに元ファイル・リビジョンまたは配布版・関数・変更箇所とライセンスを記録し、実装時に `THIRD_PARTY_LICENSES.md` と設計・テストの対応表を更新する。コンテナや DB 全体をローカルにコピーするだけでは、状態を移したことにならない。

| 順序と到達点 | 持ち込むコードと変更する接続 | A6/A7 上の状態・確認する結果 |
| --- | --- | --- |
| 1. 共有グラフで旧結果を検証できる | rustc の `DepGraph::try_mark_previous_green`・`alloc_and_color_node` と、Salsa の `backdate_if_appropriate`・`verify_memo`／深い検証のコードを、既存 `Cache`・`Replay`・`Reads` に移す。rustc の前版ノードからの読み取り順、最初の red での打ち切り、値比較を保つ。Salsa の同値時に値の版を保つ処理と、再検証の後も新版の依存を残す処理を移す | 問い合わせ種別＋論理キー、値の内容アドレス、順序付きの読み取り、検証版、評価中・確定状態を既存の受領書に持つ。個々の入力を読み取り順に検証し、durability による階層単位の省略は使わない。失敗した旧仕事と暫定値を再利用しない。既存の `rustc_clean` 相当と Salsa の同値・循環回復のテストを移して確認する |
| 2. 展開と名前解決が owned な宣言を返す | RA の `file_item_tree_query` の投影、`DefCollector::{collect, resolve_imports, resolve_macros}`、`resolve_path_fp_with_macro` と可視性・スコープ探索を流用する。マクロは `macro_arg`／`macro_expand` の入力分解、実際に必要な `ra_ap_mbe` の matcher・転写を持ち込む。既存の構文 AST と derive 関数は利用する。Salsa tracked 呼び出しは、A6 の入力を読み観測を記録する呼び出しへ書き換える | A6 のソース来歴・所有元・名前空間・名前、論理宣言と候補、衛生の来歴、展開トークンと投影を保持する。作業リストと arena は一回の解決内に置く。正負の名前検索、cfg、外部入力と glob 列挙を記録し、別所有元と同じ所有元の未読者を区別できることを確認する。型付き入口と既存 `Resolution`／derive 入口を同じ解決器へ接続する |
| 3. 名前解決済みの本文から owned な型・選択・単相化要求を返す | RA の `infer_query_with_inspect` から本体の `collect_fn`・`infer_body`、`infer_expr`／`infer_pat`、`InferenceTable`、coercion、`lookup_probe` と method/trait 候補選択を、対応する構文と型から順に移植する。次世代 solver は canonical goal、探索の循環処理、暫定結果とキャッシュの確定コードを流用する。型インターンと `DbInterner` の DB/TLS への接続を owned な型・制約とグラフの問い合わせに差し替える。状態管理から切り離せる型演算・ABI 演算は既存ライブラリを使う | 一時型変数・unification・obligation の作業状態は本文または goal に局所化する。再利用する確定型・調整・候補と選択・置換・layout は A6 へ発行し、A7 はそれを既存の `InstantiationKey` に解決する。solver の再利用は canonical goal、param env、対象、実際に読んだ impl 集合などで照合する。所有元・通過するスレッド・内部 ID の再割り当てが変わっても同じ結果を確認する |
| 4. 製品入口を切り替え、外部状態への到達を除く | 冷間・増分の実運用入口、公開面の問い合わせ、既存 derive 経路の順に、現在の RA 側と対照して機能を切り替える。比較用の旧 DB はテストの入力として使える。切替済みの製品入口で旧 DB へフォールバックする経路を残さず、不要になった `salsa`・`ra_ap_base_db`・HIR DB 駆動の依存を製品のリンク対象から外す | 一つの閉包内で各項目を一度だけ解析・単相化する。A9/A10 は成果物に必要な項目のみを LLVM へ渡す。既存テストと独立冷間の結果、名前追加や境界ごとの反例、オフライン CI、資源計測で確認する。依存除去は import の検索だけで済ませず、既存入口で実行して結果と状態の出所を確認する |

影響範囲の索引は、移植された名前解決・展開が共有グラフに記録する証拠を読む。変更検知側で `green` と判断したことや再実行を短絡したことは、影響候補を除外する条件にしない。正解と評価は「独立冷間による精度の評価」に従う。暫定候補や未収集の外部入力を確定値にする境界、同値でも依存先が入れ替わる三版の編集、検索で空だった名前の追加、ABI と型が異なる特殊化、同じ CAS の別成果物要求を、各段の比較ケースに含める。

先に固定するのは状態の持ち主、観測の境界、現行入口との照合方法。移植する個々の補助関数と arena の表現は、実際の依存を追って決める。今回の提出物はこの表と計画までで、コード・依存宣言・正式なテストはまだ変更していない。

### 段2から段3へ渡す A6 の入力

`infer_query_with_inspect` は `def.resolver`、`Body::of` の `ExpressionStore`、generic owner を読み、推論コンテキストの作成時に trait 環境を読む。この読み取り口を A6 の所有データの取得に差し替える。論理キーは問い合わせの種別と正規化した宣言・展開の識別子からなる。必要な edition と設定・対象の値を、以下の単位で別々に観測する。内容アドレスには値を置き、意味が変わらない入力の配置変更は来歴だけに記録する。式・パターン・束縛のインデックスは本文の内容アドレス内で局所的に使う。別の本文のインデックスを比較せず、位置やスパンは出典に保持する。 [推論の入力](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-ty/src/infer.rs#L125-L143)

| 現時点で特定した状態 | A6 のキーと値 | 読み取りの記録 | 流用・移植する上流関数 | 確認 |
| --- | --- | --- | --- | --- |
| 本体の式表現 | `Body(owner, edition)`。展開後の式・パターン・束縛・型参照の arena、引数、root、別参照の source map。owner に展開で生成された宣言の来歴を含む | owner の本文トークン、マクロ定義・呼び出し・外部入力、cfg を実際の読み取り順に記録。推論は `Body` の意味値と source map の必要な部分を区別して読む | [Body::with_source_map と Body::of](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-def/src/expr_store/body.rs#L90-L142) の arena 生成と [infer_query_with_inspect](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-ty/src/infer.rs#L125-L143) の受け取り | 直接・展開後の同じ式、局所改名、引数パターン変更で意味値と出典を RA の固定版と照合。キャッシュ再起動とファイル投入順の変更で旧 RA ID の混入を検出 |
| 式スコープと resolver | `ExprScopes(store_owner, edition)`。store owner は本文・シグネチャ・variant を区別。式→局所スコープ、親、束縛・ラベル・ブロック・衛生の連鎖 | `Body` または型参照の store と、それを囲む宣言／モジュールを読む。名前照会ではスコープ内の不在、探索をやめた束縛、外側へ抜けた時だけ import/prelude の読者を記録 | [ExprScopes::{body_expr_scopes,sig_expr_scopes,of,scope_chain}](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-def/src/expr_store/scope.rs#L67-L151) と [Resolver::update_to_inner_scope_ と reset_to_guard](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-def/src/resolver.rs#L905-L965) | 入れ子ブロック・shadowing・macro hygiene・名前不在→追加。外側を隠したままなら外側への読取を作らない。ブロック退出後に束縛が漏れない |
| シグネチャ | `Signature(callable, edition)`。引数、結果、binder、opaque、ABI と qualifier。公開性・本文・型の物理配置は別 fact | 型参照の store、generic binder、解決した型と alias、lifetime elision・opaque の入力、実際に必要だった lang item を記録。callable が constructor の場合も値を別々に置く | [callable_item_signature、fn_sig_for_fn、TyLoweringContext](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-ty/src/lower.rs#L3081-L3129) | 本文や可視性だけでは署名を再生成しない。引数／戻り型・別名・binder を変えた時、実際の読者を再検証。型配置だけの編集を別ケースにする |
| trait 環境 | `TraitEnv(generic_owner)`。継承した where 条件、暗黙の `Sized`、関連型境界、実効的な param clauses。具体 goal は canonical substitution と環境の値を別に参照 | `GenericPredicates` のうち自分と親の binder・境界、それを解決するスコープ、lang item の存在・不在、読んだ関連型を記録。solver が読んだ impl の bucket は次行の依存 | [trait_environment_query、generic_predicates、param_env_from_predicates](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-ty/src/lower.rs#L2803-L2875) | 暗黙／明示 `Sized`、`?Sized`、親 trait 境界と関連型の編集を比べ、環境と goal の結果、読者が独立冷間と一致することを確認 |
| impl の索引 | 新版の依存閉包全体に対する **一つの共有索引**。`Inherent(receiver_head)`、`Trait(trait, receiver_head)`、`Blanket(trait)` が bucket、値は正規化宣言 ID と完全な impl ヘッダー（置換を含む）の集合。所有元は来歴、block は適用できるスコープを限定するメタデータ | 実際に列挙した bucket は空でも記録。候補を試すときは receiver の置換、適用可能な block・可視性／coherence、選んだ impl とそのシグネチャ・trait 環境を記録。impl の追加・削除では変更した bucket の値を更新する | [InherentImpls::collect_def_map／for_self_ty](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-ty/src/method_resolution.rs#L578-L642) と [TraitImpls::collect_def_map／for_trait_and_self_ty](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-ty/src/method_resolution.rs#L694-L873) の候補構成・照合を移す。版ごとの `for_crate`／`for_crate_and_deps` に代わり、閉包の索引から適用範囲で絞る | ダイヤモンド依存で同じ impl が一度だけ登録されること、crates・block 間の候補制限、blanket・完全／部分特殊化、空の bucket への追加で正しい読者のみが再計算されること。二つの成果物と投入順の変更で同一の索引と選択を照合 |
| lang item | `LangItem(prelude_scope, item_kind)`。値は到達可能な正規宣言と解決の優先順 | `InferContext` に渡す表を個別キーの読み取りに置き換える。要求名、実際に探索した extern prelude、候補の属性と不在を記録。`no_std`、`no_core`、sysroot の差し替えは解決を変えた場合に波及する | [InferenceContext::new](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-ty/src/infer.rs#L1437-L1460) と [lang_items、crate_lang_items](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-def/src/lang_item.rs#L144-L171) | `Sized` の置換と消失、prelude 差し替え、無関係な lang item 一件の追加。以前検索に失敗した読者も照合し、無関係な型付けは再利用 |
| 属性と属性フラグ | `Attr(owner, attr_kind)`、フィールドでは `Attr(field, attr_kind)`。実効値と、問い合わせ時に得た確認済み不在 | 展開後の属性と、その属性に達する `cfg_attr` の実読値、必要時はアクセス側の論理所有元を記録。Query が実装上まとめてフラグを計算しても、読者は使ったフラグの投影を読む | [has_applicable_non_exhaustive](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-ty/src/infer.rs#L2623) と [AttrFlags::{query,query_field} と collect_attrs](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-def/src/attrs.rs#L609-L638) | `non_exhaustive` を直接・cfg_attr・展開で加除し、同一／外部所有元の構築と網羅性を比較。推論で参照しない属性を変えた対照も置く |
| フィールドの型 | `FieldTy(variant, field)`。binder 付きの宣言型、`Fields(variant)` はリテラル等で全列挙した場合の集合。物理配置は別の `Layout` | variant、宣言型と binder、使ったフィールドまたは全列挙、明示した型引数とデリファレンス候補を記録。暗黙 deref と tuple/index フィールドの違いを保持する | [リテラルの field_types 使用](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-ty/src/infer/expr.rs#L998-L1010)・[lookup_field](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-ty/src/infer/expr.rs#L1587-L1665)、[field_types_query と field_types_with_diagnostics](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-ty/src/lower.rs#L1946-L1990) | 選んだフィールド／別フィールド、全列挙したリテラル、generic な tuple struct、明示型引数への置換を別に照合する |
| 宣言の型とジェネリクスの既定値 | `DeclaredTy(declaration, type_or_value_namespace)`、`GenericDefault(generic_owner, parameter)`。値は binder 付きの型または const default | const/static の宣言型、型パスの探索、別名、親 binder と実際に使った既定値を読む。明示引数で上書きする呼び出しでは使わなかった既定値を依存に入れない | [collect_const_or_static](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-ty/src/infer.rs#L1783-L1796)、[パスの型と置換](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-ty/src/infer.rs#L2355-L2377)、[generic_defaults_with_diagnostics](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-ty/src/lower.rs#L3003-L3073) | const 型の編集、別名の差し替え、既定の型・const、明示引数を固定した対照。呼び出しと A7 実体の一致を確認 |
| impl の自己型と trait 参照 | `ImplSelfTy(impl)`、`ImplTraitRef(impl)`。完全なヘッダーと binder、自己型・trait 引数・極性。索引に入れる簡略自己型と別に保存 | impl ヘッダー、alias の選択、型・const 引数、predicate と対象 trait の確認済み不在を記録。解決不能な trait 参照は有効な候補に登録しない | [impl_self_ty_query](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-ty/src/lower.rs#L1827-L1857)、[impl_trait_query](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-ty/src/lower.rs#L1493-L1526)、[DbInterner::impl_trait_ref](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-ty/src/next_solver/interner.rs#L1648-L1665) | receiver の頭が同じで型引数が異なる完全／部分特殊化、trait alias の選択の切り替え、負の impl と default impl を照合 |
| 入れ子の定数、opaque の隠れた型、upvar | `AnonConstInfer(store_owner, syntax_site, binder)`、`HiddenTy(opaque_owner, slot, opaque_kind)`（RPIT・TAIT）、`Upvars(body_owner, closure_site)`。const 評価値と型結果は別 | 子 const の所有元が本文内か署名か、opaque の定義元と slot、実際に捕捉した外側の束縛・投影と capture mode を記録する。循環フォールバックの空／エラーは、現在版の確定型や不在の証拠に使わない | [merge_anon_consts と InferenceResult::of](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-ty/src/infer.rs#L1628-L1647)、[type_of_opaque_hir_typeck](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-ty/src/next_solver/interner.rs#L1918-L1937)、[upvars_mentioned と body_upvars_mentioned](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-def/src/upvars.rs#L74-L107)、[analyze_closure と final_upvar_tys](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-ty/src/infer/closure/analysis.rs) | 本文内と署名の匿名定数を同時に置き、所有元への誤った merge を検出。RPIT/TAIT の循環・実際の隠れ型差、closure が一部の構造体フィールドの捕捉方法だけを変える例を別々に照合 |
| intern された値 | `interned_value(kind, canonical_value)`。symbol、型・型引数、定義場所、macro call と衛生を区別する | 値を正規化する入力と、逆参照で読んだ内容アドレスを記録する。arena 番号・ポインタの同値は前提に使わない | [Symbol::intern と as_str](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/intern/src/symbol.rs#L133-L173)、[infer の opaque loc](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-ty/src/next_solver/interner.rs#L1918) | 逆順投入・別プロセス・同名別 binder で、キーと再利用の一致・不一致を確認 |
| solver スレッドローカルキャッシュ | `solver_goal(goal, param_env, target_inputs)`。確定値を A6 に発行し、評価中の stack と table は呼び出しごとの作業領域 | キャッシュの hit でも goal の値と参照した impl・環境を記録する。TLS の DB nonce／revision を持ち込まない | [DbInterner::with_global_cache と tls_cache::reinit_cache](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-ty/src/next_solver/interner.rs#L1016-L1023) | スレッド交替、世代交替、循環の暫定値、同じ goal で環境だけ変更する例を照合 |
| edition | `edition(owner)`。本文・ファイルで実効 edition が違えば個別に読む | `InferenceContext` の edition と FileText の解析版を記録し、同値時は該当値を保持 | [InferenceContext::new](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-ty/src/infer.rs#L1454) | 同じ本文の edition だけを変えて、パターン規則の違いと無関係な読者の再利用を検査 |
| target | `target_feature(target, feature)`、`target_layout(target)`。関数側属性と対象側の可否を分ける | 架構・data layout・必要な CPU feature の実読と入力欠損を記録。target 設定全体を指紋にしない | [InferenceContext::target_features と data_layout](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-ty/src/infer.rs#L1587-L1606) | 対象の feature または pointer 幅だけ変え、関数属性だけの変更とは別に比較 |
| 入力 Crate | `crate_source(owner, field)`。data・extra data・workspace の各投影、cfg・env はキーごと | 依存 alias、root、origin、対象、使った cfg／env を区別し、未読フィールドを無視する | [Crate の生成 getter](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/base-db/src/input.rs#L498-L514) | 未読の env・cfg 変更では同じ結果を再利用し、使われた alias を替えると読者が更新される |
| 入力 FileText | `file_text(file)` | 論理ファイルの bytes とファイルがない場合を記録 | [FileText と SourceDatabase::file_text](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/base-db/src/lib.rs#L217-L241) | 空ファイルと不在、同名の別 owner を比較 |
| 入力 FileSourceRootInput | `file_source_root(file)` | ファイルから root への所属だけを記録 | [FileSourceRootInput と getter](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/base-db/src/lib.rs#L224-L229) | bytes が同じファイルを root 間で移す |
| 入力 SourceRootInput | `source_root_member(root, virtual_path)`。列挙は `source_root_entries(root)` | VFS 相対パスの存在・不在、列挙を分ける | [SourceRootInput](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/base-db/src/lib.rs#L230-L235) | 不在パスにファイルを追加し、別名の検索を再利用 |
| 入力 LocalRoots | `root_set(closure, local)` | ローカル root の列挙を実際に読むときだけ記録 | [LocalRoots::get と roots の生成 getter](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/base-db/src/lib.rs#L211-L215) | 個別ファイル読み取りとローカル root 列挙を分離 |
| 入力 LibraryRoots | `root_set(closure, library)` | ライブラリ root の列挙、有無と実効内容。更新されないという推測を使わない | [LibraryRoots::get と roots の生成 getter](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/base-db/src/lib.rs#L203-L207) | 同じパスでライブラリ版だけ更新する |
| 入力 AllCrates | `crate_members(closure)` | 列挙が必要な問い合わせのみ依存し、owner 単独の読み取りとは分離 | [AllCrates と all_crates](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/base-db/src/lib.rs#L334-L364) | 無関係な owner の追加で個別の本文を再利用 |
| 入力 ProcMacros | `proc_macro_provider(owner, name)` | provider 実体・名前ごとの有無・信頼できる実行入力を記録 | [ProcMacros::get_for_crate](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-expand/src/proc_macro.rs#L117-L136) | 同名提供者の入れ替えと未使用 provider の追加 |
| 入力 ExpandProcAttrMacros | `expand_proc_attrs(analysis_mode)` | 属性マクロの展開方針を、その方針を参照する展開だけで読む | [ExpandProcAttrMacros::enabled の生成 getter](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-def/src/lib.rs#L108-L119) | 展開禁止の版と許可の版の観測が混ざらない |
| 補助 parse（parse） | `parse(file, edition)` | ファイル bytes と editionをキーと値の観測に残す | [parse](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/base-db/src/editioned_file_id.rs#L23) | 同じ文字列を edition 別に構文解析を同じ版の上流と独立冷間の両方で照合 |
| 補助 parse_errors（parse_errors） | `parse_errors(file, edition)` | 構文結果・失敗トークンをキーと値の観測に残す | [parse_errors](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/base-db/src/editioned_file_id.rs#L32) | 区切りを壊し診断が変わることを同じ版の上流と独立冷間の両方で照合 |
| 補助 source_root_crates（root_members） | `root_members(root)` | ファイルルートと登録宣言の根の集合をキーと値の観測に残す | [source_root_crates](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/base-db/src/lib.rs#L370) | root を移して旧所属が消えるを同じ版の上流と独立冷間の両方で照合 |
| 補助 destructor（destructor） | `destructor(adt)` | Drop の trait 候補・負の候補をキーと値の観測に残す | [destructor](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-analysis/src/drop.rs#L22) | Drop impl の追加と無関係な型を同じ版の上流と独立冷間の両方で照合 |
| 補助 dyn_compatibility_violations（dyn_violations） | `dyn_violations(trait)` | 親 trait・関連項目と違反理由をキーと値の観測に残す | [dyn_compatibility_violations](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-analysis/src/dyn_compatibility.rs#L130) | メソッドの generic を増やすを同じ版の上流と独立冷間の両方で照合 |
| 補助 generics_require_sized_self（requires_sized_self） | `requires_sized_self(item)` | Self と Sized の述語をキーと値の観測に残す | [generics_require_sized_self](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-analysis/src/dyn_compatibility.rs#L331) | Sized bound のある項目のみ変わるを同じ版の上流と独立冷間の両方で照合 |
| 補助 layout_of_ty_query（type_layout） | `type_layout(type, target)` | 実効レイアウト・フィールド型・対象の配置をキーと値の観測に残す | [layout_of_ty_query](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-analysis/src/layout.rs#L76) | 同型で target を変更を同じ版の上流と独立冷間の両方で照合 |
| 補助 layout_of_adt_query（adt_layout） | `adt_layout(adt, args, target)` | repr・variant・binder・フィールド配置をキーと値の観測に残す | [layout_of_adt_query](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-analysis/src/layout/adt.rs#L25) | repr とフィールド順を別に編集を同じ版の上流と独立冷間の両方で照合 |
| 補助 target_data_layout_query（target_layout） | `target_layout(target)` | 対象の配置文字列と取得失敗をキーと値の観測に残す | [target_data_layout_query](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-analysis/src/layout/target.rs#L9) | 同対象名で pointer 幅を変更を同じ版の上流と独立冷間の両方で照合 |
| 補助 specializes_query（specializes） | `specializes(impl, other)` | 二つのヘッダー・述語・正規化をキーと値の観測に残す | [specializes_query](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-analysis/src/specialization.rs#L42) | 重なる generic impl の順序を同じ版の上流と独立冷間の両方で照合 |
| 補助 of（import_map） | `import_map(module_scope)` | 可視宣言・再公開・名前空間の集合をキーと値の観測に残す | [of](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-def/src/import_map.rs#L67) | 可視性切替後に alias が見つかるを同じ版の上流と独立冷間の両方で照合 |
| 補助 file_item_tree_query（file_items） | `file_items(file, edition)` | 展開後のヘッダー・属性・読んだ cfgをキーと値の観測に残す | [file_item_tree_query](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-def/src/item_tree.rs#L141) | 本文編集でヘッダーを再利用を同じ版の上流と独立冷間の両方で照合 |
| 補助 block_item_tree_query（block_items） | `block_items(owner, block)` | ブロックの項目・展開位置をキーと値の観測に残す | [block_item_tree_query](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-def/src/item_tree.rs#L192) | 無名 const 内で impl を追加を同じ版の上流と独立冷間の両方で照合 |
| 補助 definition（extern_crate_definition） | `extern_crate_definition(extern_decl)` | 依存 alias と選ばれた版の有無をキーと値の観測に残す | [definition](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-def/src/lib.rs#L765) | 同名別版と不在を同じ版の上流と独立冷間の両方で照合 |
| 補助 include_macro_invoc（include_origin） | `include_origin(file)` | include の呼び出し位置とファイルの由来をキーと値の観測に残す | [include_macro_invoc](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-def/src/lib.rs#L1558) | 同じファイルを二地点へ includeを同じ版の上流と独立冷間の両方で照合 |
| 補助 def_map（def_map） | `def_map(producer)` | 生成アクセサーの宣言マップの内容値をキーと値の観測に残す | [def_map](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-def/src/nameres.rs#L392) | local 情報だけの変更を分離を同じ版の上流と独立冷間の両方で照合 |
| 補助 crate_local_def_map（root_scope） | `root_scope(owner)` | モジュール表・prelude・探索の空をキーと値の観測に残す | [crate_local_def_map](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-def/src/nameres.rs#L398) | prelude 差し替えと shadowingを同じ版の上流と独立冷間の両方で照合 |
| 補助 block_def_map（block_scope） | `block_scope(owner, block)` | 局所宣言・import・衛生をキーと値の観測に残す | [block_def_map](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-def/src/nameres.rs#L432) | ブロックを抜けると束縛が消えるを同じ版の上流と独立冷間の両方で照合 |
| 補助 query_with_diagnostics（assoc_with_diagnostics） | `assoc_with_diagnostics(owner)` | 関連項目候補とその診断をキーと値の観測に残す | [query_with_diagnostics](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-def/src/nameres/assoc.rs#L49) | 名前衝突で診断を確定を同じ版の上流と独立冷間の両方で照合 |
| 補助 of（assoc_items） | `assoc_items(owner)` | 関連項目・順序と構造をキーと値の観測に残す | [of](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-def/src/nameres/assoc.rs#L116) | 関連型を追加した候補だけ更新を同じ版の上流と独立冷間の両方で照合 |
| 補助 query（unstable_features） | `unstable_features(owner)` | 機能名ごとの有効値と根属性をキーと値の観測に残す | [query](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-def/src/unstable_features.rs#L51) | 未使用の feature 変更を分離を同じ版の上流と独立冷間の両方で照合 |
| 補助 field_visibilities（field_visibility） | `field_visibility(variant, field)` | フィールドの scope と公開範囲をキーと値の観測に残す | [field_visibilities](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-def/src/visibility.rs#L292) | 子のアクセス可否のみ変化を同じ版の上流と独立冷間の両方で照合 |
| 補助 assoc_visibility（assoc_visibility） | `assoc_visibility(assoc_decl)` | 関係する trait・impl・モジュールをキーと値の観測に残す | [assoc_visibility](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-def/src/visibility.rs#L333) | 関連項目の可視性を変更を同じ版の上流と独立冷間の両方で照合 |
| 補助 decl_macro_expander（macro_matcher） | `macro_matcher(macro_definition)` | matcher・転写・editionをキーと値の観測に残す | [decl_macro_expander](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-expand/src/declarative.rs#L100) | 同じ名前の規則を差し替えを同じ版の上流と独立冷間の両方で照合 |
| 補助 parse_macro_expansion（parse_expanded） | `parse_expanded(invocation)` | 展開トークン・文脈・構文診断をキーと値の観測に残す | [parse_macro_expansion](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-expand/src/lib.rs#L508) | 生成構文のエラーを比較を同じ版の上流と独立冷間の両方で照合 |
| 補助 macro_arg（macro_arg） | `macro_arg(invocation)` | 引数トークン・derive 入力と衛生をキーと値の観測に残す | [macro_arg](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-expand/src/lib.rs#L557) | 引数だけ変えて定義は再利用を同じ版の上流と独立冷間の両方で照合 |
| 補助 expand_proc_macro（proc_macro_expansion） | `proc_macro_expansion(invocation, provider)` | 提供物・実読環境・入力トークンをキーと値の観測に残す | [expand_proc_macro](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-expand/src/lib.rs#L755) | 同名提供物への差し替えを同じ版の上流と独立冷間の両方で照合 |
| 補助 proc_macro_span（macro_span） | `macro_span(invocation)` | マクロの呼び出し元・衛生の位置をキーと値の観測に残す | [proc_macro_span](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-expand/src/lib.rs#L986) | 意味同値の位置移動を同じ版の上流と独立冷間の両方で照合 |
| 補助 ast_id_map（syntax_id_map） | `syntax_id_map(syntax_owner)` | 構文投影、子の来歴と版の対応をキーと値の観測に残す | [ast_id_map](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-expand/src/lib.rs#L1771) | 再パースの前後で論理 ID を確認を同じ版の上流と独立冷間の両方で照合 |
| 補助 get_for_crate（proc_macro_provider） | `proc_macro_provider(owner)` | 提供者の登録・資産の内容指紋をキーと値の観測に残す | [get_for_crate](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-expand/src/proc_macro.rs#L133) | 提供物追加と無関係な ownerを同じ版の上流と独立冷間の両方で照合 |
| 補助 real_span_map（source_span_map） | `source_span_map(file)` | 元ファイル・展開トークンの来歴をキーと値の観測に残す | [real_span_map](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-expand/src/span_map.rs#L54) | 別の include 位置で対応が変わるを同じ版の上流と独立冷間の両方で照合 |
| 補助 const_eval_discriminant_variant（discriminant） | `discriminant(variant, target)` | 明示・暗黙値と直前の variantをキーと値の観測に残す | [const_eval_discriminant_variant](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-ty/src/consteval.rs#L445) | 先頭 variant の値変更を同じ版の上流と独立冷間の両方で照合 |
| 補助 const_eval_query（const_value） | `const_value(owner, args, target)` | 定数の本文と型・置換・実読定数をキーと値の観測に残す | [const_eval_query](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-ty/src/consteval.rs#L500) | 定数の推移依存を変更を同じ版の上流と独立冷間の両方で照合 |
| 補助 anon_const_eval_query（anon_const_value） | `anon_const_value(owner, site, args)` | 匿名定数の局所本文と binderをキーと値の観測に残す | [anon_const_eval_query](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-ty/src/consteval.rs#L539) | 配列長を変更を同じ版の上流と独立冷間の両方で照合 |
| 補助 const_eval_static_query（static_initializer） | `static_initializer(declaration, target)` | 静的初期値と配置をキーと値の観測に残す | [const_eval_static_query](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-ty/src/consteval.rs#L579) | 静的データの型・値を別々に編集を同じ版の上流と独立冷間の両方で照合 |
| 補助 const_param_types_with_diagnostics（const_param_types） | `const_param_types(owner, trait_env)` | const parameter の型参照と診断をキーと値の観測に残す | [const_param_types_with_diagnostics](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-ty/src/lower.rs#L1894) | const binder の型だけ変更を同じ版の上流と独立冷間の両方で照合 |
| 補助 supertraits_info（supertraits） | `supertraits(trait)` | 直接の親、binder、循環をキーと値の観測に残す | [supertraits_info](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-ty/src/lower.rs#L2025) | ひし形の親 trait と循環を同じ版の上流と独立冷間の両方で照合 |
| 補助 resolve_type_param_assoc_type_shorthand（assoc_shorthand） | `assoc_shorthand(param, name)` | 型パラメータの実効束縛と不在候補をキーと値の観測に残す | [resolve_type_param_assoc_type_shorthand](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-ty/src/lower.rs#L2116) | 同名の関連型を追加を同じ版の上流と独立冷間の両方で照合 |
| 補助 type_alias_bounds_with_diagnostics（alias_bounds） | `alias_bounds(alias, trait_env)` | 親・関連型の bound と診断をキーと値の観測に残す | [type_alias_bounds_with_diagnostics](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-ty/src/lower.rs#L2282) | alias の where 条件を変更を同じ版の上流と独立冷間の両方で照合 |
| 補助 query_with_diagnostics（generic_predicates） | `generic_predicates(owner)` | 自分と親の binder・述語・診断をキーと値の観測に残す | [query_with_diagnostics](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-ty/src/lower.rs#L2625) | 親の where 条件を入れ替えを同じ版の上流と独立冷間の両方で照合 |
| 補助 mir_body_for_closure_query（closure_ir） | `closure_ir(owner, closure_site, trait_env)` | 閉包本文と capture の確定型をキーと値の観測に残す | [mir_body_for_closure_query](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-ty/src/mir/lower.rs#L2003) | 捕捉の借用を move へ変更を同じ版の上流と独立冷間の両方で照合 |
| 補助 mir_body_query（body_ir） | `body_ir(owner, trait_env)` | 型付き本文、調整、呼び出し先をキーと値の観測に残す | [mir_body_query](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-ty/src/mir/lower.rs#L2163) | 解決先の違う同名メソッドを同じ版の上流と独立冷間の両方で照合 |
| 補助 monomorphized_mir_body_query（concrete_body_ir） | `concrete_body_ir(decl, args, target)` | 確定本文・引数・型と const 置換をキーと値の観測に残す | [monomorphized_mir_body_query](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-ty/src/mir/monomorphization.rs#L239) | 版をまたいで同一具象実体を共有を同じ版の上流と独立冷間の両方で照合 |
| 補助 monomorphized_mir_body_for_closure_query（concrete_closure_ir） | `concrete_closure_ir(owner, closure_site, args)` | 捕捉型、置換と閉包本文をキーと値の観測に残す | [monomorphized_mir_body_for_closure_query](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-ty/src/mir/monomorphization.rs#L263) | 二つの具象引数の独立性を同じ版の上流と独立冷間の両方で照合 |
| 補助 of（item_bounds） | `item_bounds(owner, trait_env)` | 明示 bound・owner の種類と param environmentをキーと値の観測に残す | [of](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-ty/src/next_solver/util.rs#L516) | 関連型の bound 増減を同じ版の上流と独立冷間の両方で照合 |
| 補助 impl_super_outlives（impl_super_outlives） | `impl_super_outlives(impl)` | trait 参照、親寿命述語、impl binderをキーと値の観測に残す | [impl_super_outlives](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-ty/src/next_solver/util.rs#L552) | 親 trait が要求する寿命を変更を同じ版の上流と独立冷間の両方で照合 |
| 補助 representability（representability） | `representability(adt)` | フィールド、自己再帰、レイアウトの生産可能性をキーと値の観測に残す | [representability](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-ty/src/representability.rs#L27) | 間接再帰と直の再帰を比較を同じ版の上流と独立冷間の両方で照合 |
| 補助 variances_of_query（variances） | `variances(decl)` | binder の位置・型出現と極性をキーと値の観測に残す | [variances_of_query](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-ty/src/variance.rs#L42) | 型引数を反変位置に移すを同じ版の上流と独立冷間の両方で照合 |

索引を構成する宣言は A6 が確定した閉包の各宣言とその個別の設定観測から得る。各問い合わせの再利用鍵は実際に読んだ bucket の値を使う。閉包に無関係な impl を一件足しただけで全読者の入力が変わることを避ける。impl バケットに複数の生成元があっても、同じ論理宣言と置換は単一所有を維持する。

索引の収集では通常のモジュール／block の impl と組み込み derive の候補に加え、モジュールの無名 const 項目の本文から block DefMap を列挙して中の impl を一度だけ取り込む。コンテナの論理 ID、展開・匿名 const・block の来歴で重複を抑え、upstream の適用範囲を保つ。const の局所名が見える範囲を、収集した impl の適用範囲に流用しない。serde_derive が出力する `const _: () = { … }` を実入力に使い、通常モジュール、手書き匿名 const、自動 derive を同じ閉包で読み、追加・削除で該当 bucket と読者だけが変わることを確認する。 [inherent の収集](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-ty/src/method_resolution.rs#L627-L634) · [trait の収集](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-ty/src/method_resolution.rs#L812-L819)

`str`、slice、基本型など宣言元を持たない自己型でも、簡略自己型の bucket を作る。上流の `assemble_inherent_candidates_for_incoherent_ty` が各 receiver step で行う `simplify_type`→`with_incoherent_inherent_impls`→通常の候補照合を移す。通常の宣言元で探索できる impl に加え、現行の消費者から到達する lang-origin の sysroot を候補集合にする。ADT は `#[rustc_has_incoherent_inherent_impls]` の許可を照合し、宣言元を持たない型はこの許可のない ADT と区別する。候補の定義側に必要な `#[rustc_allow_incoherent_impl]` は上流と同じ coherence の段で関数・定数・型別名ごとに照合し、想定外の一般クレートを全探索する経路は加えない。A6 の `inherent_impls(InherentBucketKey)` は selector に簡略自己型・lang-origin の到達領域・実際に読んだ許可属性を持ち、空の bucket も観測する。実装の owner は来歴であり、同じ impl をクレート別に複製しない。テストは `str` と slice の sysroot 側のメソッド、許可された ADT・許可のない ADT、独立クレートでの同名候補、無名 const の derive を分ける。 [探索する sysroot と属性の確認](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-ty/src/method_resolution.rs#L525-L553) · [receiver の探索](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-ty/src/method_resolution/probe.rs#L978-L1002) · [coherence の判定](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-ty/src/traits.rs#L270-L327)

### cfg と feature の実読だけをキーにする

ノードの論理キーを宣言・問い合わせの種別と非設定の意味入力で決める。前版の受領書にある順序付きの cfg・feature の述語と真偽／値を現行入力から検証し、その一致を再利用の条件にする。値の内容アドレスに結び付ける観測列には、その実行が読んだ cfg と feature だけを含める。上流 API が設定集合をまとめて受け取る場合は、移植時に各述語の読み取りへ置き換える。解決から消えた宣言には、存在を判定したガードと不在を記録する。短絡条件が変わったら旧版の後続述語を決め打ちせず、現行展開・名前の候補・型を計算して読取を取り直す。意味の違う対象仕様は個別の入力 fact として扱う。

無関係な feature 一件を入れ替えた版、読んだ feature を替えて選択が変わる版、新しく読まれる feature を含む三版を検査する。前者は同じ論理キーと同じ観測で結果を再利用し、後者は旧選択の再生を拒否する。impl 索引は全体の cfg 集合で作り直さず、宣言ごとの実効項目の差を bucket に反映する。

### F1　A6AnalysisReads への置き換えと完全性の合格条件

上の表は、現時点で確認できた型推論入力とその移植先の一覧。完全性の合格判定は、**移植した型推論を A6 の読み取り境界だけでコンパイルできること**で行う。

1. 段2の宣言・名前解決・展開の取り込み時に、private/sealed な `A6AnalysisReads` と、A6 の値・不在・未確定を読み取りと同時に記録する実装を用意する。メソッドの引数には上表の型付き A6 キーを使う。例えば `body(BodyKey)`、`expr_scopes(ExprScopesKey)`、`signature(SignatureKey)`、`trait_env(TraitEnvKey)`、`inherent_impls(InherentBucketKey)`、`trait_impls(TraitBucketKey)`、`blanket_impls(TraitId)`、`lang_item(LangItemKey)`、`field_ty(FieldKey)`、`solver_goal(CanonicalGoalKey)` を公開する。補助問い合わせにも同じ対応を適用する。
2. 段3で最初の型推論関数を移すときに、`infer_query_with_inspect` とその配下の下請け・closure・solver callback から RA の `SourceDatabase`／`HirDatabase` 引数と RA の ID を除き、`A6AnalysisReads` と LAMINARIA の作業値を受け取るようにする。移植単位は HIR DB・Salsa を依存に持たず、直接 import できない構成で検査する。生 DB を返すメソッド、汎用問い合わせ、外部 DB への委譲、外部 TLS の入れ直しは設けない。
3. 未移植の DB getter、Salsa query、interned ID の取得、solver cache 参照が残れば、この境界で名前解決または型検査に失敗する。必要な状態が分かったら A6 の論理キーと読取りメソッドを追加し、受領書への観測を実装して呼び出しを置き換える。推論内の一時 arena・型変数と、再利用する確定結果は区別する。
4. **合格条件**は、対象の入口と取り込んだ全経路が、対象の設定を有効にした開発時コンパイルで A6 の読み取り境界だけを使って通ること。未移植の RA getter と未宣言の読み取りを再挿入した対照が、同じコンパイルでそれぞれ失敗することも確認する。値の供給側と匿名定数の推論を含め、入口には A6 の読み取り trait と明示した局所作業値だけを渡す。スレッドローカル、可変 static、環境変数の取得、ファイル読み取りに直接到達する経路を検査し、いずれも A6 の観測付き入力境界を経由することを段3の着手条件にする。スタブで通したものや、対象経路を cfg で外したものは合格に含めない。値の正確さと観測行の記録は、別に各状態の独立冷間との比較で検査する。製品ビルドの rustc 非依存の検査も従来どおり別に行う。

```rust
trait A6AnalysisReads: private::Sealed {
    fn body(&mut self, key: BodyKey) -> Observed<OwnedBody>;
    fn field_ty(&mut self, key: FieldKey) -> Observed<OwnedTy>;
    fn file_text(&mut self, key: FileKey) -> Observed<OwnedText>;
    fn solver_goal(&mut self, key: CanonicalGoalKey) -> Observed<OwnedGoalResult>;
}
```

[定義台帳](step-29c-ra-query-inventory.md)と[型解決付きの読み取りスクリプト](../../../scripts/audit-step29c-typed-reads.py)は、移植箇所の探索と見落としの補助点検に使う。後者は rust-analyzer の LSIF の定義辺をたどり、同名メソッドを区別できる対照で確認した。固定版 RA の部分索引にはマクロ、間接呼び出し、不足した依存などの未解決が残った。LSIF の閉包や `--require-closed` の成功は F1 の合格条件に含めない。

### red-green と受領書の移植仕様

旧受領書の **実際の読み取り順** で照合する。現在の版で Green の依存は値を照合する。Red で異なる値が確定したら、旧経路の後続依存を検証せず読者を実行する。Unknown なら rustc の `try_mark_previous_green` と同様に、旧受領書を持つ追跡可能な計算を再帰検証する。再帰だけで確定できないときは `try_force_from_dep_node` に相当する呼び出しで、現在版の論理キーから計算を起動し、値を比べて色を確定する。キーが消えたら、定義が存在しないことを入力から確認できた場合だけ不在を記録する。計算を組み立てられないキー・不足した証拠・失敗は Unknown のまま再利用を拒否する。循環中の暫定結果は確定値に昇格させない。 [rustc の再帰と強制評価](https://github.com/rust-lang/rust/blob/55c4dfed758e741620e3320ed472ff5c4140856a/compiler/rustc_middle/src/dep_graph/graph.rs#L943-L1003)

起動は A6/A7 が所有する問い合わせ種別のディスパッチ表で行う。型付け可能な論理キーを現在版のソース・宣言・構成へ解決し、`Body`、`ExprScopes`、`Signature`、`TraitEnv`、impl bucket、単相化などの担当関数に渡す。旧数値 ID や前版の計算クロージャは不要。同一版の同一キーでは計算を合流させる。常に再評価する種別は、追跡で省略できない外部入力の再採取など、個別に宣言したものに限る。旧受領書から Green にせず現在版で一度実行する。完全な結果を観測できたら値の比較による下流の短絡は可。外部副作用や読取を追跡できない場合は使った前提を Unknown とし、同値の証拠に使わない。Salsa からは再検証と値の版の区別および同値による短絡を移す。**durability の階層と階層単位の検証省略は採らない。**

[`DependencySet`](../../../crates/laminaria-ir/src/ra_frontend/typed/reads.rs#L72) の `BTreeMap` だけの表現を、読み取り順に行を並べた `Vec<ReadRow>` と、既に記録したキーの位置を引く計算内の索引へ変える。初回読み取り順を保存し、同じキーの重複読み取りは同一値の場合に限り省略する。同じ評価中に異なる値を観測した場合は受領書の発行を中断する。行は論理キー・読み取り種別（直接入力／派生問い合わせ）・期待値の内容アドレスまたは確認済み不在を保持する。復元不能の Unknown は受領書に発行しない。影響側の逆索引は行から別途構築する。別構造の並べ替え済みハッシュを必要とする消費者には独立の投影を提供し、`matches`、`encode`、`action`、`with_tokens`、再生・比較を全て順序対応にする。受領書の schema を上げ、順序を復元できない旧受領書は一度再計算する。旧 object の利用は、現在版の A9 入力により別途照合する。


## 研究メモから導いた設計

### 変更の検知

1. **前提と値を別々に記録する。** rustc と Salsa のように、同じ論理計算に対する入力の検証、値の比較、今回の観測の保存を分ける。HotSpot・V8・PyPy にならい、実際に使った選択、ABI、レイアウト、マクロ・cfg、存在しなかった候補を記録する。項目の本文・単相化結果・ネイティブ入力は工程ごとの値として扱い、公開性や選択候補が変わっても同じ本文を使える場合は、その工程まで red を伝えなくてよい。選択が変わって同じ値を返す場合も、新しい選択を前提として発行する。
2. **再利用の鍵を受け渡し点ごとに検証する。** A6/A7 の値の一致から object の再利用を即断しない。A9 で成果物別に切り出し、実際の本文・import する本文またはその要約・ABI・レイアウト・シンボル束縛と対象や生成プロファイルを確認する。既存の内容アドレスと工程別の受領書を流用する。計算結果の変化、論理項目の再計算、実際の LLVM への投入、物理 object の作成を別々に数える。同じ A7 実体の型付け・単相化は閉包内で一度だけ行う。
3. **内容の再利用と公開の世代を分ける。** V8 の二重検証、Truffle の再登録、ORC の版確認から、発行前に旧トークンと現在の発行元を照合する。A→B→A で内容が戻れば A の object を検証して使える。B より前に開始した仕事が、古い権限で新しい A を発行できることは意味しない。不完全な観測、未照合の schema、暫定の循環値は前提成立の証明に使わない。再計算後の一致による省略はこの機能だけで測る。

### 影響範囲の検知

1. **名前の探索を依存として持つ。** Zig の `namespace_name` と HotSpot の文脈付き検索から、既存の `Dependency::{Name, LookupBinding, Impl, Blanket, Inherent, Selected}` を出発点とする。正規化したスコープ・名前空間・名前・解決文脈を検索キーとし、選ばれた候補、曖昧だった候補、空だった探索先を区別する。inherent/trait の候補には receiver と置換・候補の種類を使い、alias や blanket に突き当たった場合は解決規則上交差し得るバケットを含める。名前集合を本当に列挙する操作には集合への依存を記録する。検索先の宣言追加を現行の選択済み呼び出し辺だけで扱うと、空の探索先を読んだ項目を落とす。
2. **名前・ヘッダー・展開の投影で差分を出す。** 提案版から、変更した部分の宣言・公開性・import と、扱えるマクロ呼び出しの展開結果のヘッダーを得る。A6/A7 上に移植した名前解決・展開を、型付き本文の生成前で止めて使う。公開 API は公開パス・署名・公開レイアウトの読者を起点にし、公開関数の本体変更は成果物やテスト側の依存で扱う。展開によって宣言が変わる場合は API の候補に含める。呼び出し位置、解決したマクロ定義、引数トークン木と衛生の文脈、実際に使った cfg・ファイル・環境入力を境界で LAMINARIA のキーに変換する。展開の投影を公開する名前・ヘッダーと各項目の本文に分け、ヘッダーが同値でも当該本文の変更候補は保持する。glob と再公開は対象名の伝播を繰り返し、循環は同じスコープ・名前への重複訪問を止める。収束や入力を証明できないときは、影響し得る展開位置と宣言を公開できるスコープを報告する。上の操作で分かるのは問い合わせ時の前提差分であり、変更検知の値を再利用した件数には依存しない。
3. **読者と成果物の根を逆引きする。** 旧共有グラフから、前提の読者、呼び出しと ABI・レイアウトの読者、成果物・テスト・公開面の根への別索引を問い合わせ時に構成する。呼び出し側の LLVM 入力候補には取り込んだ本文や参照した ABI を使う。静的な振る舞いの影響候補も根まで伝播させる。新しい定義や到達集合の追加は新旧の宣言投影と要求の差から拾い、本文を型付けするまで項目名を列挙できない場合は、影響する成果物・スコープと不足理由をビルド前に返す。成果物の追加・削除・設定変更や外部リンク入力の変化は、当該リンク要求へ直接伝える。影響ルートが特定できない段階の全要求指定は最後の手段とし、その広さを評価に反映する。 返り値では LLVM 項目と生成物の候補、成果物 ID・種別、テスト ID またはテスト成果物の範囲、呼び出し側、公開項目を独立に記録し、どの前提と辺から含めたかを付ける。同じ公開済み manifest を固定して読む。項目名まで分からない場合は、名前を作らず、検査可能な範囲の述語と未知の理由を返す。
4. **費用の境界を維持する。** 変更判定は従来の内容アドレス・受領書の照合で完結させる。影響の逆索引は問い合わせがある場合だけ読み取り専用で構成する。完全性を回復するための観測を追加する場合は、既存 fact と同じ観測の二重保存を避け、実データでグラフ読み込み・インデックス作成・問い合わせ時間・メモリを別に測る。製品ビルドは A6/A7 に移植した状態管理を使い、LLVM・LLD に必要な成果物別の仕事を渡す。

### 実装前に合意する試験対応

| 設計要素 | 出典と判断 | 現行の接続点 | 追加する検査仕様 |
| --- | --- | --- | --- |
| 変更・値の同値と読み取り順 | [rust] と [salsa] の検証・短絡を移す。durability は採らない | `crates/laminaria-ir/src/ra_frontend/typed/reads.rs`#`matches` | [順序と強制評価](#順序と強制評価) |
| 変更・循環回復の記録 | [salsa-cycle] の依存の帰属を移す | `crates/laminaria-ir/src/ra_frontend/typed.rs`#`analyze_for_cache` | [循環回復の記録](#循環回復の記録) |
| 変更・公開の新旧 | [v8]、[graal]、[orc-reopt] の公開手順を採る | `crates/laminaria-run/src/llvm_handoff/items/artifact.rs`#`build_typed_inner` | [競合と再公開](#競合と再公開) |
| 変更・型推論の入力 | [推論入口](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-ty/src/infer.rs#L125-L143) の取得先を A6 に移す | `crates/laminaria-ir/src/ra_frontend/typed.rs`#`analyze_with` | [A6 の型推論入力](#a6-の型推論入力) |
| 変更・生成単位の同値 | [orc-lazy] の論理シンボルとコードの区別を採る。LLVM 入力は実投入で照合 | `crates/laminaria-run/src/llvm_handoff/items.rs`#`emit_job` | [LLVM 入出力の対照](#llvm-入出力の対照) |
| 影響・不在と候補 | [hotspot-case] と [zig] の不在観測を採る | `crates/laminaria-ir/src/ra_frontend/typed/incremental.rs`#`replay_with` | [空の名前と候補](#空の名前と候補) |
| 影響・展開投影 | [ItemTree](https://github.com/rust-lang/rust-analyzer/blob/28ea28964d5e8630bceedf6edb1bc86b325add4a/crates/hir-def/src/item_tree.rs#L124-L180) の投影を移す | `crates/laminaria-ir/src/ra_frontend/typed/effective.rs`#`capture` | [マクロの宣言投影](#マクロの宣言投影) |
| 影響・読み取り専用の問い合わせと正解 | [hotspot] の逆引きを参考にする。 [rst] のテスト候補と結果を区別し、 [rustdoc JSON 60](https://github.com/rust-lang/rust/blob/48a229ceaefd4985c50990b14116b6d856af0985/src/rustdoc-json-types/lib.rs#L118) も対照に使う | `crates/laminaria-run/src/llvm_handoff/items.rs`#`snapshot` | [読み取り専用と実測の対照](#読み取り専用と実測の対照) |
| 製品ビルドと問い合わせの環境 | [rustdoc JSON の比較境界](https://github.com/rust-lang/rust/blob/48a229ceaefd4985c50990b14116b6d856af0985/src/rustdoc-json-types/lib.rs#L118) を製品経路から外す | `crates/laminaria-run/src/llvm_handoff/items.rs`#`snapshot` | [製品経路のコンパイラ非依存検査](#製品経路のコンパイラ非依存検査) |

以下は新規検査の入力と判定。実行済みテストへの参照は末尾の試作対応表にある。

#### 順序と強制評価

入力 A→B の旧順を持つ分岐で A を変え、B が要求されなくなる版を作る。B が検証・強制されないこと、別の入力 C が現行実行で記録されること、Unknown の子を論理キーから起動できることを検査する。AlwaysEval とキーの消失、同値でも読み取り先が入れ替わる三版も通す。

#### 循環回復の記録

回復関数だけが読む入力を変える。回復を行った計算の読取列にその入力があり、呼び出し側の直接依存には含まれないことを検査する。外側の実行は回復の確定値が変わる場合に必要となる。

#### 競合と再公開

準備中の入力更新と A→B→A を起こす。旧権限の発行は拒否され、現在版で検証した同一内容の object を再利用できることを確認する。

#### A6 の型推論入力

段2→3の全状態行を試験 ID に対応させる。既存13行の具体項目、追加した入力・intern・TLS・edition・target、個別化した48件の補助問い合わせの確認欄をすべて実行対象にする。各行で、値を変える編集と、選択した前提を変えない対照を、上流と独立冷間で照合する。ダイヤモンド依存、無名 const、基本型の incoherent impl、空 bucket、構文上だけの別名を含め、A6 の観測行と不要な読者の再利用も比較する。

#### LLVM 入出力の対照

実際の LLVM 入口に記録を付ける。ABI・型配置・本文・呼び先の編集で、項目単位の LLVM 入力と生成 job の bytes がそれぞれ正しく識別されることを確認する。

#### 空の名前と候補

空の名前や impl 候補を後から追加し、実際の読者と同じ所有元の無関係な読者を対にして、前者だけが該当 bucket の変化を読むことを確認する。

#### マクロの宣言投影

展開が本文だけ変わる場合と、宣言が増減する場合を比較する。別名・cfg・glob の循環や外部入力の未観測も含め、予測の未知と実測結果を記録する。

#### 読み取り専用と実測の対照

LLVM がない環境で問い合わせ、CAS のファイル集合と内容が変わらないことを確認する。fact の取得中に削除した場合は、整合した世代または未知を返す。Rust の公開パスと ABI、成果物の bytes とテストの結果は予測から独立に確定する。

#### 製品経路のコンパイラ非依存検査

事前に用意した LAMINARIA の実行ファイル、LLVM／LLD、ソース・sysroot 入力だけを使える環境を作る。`rustc`、`rustdoc`、`cargo`、`rustup` は PATH の外に置く。絶対パスでの実行も捕捉できるよう `execve`／`execveat` の記録を照合する。空 CAS からの通常の製品ビルド、同じ CAS で変更後のビルド、読み取り専用の影響問い合わせを実行して、成果物の実行結果と予測の対象を確認する。禁止した実行ファイルに依存していないことを、検査器がそれらの呼び出しを意図的に挿入したときの失敗でも確認する。比較用 rustdoc JSON と自己開発 CI はこの環境の外で用意する。

`local-ci.sh` の出典チェッカーは、この新設計の出典・接続点・検査仕様への対応と末尾の試作対応表を確認する。文書とオフライン資料の全外部 URL について、`--online` は取得したソースの SHA-256 を照合して `.git/step-29c-source-cache`（`STEP29C_SOURCE_CACHE` で外部の共有キャッシュを指定可）に保存する。local-ci の手前で一度キャッシュを用意する。以後 local-ci の `--require-cache` はネットワークには接続せず、原文キャッシュで同じ指紋・宣言・出典との対応を照合する。空キャッシュでは再取得コマンドを示して失敗する。コード・配布物・PDF は取得 bytes、HTML の解説は表示テキスト、issue・PR は公式 API の題名と本文を照合する。固定ソースで指定した関数・上流テストの宣言と、試作のローカルテストの本体指紋を確かめる。新設計では出典・現行接続点・検査仕様の本文を組にして記録する。`--self-test` は上流関数名の変更、存在する無関係なテストへの差し替え、取得内容の変更を拒否することを確かめる。指紋は再レビュー対象の組の維持を検査する。テストの意味を推論したり、実行済みの証拠にしたりはしない。

出典 JSON の `_decision_sources` は、研究メモ・A6 の状態表・新設計の検査対応表・試作対応表の各選択に、参照先と原文の位置を持たせる。コードは原文行、解説は取得した表示テキストの該当箇所、PDF は固定した版の節、ソース配布物は対応するファイルを併記した版を記録する。local-ci はキャッシュの原文から引用箇所を再取得し、選択・位置・指紋を照合する。登録済み関数集合と試作出典の元の指紋も独立に検査する。 仕上げ時点では108件の判断と216箇所を記録した。別の作業コピーで `local-ci.sh --fast` を起動し、正しい JSON では照合後にビルド直前の停止用コマンドへ達することを確かめた。登録済みの関数名を全削除した版と、`_source_evidence` の外にある `adapton` の指紋だけを変えた版は、どちらも出典照合で終了コード1となり、停止用コマンドへ達しなかった。どの試行も実際のビルドは行っていない。

## 独立冷間による精度の評価

### 試作の基準と、再評価が必要な理由

`typed_impact.rs::scope_evaluation` は、`before.code` と `after.code` の差に到達する呼び出し側、根のメンバーに差を含む成果物、そのうち Test のものを対照にしていた。したがって成果物・テスト・呼び出し側の「正解」に、予測と同系統のグラフ到達が入っていた。既に取得した成果物バイト差からは `unforeseen_binary_changes` だけを出しており、バイトが同じ成果物を過剰と数えられない。LLVM 向けの項目比較に使う `graph.codegen_items(true)` も、A9 以降の束縛・投影を終えて実際に送った LLVM 入力ではない。実際のテスト結果の前後比較と、再公開・型等を含めた公開面の比較も揃っていない。このため、旧ログから訂正後の取りこぼしと過剰率を復元できない。 [現行の採取](../../../crates/laminaria-run/tests/llvm_ir_backend/typed_impact.rs#L162) · [現行の評価](../../../crates/laminaria-run/tests/llvm_ir_backend/typed_impact.rs#L334)

### 観測手順

1. ケースごとに旧版の公開済み CAS と提案編集を用意する。新版を型付け・ビルドする前に影響問い合わせを実行し、集合・各候補の根拠・未知の範囲・成果物要求を固定する。独立冷間にしか分からない新しい項目一覧は問い合わせへ戻さない。新規・削除・同じ名前で要求先の変更・編集なしの別成果物要求を含め、前後の要求を記録する。
2. 同じ対象・プロファイル・リンク入力・環境で、旧版用と新版用の空 CAS からそれぞれ成果物を生成する。並行して比較する増分ビルドは旧版 CAS の別コピーを使う。成果物・項目・テストは両版の和集合で比較し、追加と削除を結果差に含める。対照側の観測は成果物の読み取りと実行、実際の LLVM 入口の記録を使う。試作の `reaches_change` 等を対照の生成に使わない。
3. 同一版の再冷間でバイトとテスト出力の再現性を確認してから採点する。パス・環境・乱数種・fixture データを制御する。成果物と object はバイトを比較する。必要な比較対象を安定化できなければ、件数と理由を未採点として残す。診断だけの拒否は診断の比較に分け、結果が得られない領域を「取りこぼし0」と数えない。

| 実測対象 | 保存する観測値と識別子 | 差の定義 |
| --- | --- | --- |
| A6・A7 の結果 | 論理宣言名と `InstantiationKey` に対する型付き本文、実体と型・レイアウト、診断。読んだ前提と宣言位置は付帯情報として別に保存 | 本文・実体・レイアウト等が変わったものを変更の検知の正解とする。観測の付け替えは独立に照合する |
| 成果物のバイト列 | 論理成果物 ID と種別ごとの完成ファイル。bin・cdylib・staticlib・テストを含む | 完成ファイルのバイトの差、成果物の追加・削除。共有領域や旧グラフからの到達は使わない |
| 項目ごとの LLVM 入力 | 実際の emitter 呼び出しの直前に、論理項目・実体、生成文脈、所属 job と成果物の切り出しを記録。各項目の IR 寄与と実際に解決した引数 ABI・束縛・レイアウト・取り込み前提、送信した job 全体の IR を保存する | 項目自身の LLVM 入力が変わったかを判定する。job 全体のバイト変化を、同居する全項目の変更には転記しない。項目単位で切り分けられない入力は対象と理由を明示して未採点にする |
| 項目ごとの object | 実際に生成された bytes と、項目・成果物への対応。共有 object は同一の bytes を再利用する。その対応を job 単位で保存する | 項目に一対一対応する object は bytes の差。複数項目を含む object の bytes の差は job に帰属し、各項目の object が変わったことにはしない。厳密な帰属が必要な場合は実際の生成物のシンボル・セクション・再配置から証明し、証明できない件数を報告する |
| テスト結果 | 成果物 ID と安定したテスト名ごとに、両版の全テストを同じ入力で実行して列挙と結果を保存する。終了・シグナル・タイムアウト、個別 verdict、fixture が指定する出力・assertion を記録する | 同じテストで実測した結果の差、ケースの追加・削除。テスト実行ファイルのバイトだけ変わった場合は成果物に数える |
| 公開 API | Rust は下記の比較専用 rustdoc JSON と外部利用者の型検査で取得する。native は生成済みファイルの外部公開シンボル、可視性・版と対応する ABI を取る | 公開面の実測差。公開関数の本体だけ変わり公開面が同じ場合は API の過剰予測として数える。情報不足の ABI は未採点にする |
| 呼び出し側 | 実際の呼び出し式の解決結果と、呼び出し側自身の型付き本文・LLVM 入力・object の観測。未計測の意味的影響の候補も別欄に残せる | 自身の結果の変化を採点する。到達先の変更だけで呼び出し側を正解集合に入れない。挙動を直接観測できた場合は、LLVM 入力や object の差と別欄に記録する |

`emit_job` と A9 の切り出しで記録する各項目の入力は、本番 emitter が消費する表現を観測する。評価器用に再 lower した IR では、インライン import や実際に使った束縛を落とす危険がある。ABI 変更で呼び出し対象が変わっても、呼び出し側が実際に使った入力が等しければ当該項目の LLVM 投入は過剰である。object が偶然同じになったという結果だけで、実入力が変わった項目を過剰に数えない。逆に実入力が同じ項目を LLVM に渡した事実は、出力が同じでも過剰に数える。LLVM 入力と object の観測・採点は、この二つの条件を区別できる形で保存する。

### Rust 公開 API の独立対照

比較専用の **rustc と rustdoc はともに 1.98.1、コミット `48a229ceaefd4985c50990b14116b6d856af0985`、対象 `x86_64-unknown-linux-gnu`** に固定する。起動前に両方の `-vV` とバイナリの配布識別子を確認し、`-Z unstable-options --output-format json` を使う比較コマンドだけで `RUSTC_BOOTSTRAP=1` を渡す。JSON の `format_version = 60` を検査し、デコーダーはこのスキーマに固定する。 [FORMAT_VERSION](https://github.com/rust-lang/rust/blob/48a229ceaefd4985c50990b14116b6d856af0985/src/rustdoc-json-types/lib.rs#L118)

新旧を別プロセス・別の空作業領域で比較する。ソースの edition・対象・cfg／feature・依存の版・生成済み入力を各版の fixture に合わせ、変更の対象でないものは同じ物を使う。sysroot を変えないケースは固定 rust-src の版・内容指紋と比較用 libc 等の入力を一致させる。sysroot を編集するケースは、元の Rust 1.98.1 配布ソースと、同じ配布ソースに編集だけを適用した版から、比較専用 rustc で同一対象・プロファイル・cfg の `core`、`alloc`、`std` の必要閉包をそれぞれ別の sysroot ディレクトリに生成する。rustdoc と外部利用者の型検査の両方へ、各版の `--sysroot` と同じ版から生成した依存メタデータを渡す。片方で配布バイナリに戻すことはしない。編集した sysroot が固定比較コンパイラで構築できない場合は、比較不能として原因を報告し、合格件数に入れない。今のレビューでは比較ビルドは実行しない。

root から外部公開されるパスと alias を識別子にし、JSON の内部 ID はその実行内だけで使用する。`index` と公開される `use`／glob の関係から種別・署名・generic bounds・公開フィールド・variant を正規化し、コメント・行番号・アリーナ ID は比較対象から外す。glob、再公開、`doc(hidden)` 等の JSON だけでは確定しない項目は外部利用者の名前・型検査を使う。`repr(C)` 等で配置が必要な場合は比較用の `size_of`／`align_of`／`offset_of` の値を観測する。比較の結果を予測器や製品パイプラインに渡さない。 [rustdoc JSON の出力](https://doc.rust-lang.org/rustdoc/unstable-features.html#json-output)


### 集計規則

ケース・対象ごとに予測集合を `P`、実測で変わった集合を `O` として、取りこぼしは `O ∖ P`、誤検知または過剰予測は `P ∖ O` とする。率の分母は候補件数 `|P|`。再現率は `|P ∩ O| / |O|`、精度は `|P ∩ O| / |P|`、完全一致は集合が一致したケース数と評価可能なケース数を報告する。分母がゼロの場合は件数とともに「分母なし」と記す。編集種別の率は種別内の分子と分母をそれぞれ足してから算出する。

公開予測が宣言全体を返したときは、その完全な宣言名に対応する編集後の冷間実体を、差分の有無にかかわらずすべて `P` に加える。object の評価ではそれらの実体を含む冷間 object のすべての構成員を加える。追加した識別子を別記録し、合算の分母と、変わっていない場合の過剰件数にも含める。予測の取得は冷間ビルドより前に終える。既存182ケースでも通常の試験でこの採点と取りこぼしの判定を実行する。

影響予測が「この範囲の全項目」を返した場合は、その範囲の述語を予測時に保存する。独立冷間から得た**全評価対象**に述語を適用して、変更の有無にかかわらず分母に入れる。「分からない」とだけ返したものは未知とし、真陽性には入れない。欠けた予測の対象で差を観測した場合は取りこぼしも計上する。影響の根拠を後から冷間側の差で選び直すことはしない。

変更の検知では、報告した変更と実際に再実行・投入したものの両方を記録する。変更ラベルの誤検知と「結果が等しかった再実行」は別の値になる。A6/A7 の検証、短絡で省いた再実行、実再実行、LLVM に渡した論理項目（成果物間の同一項目の再送を別記）、実 job 数を残す。LLVM 投入の過剰率の分母は実投入項目数で、object 照合は再利用の正しさを確認する欄に置く。影響の検知では独立冷間との差だけを採点し、変更検知で省いた実行は精度に算入しない。

### 変更の検知の表

[従来の17種別](step-29c-impact-evaluation.md)を固定する。行の下位区分も報告する。各欄は訂正後の観測予定で、現段階では未計測。

| 編集種別 | 下位区分 | A6／A7 の見逃し・誤検知 | 短絡と実再実行 | LLVM 入力の見逃し・過剰 | object 照合 |
| --- | --- | --- | --- | --- | --- |
| 本体 | 共有領域と独立末端、演算・副作用・呼び出し辺／到達集合 | 未計測 | 未計測 | 未計測 | 未計測 |
| シグネチャ | 引数・戻り値・ABI、内部と独立末端 | 未計測 | 未計測 | 未計測 | 未計測 |
| 可視性 | 直接・cfg・マクロ、同一スコープと外部 | 未計測 | 未計測 | 未計測 | 未計測 |
| impl | inherent・trait の impl 追加／削除 | 未計測 | 未計測 | 未計測 | 未計測 |
| trait の既定本体 | 既定本体だけ、直接と間接の読者 | 未計測 | 未計測 | 未計測 | 未計測 |
| trait の上書き・メソッド追加 | 空の候補と現在選択済みの両方 | 未計測 | 未計測 | 未計測 | 未計測 |
| use | 別名・名前空間・不在からの追加 | 未計測 | 未計測 | 未計測 | 未計測 |
| glob | 直接・間接再公開と循環 | 未計測 | 未計測 | 未計測 | 未計測 |
| マクロ | 定義・引数・展開の本文／宣言 | 未計測 | 未計測 | 未計測 | 未計測 |
| cfg・feature | 設定の値・選択肢・有効な宣言 | 未計測 | 未計測 | 未計測 | 未計測 |
| 依存の版 | 同名別版、共通項目と置換された項目 | 未計測 | 未計測 | 未計測 | 未計測 |
| 型配置 | 構造体のフィールド・サイズ・整列 | 未計測 | 未計測 | 未計測 | 未計測 |
| sysroot | 同版の内容編集と ABI へ波及する編集 | 未計測 | 未計測 | 未計測 | 未計測 |
| 無変更 | ローカル改名等の同値編集は本体種別で別集計 | 未計測 | 未計測 | 未計測 | 未計測 |
| 特殊化 impl | 完全／部分、型別名、依存先 | 未計測 | 未計測 | 未計測 | 未計測 |
| 汎用 impl の具象引数 | 型／const 引数と新旧の置換 | 未計測 | 未計測 | 未計測 | 未計測 |
| 無編集の成果物要求切り替え | 同名の入口変更・別名、同一 CAS | 未計測 | 未計測 | 未計測 | 未計測 |

### 影響範囲の検知の表と事前の上限

**全17種別・全観測対象で取りこぼし0**。過剰予測の合算上限とケース最大値の両方を満たすこと。事前の設定時には訂正後の結果を使った過去の率がなかったので、同じ17種別で測った旧 A6 の再照合込みの `余分な読者 F / 再照合した読者 N` を予算の代理値にする。目標は旧率の半分、5ポイント単位の切り上げ。合算上限 `C = 5 × ceil(10F/N)`%、ケースごとの上限 `M = min(75, 2C)`%。無変更は0%。たとえばマクロは50/66から `C=40`%、`M=75`%。`2C` は弱いケースでも旧率を大きく超えない上限で、75%の打ち止めは旧可視性・型配置の100%を再び許さないための条件。これは合格ラインの事前計算で、A6 の旧率を成果物・テスト等の実際の精度と読み替えない。 [旧17種別の比較値](step-29c-impact-evaluation.md)

成果物・呼び出し側・項目 LLVM 入力・帰属を証明できる object・公開 API は、集計を混ぜず各対象でこの上限を使う。種別の合算は分子・分母を足して算出し、数値を持つケースごとの最大も報告する。分母ゼロは率なしとし、取りこぼしがあれば失敗。正解の一部を採れなかった場合は未採点を記録し、そのケースを合格に数えない。

テストでは、危険辺に達する可能性を独立の旧実行記録と変更前後の対照から得た**安全集合をすべて選び**、観測された結果変化も全件含める。旧カバレッジが不足、または通過しないことを証明できないテストは実運用の安全集合に含める。カバレッジ不足のため安全集合を確定できないケースは、テスト選択精度を未採点とし、不足テスト数と未採点ケース数を報告する。結果が同じだったテストも、そこに含まれる場合には候補から落とさない。カバレッジ未取得・部分欠損・再現不能により安全集合へ加えたテストを、各編集種別とケースごとに独立した列で件数・全試験数に対する率として報告する。結果差を基準にした過剰率も並記し、未知を安全集合へ置いたことで上限の対象外になった件数を示す。結果差に対する過剰予測は全ケースで別途報告し、合否の率は安全上必要な候補を除いて `|P ∖ (安全集合 ∪ 結果差集合)| / |P|` で算出する。この率にも C と M を適用する。結果差が空の場合の個数制限はなく、安全集合を省いて予算を満たすことはできない。安全集合を過大にした場合は結果差に対する過剰率にも残るため、ケースの最大まで公開する。 [危険辺と旧テストの選択][rst]

| 編集種別 | 旧 A6 F/N | 合算上限 C | ケース最大 M | 実行記録不足で安全集合に追加（件／全テスト） | 新実測（対象別の合算と最大） |
| --- | ---: | ---: | ---: | --- | --- |
| 本体 | 29/38 | 40% | 75% | 0／60 | 成果物 5.7%／100.0%・A9 0.7%／50.0%・object 64.6%／100.0%・テスト 0.0%／0.0% |
| シグネチャ | 33/60 | 30% | 60% | 0／67 | 成果物 17.1%／100.0%・A9 17.4%／50.0%・object 81.4%／100.0%・テスト 14.3%／100.0% |
| 可視性 | 49/49 | 50% | 75% | 0／30 | 成果物 0.0%／0.0%・A9 0.0%／0.0%・object 0.0%／0.0%・テスト — |
| impl | 31/57 | 30% | 60% | 0／26 | 成果物 0.0%／0.0%・A9 0.0%／0.0%・object 0.0%／0.0%・テスト — |
| trait の既定本体 | 30/39 | 40% | 75% | 0／18 | 成果物 0.0%／0.0%・A9 40.0%／50.0%・object 40.0%／50.0%・テスト — |
| trait の上書き・メソッド追加 | 46/76 | 35% | 70% | 0／34 | 成果物 11.8%／100.0%・A9 10.0%／100.0%・object 10.0%／100.0%・テスト — |
| use | 39/61 | 35% | 70% | 0／22 | 成果物 0.0%／0.0%・A9 0.0%／0.0%・object 0.0%／0.0%・テスト — |
| glob | 50/74 | 35% | 70% | 0／30 | 成果物 0.0%／0.0%・A9 0.0%／0.0%・object 0.0%／0.0%・テスト — |
| マクロ | 50/66 | 40% | 75% | 0／26 | 成果物 0.0%／0.0%・A9 0.0%／0.0%・object 0.0%／0.0%・テスト — |
| cfg・feature | 45/56 | 45% | 75% | 0／22 | 成果物 0.0%／0.0%・A9 0.0%／0.0%・object 0.0%／0.0%・テスト — |
| 依存の版 | 9/15 | 30% | 60% | 0／6 | 成果物 0.0%／0.0%・A9 0.0%／0.0%・object 0.0%／0.0%・テスト — |
| 型配置 | 8/8 | 50% | 75% | 0／4 | 成果物 100.0%／100.0%・A9 100.0%／100.0%・object 100.0%／100.0%・テスト — |
| sysroot | 4/5 | 40% | 75% | 0／2 | 成果物 0.0%／0.0%・A9 0.0%／0.0%・object 0.0%／0.0%・テスト — |
| 無変更 | 0/0 | 0% | 0% | 0／2 | 成果物 —・A9 —・object —・テスト — |
| 特殊化 impl | 0/24 | 15% | 30% | 0／24 | 成果物 0.0%／0.0%・A9 0.0%／0.0%・object 0.0%／0.0%・テスト — |
| 汎用 impl の具象引数 | 0/2 | 25% | 25% | 0／2 | 成果物 0.0%／0.0%・A9 0.0%／0.0%・object 0.0%／0.0%・テスト — |
| 無編集の成果物要求切り替え | 0/8 | 35% | 70% | 0／8 | 成果物 0.0%／0.0%・A9 0.0%／0.0%・object 0.0%／0.0%・テスト — |

旧値が0件だった特殊化・成果物要求は、母数24・8に対する片側95%上限 `1 − 0.05^(1/N)` の11.7%・31.2%を5ポイント単位で切り上げた予算を維持する。これは母集団が異なる旧測定の感度であり、新しい予測の信頼区間ではない。

汎用 impl の具象引数は、小標本0/2のみから求めた上限を採用しない。rustc の `determine_cgu_reuse` は work product の存在と依存ノードの green を照合する。ローカルの rustc 1.98.1 の対照では、編集後に `inline(always)` で4 CGU中3、`inline(never)` で5 CGU中4を再利用している。LAMINARIA でも当該編集の旧再照合は0/2が過剰で、ジェネリクスと成果物要求をまとめた第13ターンの LLVM 投入は0/35が過剰だった。生成単位の再利用割合を予測の実測値に換算せず、保守的な予算として、対照のうち大きい非再利用割合 `max(1/4, 1/5) = 25%` を合算・ケース最大の双方に置く。小さなケースでは候補2〜3件に対する過剰1件もこの上限を超える。旧・新の `InstantiationKey` の差と、変わった置換・実入力を実際に読んだ呼び出し側を起点にし、同じ汎用 impl を使うだけの別実体や別成果物を対照にする。結果の取りこぼし0は独立の必須条件として維持する。 [CGU 再利用の実装](https://github.com/rust-lang/rust/blob/48a229ceaefd4985c50990b14116b6d856af0985/compiler/rustc_codegen_ssa/src/base.rs#L1135) · [rustc の比較観測](step-29c-native-bindings.md#比較対象の観測) · [共有入力の再評価](step-29c-native-producers.md#呼び出し入力の編集種別ごとの評価)

実測欄は宣言全体の採点と入力同値の修正後の182ケース。各率は合算／ケース最大の順。テストでは変更前と独立冷間の終了状態、出力、実行項目とその A9 入力を比較する。リンク済み命令セクションの差は別に記録する。
## 上流から移した7件の試作結果と修正仮説

既存の試作では手で移した期待集合に対し、変更検知7/7、成果物候補2/7。以下の追加候補はその手指定集合に対する差であり、独立冷間のバイト差で採点した結果は未取得。すべての編集を流した試作の評価は158行を出した後、`artifact-request/concrete/other` の `entry::main` で、旧グラフ基準の呼び出し側の比較に失敗して停止した。この失敗を訂正後の取りこぼしと同一視せず、旧成果物の要求取り下げ・新成果物の要求・同じ CAS で順番に呼ぶ場合に分け、実出力で調べる。

| 上流の例 | 変更検知と手指定の期待 | 手指定した成果物集合との差 | 予測経路で見直す点と対照 |
| --- | --- | --- | --- |
| rustc・呼び先変更 | 一致 | 一致 | 呼び出し辺と到達集合を分ける。別の呼び先から同じ値を得る場合も、次版に新しい依存を残す |
| rustc・引数の型変更 | 一致 | 過剰 `sibling` 1件 | ヘッダー変更を所有元の差として扱った。引数と ABI の読者を取り出し、同じ所有元で別名 `neighbor::unaffected` を使う例を対照にする。試作には狭い `signature_delta` があるが、この比較では再実行していない |
| rustc・公開関数の本文変更 | 一致 | 一致 | リンク後ファイルの差と公開面の差を独立に採点する |
| Salsa・同じ値への再計算 | 一致 | 過剰 `app` 1件 | ローカル改名が構文上の起点になった。束縛関係に影響がないとビルド前の投影で証明できる場合だけ絞る。証明がなければ過剰として残し、red-green の省略を転記しない |
| Salsa・低 durability の更新 | 一致 | 過剰 `sibling` 1件 | cfg で候補を変える所有元全体を選んだ。設定値、展開位置、変わった公開名をたどり、無関係な名前の読者を外せるかを調べる。Salsa の durability 自体は移さない |
| HotSpot・既定の前提を破る実装の追加 | 一致 | 過剰 `sibling` 1件 | 同じ所有元へ広げた。receiver、置換、名前を含む候補と不在を照合し、既定メソッドだけを読んでいた項目に届くかを確認する |
| V8・公開前の候補変更 | 一致 | 過剰 `sibling` 1件 | import の差を所有元の候補変更として扱った。変更の起点を import が変える名前と名前空間、そこで実際に選ぶ候補に絞る |

この7件では、所有元による代用が5件中4件の余分な候補を説明する。名前を絞る設計を `sibling` 個別の例外にせず、同一所有元の独立した二つの読者、別所有元から同じ名前を glob で読む読者、編集後に初めて到達する読者を組み合わせて検査する。マクロでは同じヘッダーを出す本文変更と、同じ呼び出し位置から宣言を追加・削除する変更を対にする。

### 上流の性質を確かめる表

| 合格条件 | 変更の検知 | 影響範囲の検知 |
| --- | --- | --- |
| 上流テストの期待の移植 | 試作の手指定結果7/7。rustc の HIR/MIR ごとの `rustc_clean` は本文・ABI・レイアウトの観測に変換できるものを追加し、Salsa の同値と循環回復中の記録を移す。durability は採らない | 試作の手指定成果物は2/7。Zig の名前追加・公開性、RA の展開投影、HotSpot の既定メソッド、V8 の公開順を移し、実際の結果差で再評価する。各不一致を報告する |
| 不変条件と変異 | 試作 TLC で `ValidReuse` と `CurrentPublication` を検査済み。新版は「全前提を確認」「同値でも依存は更新」「世代をまたぐ誤公開なし」を性質テストでも対照する | 試作 TLC の `ExactImpact` は同じ抽象グラフ上の逆探索と前向き到達の一致。新版は不在・展開・未知の候補を含む小モデルを作る。観測値は各成果物に与えた小さな入力・出力関数の前後差で定め、グラフの閉包は正解の計算に使わない。前提の記録漏れ・逆辺欠落・過剰な所有元伝播を変異で検出する |
| 上流の失敗を反例にする | JSC/V8 の準備・公開間の変更、Truffle の失敗時の処理、Salsa の暫定循環値と記録漏れ、世代 ABA、Zig の既定値変更、rustc の不安定な指紋 | HotSpot の既定・抽象メソッド、Zig の空の名前検索、RA の proc macro 入力欠落と glob 循環、PyPy の橋渡しの先の読者。出典と実際の失敗を同じ試験記録に置く |
| 出典・採否・実装・テストの機械照合 | 試作の対応表を保存。再実装に合わせ、新しい各設計要素と実行テストを登録する | 同じチェックで影響の設計要素も追跡する。実測値の採取と集計のテストを、予測器の単体テストと区別して登録する |

JIT の実行中フレーム再構成・弱参照の回収・GC・tiered compilation の昇格は AOT に対応する観測値がない。Salsa の DB 時刻・durability・暫定値や rustc 内部クエリの名称を一致件数に入れない。引き継ぐ不変条件は、結果の前提、読者への伝播、公開順と、同じ版の再現性で検証する。

試作の `TypedChangeImpact` は OpenJDK 17.0.2、TLC 2.19、2 worker で、生成6,480、相異5,184、探索待ち0、違反0。`omitAssumption` は `ValidReuse`、`missingReverse` と `useCutoff` は `ExactImpact`、`allowStale` は `CurrentPublication` で反例になった。この記録は第18ターンのモデルの結果で、訂正後の評価や ELF の挙動を確認したものではない。今回の設計レビューではモデルを更新していない。

### 次の TLA+ モデルで検査する不変条件と変異

基準モデルでは同一値に戻る三版、複数の依存を順に読む分岐、空の候補 bucket、循環回復、外部入力の AlwaysEval、同じ名前の異なるスコープ、二つの成果物とテストを含める。実測の対照となる小さな成果物・テストの値関数を依存グラフとは別に定義する。以下はモデル改訂時の検査仕様であり、このレビューで TLC を再実行した結果ではない。

| 不変条件 | 検査する性質 | 反例を出す変異 |
| --- | --- | --- |
| `ValidReuse` | 再利用した値は現行入力から実行した値と一致し、読んだ前提と確認済み不在をすべて照合済み | `omitNegativeRead` で空 bucket を受領書から落とす |
| `OrderedValidation` | 最初の red より後の旧読み取りを強制しない。Unknown は再帰または論理キーから再計算し、AlwaysEval を旧メモから確定させない | `sortOldReads`、`trustUnknown`、`reuseAlwaysEval` |
| `CurrentReadTrace` | 同値の再計算でも新版の読取を保持する。回復関数が読んだ入力は回復を行う計算に記録し、呼び出し側にはその結果への辺だけを持たせる | `keepOldTraceOnEqual`、`leakCycleReads` |
| `CurrentPublication` | 版の値が元に戻っても公開権限は戻らない。欠損・暫定値の混ざった世代は公開しない | `publishStaleEpoch`、`publishProvisional` |
| `NoMissedImpact` | 独立に定めた結果差の集合が予測に含まれる | `dropReverseEdge` または `cutoffImpactOnEqual` |
| `BoundedImpactOnFixture` | 名前と候補だけを変えた既知の小例で独立した別名の読者を予測に加えない | `widenToWholeOwner` |

### alopexDB 全体への机上見積もり

ビルドは行わず、保存ログの対象と同じ alopexDB `ff4148c2a906bfa221a1123a209549f22ee32088` の `Cargo.lock` を `git show` で取得した。依存の名前と版を解決し、バージョンの違うノードを分けて有向辺を一度ずつ数えた。全構成・dev 依存を含む上限のグラフは **694ノード、2,025辺、ローカル9ノード**。逆到達すると `serde_core@1.0.228` は139ノード（ローカル9）、`libc@0.2.186` は190ノード（ローカル9）。これはクレート単位の粗い候補範囲で、実際に型付けや LLVM へ渡す集合ではない。

同じ版の Linux の [2.8c 候補と集計](step-29a-typed-frontend.md#保存ログからの見積もり) では402候補のうち直接停止129、選ばれた依存による停止143、target-boundary 121、通過9。保存ログの `BLOCKED` の一辺を逆向きにつないで辿ると `serde_core` の記録上の根には14候補が付く。694ノードの lock グラフと違い、ログは観測した先頭の依存停止だけを示す。名前・型・trait・標準メソッドの状態移植が直接届き得るのは、既存集計の主要4分類の最大92件（スクリプト停止なしで89件）。実際に先頭診断を解消する幅は0–89件。下流の build.rs・未対応 lowering・リンクがあるため、候補の通過や全体ビルド成功の件数へ換算しない。121件の target-boundary を解除する見込みも計上しない。 [対象の候補表](step-28c-candidate-comparison.tsv) · [2.9b 比較プローブ](step-29b-typed-items.md#比較プローブと引き継ぎ)

### 固定ソースを数えた局所編集の見積もり

[集計スクリプト](../../../scripts/audit-step29c-alopex-scope.py) は固定コミット `ff4148c…` のローカル9クレートの `src/**/*.rs` と `build.rs` を Git の blob から取得し、Rust の構文木で本文のある関数と call expression の参照位置を数える。test 属性や cfg で無効になるものもソースの上限母集団に残した。関数名と一致する参照候補には本文中の呼び出し以外の識別子も入るため、関数値の参照を拾う一方、同名ローカル値を含み得る。マクロが生成する本文と実行時の到達はこの表に含めない。呼び出し記法のうち `Cargo.lock` の対象クレートとその依存で同じ名前の宣言が一つだけあるものを、試算用の参照辺にした。動的呼び出しや曖昧な名前の解決を証明するものではない。9クレートは宣言上の8 workspace members と別扱いの `alopex-tools`。ローカル逆到達は編集元を含む1〜8クレートで、9クレートを各編集の影響先とは扱わない。

| クレート | ソース上の本体 | 呼び出し記法 | 関数名と一致する参照候補 | 名前候補一つの呼び出し | 局所逆到達クレート | 領域内の本体上限 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| alopex-cli | 918 | 7,531 | 9,393 | 1,887 | 2 | 1,454 |
| alopex-cluster | 444 | 2,444 | 4,123 | 545 | 5 | 2,987 |
| alopex-core | 1,806 | 16,238 | 15,768 | 2,085 | 8 | 7,970 |
| alopex-dataframe | 551 | 5,360 | 6,152 | 1,140 | 8 | 7,970 |
| alopex-embedded | 511 | 5,066 | 5,584 | 987 | 4 | 2,543 |
| alopex-py | 578 | 4,650 | 5,140 | 874 | 1 | 578 |
| alopex-server | 536 | 4,860 | 6,165 | 1,237 | 2 | 1,454 |
| alopex-sql | 2,626 | 26,257 | 35,885 | 5,938 | 8 | 7,970 |
| alopex-tools | 46 | 809 | 227 | 170 | 1 | 46 |

中央値・90%点（nearest rank）・最大は次のとおり。構文木から選んだ編集候補全部を母集団とした **再実行候補のシナリオ**。実際に再実行した数ではなく、内容不変での短絡は別に下げ要因として残す。本文が caller へ import された場合は本文局所シナリオの代わりに呼び出し伝播の列を参照する。

| 編集種別 | 選んだ起点と伝播モデル | 件数 | 中央値 | 90%点 | 最大 |
| --- | --- | ---: | ---: | ---: | ---: |
| 無変更 | 入力同一 | 1 | 0 | 0 | 0 |
| 本体（局所）、無編集の成果物要求切替の再利用ヒット | 各本文がそのまま LLVM の他入力を変えない場合／要求差だけで本文が再利用できる場合 | 8,016／1 | 1／0 | 1／0 | 1／0 |
| シグネチャ・trait の既定本体・型配置・具象引数 | 宣言の参照元へ伝わる例の代理として、各関数から一意な名前辺の逆到達 | 8,016 | 1 | 21 | 1,909 |
| 可視性・impl・上書き・use・glob・マクロ・特殊化 impl | 各書き換え対象ファイルの本文を起点に一意辺で逆到達 | 348 | 29 | 173 | 2,064 |
| feature 単独（N2） | 変更した feature を構文上読む本文とその一意名の読者 | 14 | 13.5 | 190 | 559 |
| feature 以外の cfg 単独（N2） | 変更した cfg 値を構文上読む本文とその一意名の読者 | 26 | 6 | 464 | 568 |
| 依存の版（ローカル起点） | 9クレート各々を起点にローカル依存閉包の本文全体を候補にする上限モデル | 9 | 2,543 | 7,970 | 7,970 |
| sysroot | ローカルの全本文が同じ sysroot の事実を読む場合の上限 | 1 | 8,016 | 8,016 | 8,016 |

N2 の推定では、同じ固定ソースで `#[cfg]`、`#![cfg]`、`cfg_attr` の条件、`cfg!` の構文から、所有クレートと一つの述語を組にした。変更述語を直接読む本文だけを起点にし、一意な名前辺を逆にたどった。直接本文に帰属できた件数の中央値／90%点／最大は feature が4.5／33／35本、その他 cfg が2.5／446／505本。本文以外の条件も見つかったのは各10ケースで、モジュール・再公開・展開によって現れる読者をこの場では解決していない。Cargo の feature 伝播による複数の述語の変更は、解決済みの変更述語集合の和で評価する。

同じケースをクレート逆到達全体で候補にした場合の中央値／90%点／最大は、feature が7,970／7,970／7,970本、その他 cfg が2,543／7,970／7,970本。表の N2 行は、述語を読まない本文を起点から外したときの**構文モデルの候補数**であり、安全な実影響集合の上限とは言えない。実装後は、確認できた A6 読み取りだけを照合し、未知の読者を含めて精度を測る。8行／本を照合する仮定で、モデルの90%点190・464本はそれぞれ約10.2 ms・25.0 ms。この二数値は局所候補の費用内訳に限り、全体の損益分岐点には使わない。ファイル読み込みや展開などの費用は別に加える。

照合費の机上値は、191 B の行の JSON decode・値比較・SHA-256 を Python 3.9 で計測した中央値 6.737 µs、90%点 6.869 µs を代理にする。照合の母数は影響候補ではなく、今回要求して受領書を検証する**全本体数** `N_requested`。仮に各本体で8行読むなら総費用は `N_requested × 8 × 6.737 µs`。13.4万本を要求すると約7.22秒で、再実行費を1.25 ms/本とすると回収に初めて届くのは5,778本の省略時。これは実装での計測値ではない。局所の候補数は再実行側の感度に用い、ファイル読み込み・発行・圧縮・リンク費は個別に測る。

| 想定 | 机上の桁と前提 |
| --- | --- |
| 冷間の型付け | 既存 RA の52,184本・1.25 ms/本を参考に、既存見積もりの13.4万本をすべて要求した場合は約168秒相当。需要数が13.4万より少ないなら比例式の分子を実需要へ置く。移植後の一項目時間と名前決定・永続化・LLVM の費用は未測定で、冷間の改善幅は未確定 |
| LLVM の投入量 | 保存された400項目・32成果物の第13ターンと2.9bの同じ入力を対照にする。5編集の記録では、2.9b の冷間12,832本に対し48〜233本（12,599〜12,784本減）。編集後は2.9b の10,816〜12,832本に対し1〜13本。同一ケースごとの差は10,803〜12,831本。第13ターンの編集後／冷間の比は、葉1/233から呼び先13/54まで編集で幅がある。これらは縮小グラフの投入数で、全体の再実行率には外挿しない |
| CAS の物理割当 | 同じ対照で、冷間は2.9b 1,245,184〜1,257,472 B、第13ターン540,672〜561,152 B。同一ケースの削減は696,320〜704,512 B。編集後は2.9b 1,759,232〜1,802,240 B、第13ターン897,024〜937,984 B。対応する削減は829,440〜892,928 B。A6 の移植それ自体がこの差を生んだという意味ではない。LLVM の投入重複を維持して避けられた場合の対照として使う |
| 新規記録の費用 | 現行のコンパクト JSON で短いモジュール名の `LookupBinding` と32バイトの内容指紋の配列を1行にした例は191 B。約190 B/行を追加記録の論理費用の感度計算に使う。13.4万本すべてに新規1行なら25,460,000 B、新規8行なら203,680,000 B。重複を排して既存 fact と参照を共有できた行は増分から外れる。pack 圧縮・索引・前版の保持・ページ境界を含む物理差とは別。縮小入力でも新規400×8行は608,000論理 Bに達するので、先の CAS 削減と相殺し得る規模。追加行数・圧縮と物理割当・一時作業ファイルは計測まで未確定 |

比較値は既存の `measure-final` の400項目で2.9b・第13ターンの対が残る各4試行の中央値を再集計した。今回の修正候補の性能判定には使用しない。

机上の優先順位は、依存の広い宣言や impl を読む箇所でも、実際の名前・trait bucket・型配置の読取だけで A6/A7 の仕事を決められるようにすること。成果物を通した節目の効果は、対象の確定後に時間・物理割当・RSS・書き込み・LLVM 実入力を計り、ここで示した項目数の感度と照合する。 [既存の本体数・費用の資料](step-29a-typed-frontend.md#全体コストの感度)


## 資源の対比較と試作時の観測

主指標は30項目の冷間壁時計時間。副指標は残り6条件の冷間・編集時間、7条件の最大 RSS と書込ブロック、ELF と CAS の物理割当。冷間は空の CAS で、ページキャッシュは各版共通の定常条件。第11ターン `6006888` と第13ターン `db52ac0` を同じオフライン bootstrap イメージで組ごとに順序を反転し、30項目では12組、他の条件は最低5組。ウォームアップ1回を除き、外れ値は捨てない。対応差の中央値、四分位範囲、分布の幅、再抽出した区間を報告する。実質同等を主張する境界は壁時計 ±0.1秒、RSS ±1 MiB、書込 ±8ブロック。過去の中央値だけからは同等性を判定しない。差の帰属には LLVM の投入と実際の job、リンク入力の一時書き込み、CASの書き込みを区別する。物理割当はブロック単位の実測で合格条件を判定する。

計時とは別に400項目の辺変更をシステムコールで追った。第11ターンは冷間・編集を合わせて82個の一時 object をファイル化し、第13ターンは86個だった。差は4個・3,600論理 Bで、各 object が最低1ブロックを使うため32書込ブロックに対応した。シンボル束縛用の対応表と変換後の object は両版とも各6個で、件数差の原因ではなかった。共有領域を狭める代わりに一時ファイルへの書き戻しが増える設計を見直す。ORC の `SimpleCompiler` が生成とキャッシュの双方に同じ memory buffer を渡す境界に合わせ、LLD と返却した object 参照から読める短命の不変イメージを使う。Linux の sealed memfd を共有 workspace の寿命で管理し、128ファイルとページ単位の1 MiBを上限にする。利用できない場合と上限を超えた分は従来の一時ファイルへ戻す。CAS の永続 object と成果物は従来の同期・公開を通す。ディスクからメモリに移る費用も見るため、最大 RSS と cgroup の全体・匿名・shmem をまとめて測る。 [LLVM 14 SimpleCompiler](https://github.com/llvm/llvm-project/blob/f28c006a5895fc0e329fe15fead81e37457cb1d1/llvm/lib/ExecutionEngine/Orc/CompileUtils.cpp)

第11・13ターンの84試行で、30項目の冷間中央値は1.551→1.537秒。12組の差の中央値は−0.030秒、IQR −0.058〜+0.078秒、対応 bootstrap の95%区間は−0.062〜+0.089秒だった。区間は事前の±0.1秒内で、以前の+0.222秒の差は再現しなかった。最大 RSS の対応差の95%区間も全7条件でゼロを含み、区間の端点は−652〜+696 KiBに収まった。計測環境での実質同等の範囲内だった。内部編集4種の書き込みは全5組で、本文とABIが+16、辺と副作用が+32ブロックと再現した。


訂正後の受け入れは、strip なしの32成果物・共有30／62／400項目で、実行ファイル8,192 B、冷間の CAS 全体の物理割当が第11ターン以下、冷間・編集後の時間・CAS・最大 RSS・匿名メモリ・書き込みが2.9b以下という条件を再確認する。内部編集と独立末端の編集を両方測り、変更の検知と影響範囲のどちらも編集種別ごとに取りこぼし0を確認する。第18ターンの修正候補の最終計測は126試行予定のうち90試行で中断した。比較の判定には使わない。今回の設計レビューでは CI、TLC の新モデル、訂正後の精度評価、資源の確定計測は未実施。

## 設計と出典・検証の対応表

既存経路で参照できる開始点と回帰テストの対応。第18ターン試作のテスト実績は上の履歴に残し、ここでは設計コミットのツリーから実行できるテストを登録する。上流からの移植そのものの合否は各段の追加検証で確かめる。
試作テストの位置と本文も、上の手順と同じキャッシュ照合で検査する。

| 出典 | 採否と理由 | LAMINARIA のコード | 検査 |
| --- | --- | --- | --- |
| [rust] `try_mark_previous_green`、[rust-body] `change_callee_function`、[rust-abi] `Change Parameter Type`、[rust-visibility] 公開面と本文 | 採用。入力照合と結果同値を別にする。Hir/MIR の各内部クエリの個別計測は対応しない | `crates/laminaria-ir/src/ra_frontend/typed/incremental.rs`#`replay` | `crates/laminaria-run/tests/llvm_ir_backend/typed_impact.rs`#`step29c_edit_impact_against_clean_build` |
| [salsa] `backdate_if_appropriate`、[salsa-test] `synthetic_write` | 採用。検証と再実行を別に観測する。durability の階層は採らない | `crates/laminaria-ir/src/ra_frontend/typed.rs`#`analyze_for_cache` | `crates/laminaria-run/tests/llvm_ir_backend/typed_impact.rs`#`step29c_edit_impact_against_clean_build` |
| [salsa-cycle] 循環回復の依存の帰属、[adapton] `clean_comp`、[adapton-paper] §5 | 採用。試作で対応するのは前提照合と独立冷間の一致まで。回復の依存帰属は新設計の検査で扱う | `crates/laminaria-ir/src/ra_frontend/typed/reads.rs`#`matches` | `crates/laminaria-run/tests/llvm_ir_backend/typed.rs`#`step29c_body_and_signature_propagation_survive_restart` |
| [bazel] `setValue`、[shake] 再評価のコア、[build] §2.3 | 採用。同じ結果では先の計算を短絡できる。Bazel/Shake のスケジューラは不要 | `crates/laminaria-ir/src/ra_frontend/typed.rs`#`analyze_for_cache` | `crates/laminaria-run/tests/llvm_ir_backend/typed_impact.rs`#`step29c_edit_impact_against_clean_build` |
| [hotspot] `mark_dependent_nmethods`、[hotspot-issue] `DepChange`、[hotspot-case] `DefaultRootMethod` | 採用。選択と「候補がまだない」ことを分け、旧グラフから読者をたどる。実行フレームの deopt は対象外 | `crates/laminaria-ir/src/ra_frontend/typed/incremental.rs`#`replay_with` | `crates/laminaria-run/tests/llvm_ir_backend/typed_impact.rs`#`step29c_edit_impact_against_clean_build` |
| [v8] `Commit`、[v8-groups] `DependentCode`、[v8-case] バックグラウンド生成中の prototype 更新、[v8-guard] shape 更新 | 採用。前提が失効した状態を既知の値扱いしない。インタープリタ復帰は対象外 | `crates/laminaria-ir/src/ra_frontend/typed/reads.rs`#`matches` | `crates/laminaria-run/tests/llvm_ir_backend/typed.rs`#`step29c_body_and_signature_propagation_survive_restart` |
| [jsc] `fireAllSlow`、[graal] `registerDependency` | 採用。発火・登録の順序から、以前の世代の計算を新版として発行できない契約を確認する。実行コードの寿命管理は対象外 | `crates/laminaria-run/src/llvm_handoff/items/artifact.rs`#`build_typed_inner` | `crates/laminaria-run/tests/llvm_ir_backend/typed_impact.rs`#`step29c_edit_impact_against_clean_build` |
| [orc-lazy] `LazyReexports`、[orc-reopt] `rt_reoptimize`、[dotnet-tier] `TieredCompilationManager`、[dotnet-rejit] `ReJitManager` | 採用。シンボルと機械コードの版を分ける。実行中の差し替えやカウンタ昇格を ELF に加えない | `crates/laminaria-run/src/llvm_handoff/items/artifact.rs`#`seal_artifact` | `crates/laminaria-run/tests/llvm_ir_backend/typed.rs`#`step29c_keeps_aot_codegen_profiles_distinct_in_one_cas` |
| [luajit] `lj_trace_flush`、[pypy] `QuasiImmut.invalidate`、[pypy-test] quasi-immutable の reader | 採用。未知なら候補を保持し、すべての前提がそろったときだけ再利用する。trace exit の実行状態の復元は対象外 | `crates/laminaria-ir/src/ra_frontend/typed/reads.rs`#`matches` | `crates/laminaria-run/tests/llvm_ir_backend/typed.rs`#`step29c_body_and_signature_propagation_survive_restart` |
| [livepp] ABI・データ配置、[kpatch] 関数置換 | 見送り。実行中の命令の差し替えを採ると A12 の sealed ELF の契約が変わる。ABI を入力、object を出力として扱う | `crates/laminaria-run/src/llvm_handoff/items/artifact.rs`#`seal_artifact` | `crates/laminaria-run/tests/llvm_ir_backend/typed.rs`#`step29b_native_artifact_kinds_and_prebuilt_links` |
| [zig] `namespace_name`、[ra] `transitive_rev_deps` | 採用。項目を特定できる場合はその読者だけ、未選択候補が変わり得る場合は所有元の逆依存に広げる。ZIR と RA の内部キーを永続化しない | `crates/laminaria-ir/src/ra_frontend/typed/incremental.rs`#`replay_with` | `crates/laminaria-run/tests/llvm_ir_backend/typed_impact.rs`#`step29c_edit_impact_against_clean_build` |
| [rst] §2–4 dangerous edges と test-on-edge | 採用。到達するテストだけを列挙する。未収集の実行カバレッジを安全性の根拠には使わない | `crates/laminaria-run/tests/llvm_ir_backend/typed_impact.rs`#`impact` | `crates/laminaria-run/tests/llvm_ir_backend/typed_impact.rs`#`step29c_edit_impact_against_clean_build` |
| [orc-compile] `SimpleCompiler` | 採用。一時 object に共有イメージを使い、永続化は CAS に委譲する。Linux のメモリ上限と通常ファイルへの復帰を持つ | `crates/laminaria-run/src/llvm_handoff/items/pack.rs`#`pack_objects` | `crates/laminaria-run/tests/llvm_ir_backend/typed.rs`#`step29c_packs_live_objects_and_collects_edit_history` |

[adapton]: https://github.com/Adapton/adapton.rust/blob/ea903dd961bee3568c483a18a72983d9f4ef5ed2/src/engine.rs
[adapton-paper]: https://www.cs.tufts.edu/~jfoster/papers/cs-tr-5027.pdf
[bazel]: https://github.com/bazelbuild/bazel/blob/0f4e2ea46c0a8bdfdcf02b4bb6f6f624c89e205e/src/main/java/com/google/devtools/build/skyframe/IncrementalInMemoryNodeEntry.java
[build]: https://simon.peytonjones.org/assets/pdfs/build-systems-original.pdf
[dotnet-rejit]: https://github.com/dotnet/runtime/blob/9d5a6a9aa463d6d10b0b0ba6d5982cc82f363dc3/src/coreclr/vm/rejit.cpp
[dotnet-tier]: https://github.com/dotnet/runtime/blob/9d5a6a9aa463d6d10b0b0ba6d5982cc82f363dc3/src/coreclr/vm/tieredcompilation.cpp
[graal]: https://github.com/oracle/graal/blob/ccf20099c36fddb67dd1522535f1c3a02360849d/truffle/src/com.oracle.truffle.runtime/src/com/oracle/truffle/runtime/OptimizedAssumption.java
[hotspot]: https://github.com/openjdk/jdk/blob/22a5f8e8717cbd0f6b1941c4f58e48b7498dc87a/src/hotspot/share/code/dependencyContext.cpp
[hotspot-case]: https://github.com/openjdk/jdk/blob/22a5f8e8717cbd0f6b1941c4f58e48b7498dc87a/test/hotspot/jtreg/compiler/cha/DefaultRootMethod.java
[hotspot-issue]: https://github.com/openjdk/jdk/blob/22a5f8e8717cbd0f6b1941c4f58e48b7498dc87a/src/hotspot/share/code/dependencies.cpp
[jsc]: https://github.com/WebKit/WebKit/blob/71e9303e830ac6c503d30b01887e96933758e76a/Source/JavaScriptCore/bytecode/Watchpoint.cpp
[kpatch]: https://github.com/dynup/kpatch/blob/4f9faad80fe33d52292491d1177b0dac5475d091/kmod/core/core.c
[livepp]: https://liveplusplus.tech/docs/documentation.html
[luajit]: https://github.com/LuaJIT/LuaJIT/blob/b82d612fe6d4d9901e63cb9fb9d7ddd201b03180/src/lj_trace.c
[orc-lazy]: https://github.com/llvm/llvm-project/blob/cd708029e0b2869e80abe31ddb175f7c35361f90/llvm/lib/ExecutionEngine/Orc/LazyReexports.cpp
[orc-reopt]: https://github.com/llvm/llvm-project/blob/3623fe661ae35c6c80ac221f14d85be76aa870f1/llvm/lib/ExecutionEngine/Orc/ReOptimizeLayer.cpp
[pypy]: https://github.com/pypy/pypy/blob/19a27c1d1dc7eb6fd84aeb49e6f36876cd1425d2/rpython/jit/metainterp/quasiimmut.py
[pypy-test]: https://github.com/pypy/pypy/blob/19a27c1d1dc7eb6fd84aeb49e6f36876cd1425d2/rpython/jit/metainterp/test/test_quasiimmut.py
[ra]: https://github.com/rust-lang/rust/blob/55c4dfed758e741620e3320ed472ff5c4140856a/src/tools/rust-analyzer/crates/base-db/src/input.rs
[rst]: https://www.cs.purdue.edu/homes/xyzhang/spring07/Papers/p173-rothermel.pdf
[rust]: https://github.com/rust-lang/rust/blob/55c4dfed758e741620e3320ed472ff5c4140856a/compiler/rustc_middle/src/dep_graph/graph.rs
[rust-abi]: https://github.com/rust-lang/rust/blob/55c4dfed758e741620e3320ed472ff5c4140856a/tests/incremental/hashes/function_interfaces.rs
[rust-body]: https://github.com/rust-lang/rust/blob/55c4dfed758e741620e3320ed472ff5c4140856a/tests/incremental/hashes/call_expressions.rs
[rust-visibility]: https://github.com/rust-lang/rust/blob/55c4dfed758e741620e3320ed472ff5c4140856a/tests/incremental/hashes/exported_vs_not.rs
[salsa]: https://github.com/salsa-rs/salsa/blob/18f1f7c12bd9f9b87f19abc02958943ada377d1e/src/function/backdate.rs
[salsa-cycle]: https://github.com/salsa-rs/salsa/blob/18f1f7c12bd9f9b87f19abc02958943ada377d1e/tests/cycle_recovery_dependencies.rs
[salsa-test]: https://github.com/salsa-rs/salsa/blob/18f1f7c12bd9f9b87f19abc02958943ada377d1e/tests/synthetic_write.rs
[shake]: https://github.com/ndmitchell/shake/blob/526051c894aa88addb845e3e6b52b02a69becf8a/src/Development/Shake/Internal/Core/Build.hs
[v8]: https://github.com/v8/v8/blob/40df2d08a0652958ef7c87d6ed9209fd16487f14/src/compiler/compilation-dependencies.cc
[v8-case]: https://github.com/v8/v8/blob/40df2d08a0652958ef7c87d6ed9209fd16487f14/test/mjsunit/compiler/concurrent-proto-change.js
[v8-groups]: https://github.com/v8/v8/blob/40df2d08a0652958ef7c87d6ed9209fd16487f14/src/objects/dependent-code.cc
[v8-guard]: https://github.com/v8/v8/blob/40df2d08a0652958ef7c87d6ed9209fd16487f14/test/mjsunit/compiler/deopt-lazy-shape-mutation.js
[zig]: https://github.com/ziglang/zig/blob/e4cbd752c8c05f131051f8c873cff7823177d7d3/src/Zcu/PerThread.zig
[orc-compile]: https://github.com/llvm/llvm-project/blob/f28c006a5895fc0e329fe15fead81e37457cb1d1/llvm/lib/ExecutionEngine/Orc/CompileUtils.cpp
