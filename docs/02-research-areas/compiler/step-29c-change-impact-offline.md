# Step 2.9c 設計レビュー用のオフライン読解資料

論文・技術報告・Zig の実装を参照できない環境で本稿の判断を点検するための原文箇所と読解メモ。短い原文箇所と、設計の判断に関わる日本語の読解メモを収録する。元の版・節・ファイルを併記する。主要な JIT のコード上の観測は [設計文書の研究メモ](step-29c-change-and-impact.md#出典ごとの研究メモ) にある。

| 資料と原文位置 | 確認した仕組み | LAMINARIA の判断 |
| --- | --- | --- |
| Paleczny・Vick・Click, *The Java HotSpot Server Compiler*, JVM 2001, §5・§7 | コールサイトの型情報と階層解析を使う最適化および脱最適化の対象を示す。活動中フレームの復帰では状態復元のための情報が必要 | AOT ではコール先の一意性を証明する入力と、その証明が無効になる範囲を採る |
| Kotzmann ほか, *Design of the Java HotSpot Client Compiler for Java 6*, TACO 2008, §2.6 | クラス追加が以前の最適化の前提を崩す場合があり、該当するコードを失効させる。現行フレームへの復帰は別機構 | 既存の呼び先以外に、候補の不在と探索範囲も観測する。出力の確認は独立に行う |
| Rothermel・Harrold, *A Safe, Efficient Regression Test Selection Technique*, TOSEM 1997, §2 Definitions and Assumptions、§3 の Fig. 2、§4 | 旧・新の制御フローグラフで同じ辺ラベルをたどり、行き先の文等が違う辺を見つける。辺に対応する旧テストの通過集合から候補を選ぶ。候補に入ったテストが結果上も変化するという結論は出ない。公開 API や LLVM 入力の判定は扱っていない | 予測と実行結果の集合を分け、テスト選択を旧グラフの到達だけで採点しない。静的な呼び出しだけで旧実行の通過辺を再現できると仮定しない |
| Hammer ほか, *Adapton: Composable, Demand-Driven Incremental Computation*, PLDI 2014, §4–5 と §6.2 | demanded computation graph に、要求されて得た値と依存を記録する。入力更新で読者を dirty にし、値が要求されたときだけ再検証する。結果の同値は再実行を抑えられる。ベンチマークの倍率は非要求出力がある計測条件に依存する | 需要時検証、同値による打ち切り、独立冷間との一致を採る。実行を省いた量を影響予測の精度に使わない |
| Mokhov・Mitchell・Peyton Jones, *Build Systems à la Carte*, ICFP 2018, §2.3 と動的依存の例 | 静的に全依存を列挙できるルールと、入力値を読んでから次の依存が決まるルールがある。前の依存が変わると後で読むキーが以前とは異なり得る。値が同じものを下流で省力化するには、値の変化と実行した事実を分ける | 旧読取順で検証して最初の red で止め、現行計算が依存を取り直す。処理時間と結果の有無は独立に評価 |
| Sunho Kim, *GSoC 2023 Report*, “Enabling re-optimization in clang-repl” | 旧方式のライブラリへの dlopen は後から入れた静的初期化子を実行していた。新しい ELF ORC runtime では実行しなかった。この扱いをどうするかは報告時点で議論中だった | シンボル交換の成功／失敗と、初期化子の実行契約を別の観測として扱う。A12 の完成ファイルと実行結果を対照にする |
| Nolander, *Parallel Query Systems*, 2023, §2.3.1.1 と §2.3.1.3 | red-green は旧依存を検証してから値を比較する。durability は入力群ごとの変更を前提にまとめて検証を省く追加機構 | red-green と同値判定を移植する。A6 の観測は個々の値で検証し、durability は採らない |
| Hölzle・Chambers・Ungar, *Debugging Optimized Code with Dynamic Deoptimization*, PLDI 1992, §3–4 | 最適化済み activations の復元点と、元メソッドとインライン化先の依存による無効化を区別する。実行中のフレームを復元する話と、仮定の失効を検知する話は別工程 | AOT に必要な依存記録と公開時検証を適用する。フレーム状態は受領書に持たせない |
| Daloze, *Thread-Safe and Efficient Data Representations in Dynamically-Typed Languages*, §3.4.2 | 定数として扱った Assumption を生成コードにひも付け、失効で登録コードを通知する。次の有効性は別の前提オブジェクトで表す | 同じ値への回帰と、旧世代による公開権限を区別する |
| Schneider・Bolz, *The Efficient Handling of Guards in the Design of RPython's Tracing JIT*, §3–4 | ガード失敗時に仮想値とインタープリタ状態を復元する。回復情報の共有は実行時の領域を抑える | PyPy の実装で見た前提の粒度を参考にする。AOT での復元スタックは追加しない |

一次資料の取得先。 [HotSpot Server](https://www.usenix.org/legacy/events/jvm01/full_papers/paleczny/paleczny.pdf) · [HotSpot Client](https://www.complang.tuwien.ac.at/andi/java-hotspot.pdf) · [Rothermel–Harrold](https://www.cs.purdue.edu/homes/xyzhang/spring07/Papers/p173-rothermel.pdf) · [Adapton](https://www.cs.tufts.edu/~jfoster/papers/cs-tr-5027.pdf) · [Build Systems à la Carte](https://simon.peytonjones.org/assets/pdfs/build-systems-original.pdf) · [Kim](https://compiler-research.org/assets/docs/Sunho_Kim_GSoC23_Report.pdf) · [Nolander](https://www.diva-portal.org/smash/get/diva2%3A1783240/FULLTEXT01.pdf) · [SELF](https://bibliography.selflanguage.org/_static/dynamic-deoptimization.pdf) · [Daloze](https://eregon.me/blog/assets/research/thesis-thread-safe-data-representations-in-dynamic-languages.pdf) · [PyPy のガード](https://stups.hhu-hosting.de/downloads/pdf/schneider_efficient_2012.pdf)

## 原文の照合箇所と配布版

- Rothermel–Harrold §2.1 の辺の定義は “test k in T traversed edge” を条件とする。旧テストごとの実行情報を使うという根拠。取得した PDF の SHA-256 は `8fee2a3d3acb5594027fd9a94d1935f8f7780644281d366c8e4b825df7c03d5d`。
- Adapton §6 のグラフの説明は “each node in the graph represents a thunk” に続き、辺は force を行う計算からその対象を指すとする。取得した PDF の SHA-256 は `55e072624786a22dbe99137374b338fd575a7b42c4efa38712c9a47800090837`。
- Kim の静的初期化子の記録は “We're still discussing what to do about this.” と結ぶ。取得した PDF の SHA-256 は `0c5005898f21aebf69738a42978e43695a5938b9d46746746acf848c21e18fad`。
- Build Systems à la Carte ICFP 版の取得ファイルの SHA-256 は `d6c175a48cc908ca3f185e1fb4620e3278c5655218ac687d83dfa7f405624ede`。

## Zig 0.16.0

| 原文箇所 | オフラインで点検する観察 |
| --- | --- |
| Lugg の *Inside Zig's Incremental Compilation*、変更した ZIR・無効化・再解析の説明 | 変更ファイルでは現行の ZIR と旧命令を対応付ける。解析単位は必要な入力を依存として登録する。読み取りの種類を分けて、全ファイルの更新を全宣言の意味変更と同一視しない |
| `Sema.zig::lookupInNamespace`（6094行付近） | まず名前空間を最新にし、追跡できる宣言がある場合は、公開・非公開マップを検索する**前**に `namespace_name` の依存を登録する。検索結果が空でもこの行は残る |
| `Zcu/PerThread.zig`（930–975行） | 旧・新の名前に公開性を添えて照合する。名称の追加・削除、同じ名前の公開性変更を特定し、影響する `namespace_name` に通知する。名前集合の列挙をした読者には `namespace` にも通知する |
| `InternPool.zig` の依存行、`Zcu.zig::markDependeeOutdated`／`markPoDependeeUpToDate` | 入力の種類別に読者の連結リストを持ち、再解析時は古い依存行を取り外す。確実に古い単位と、その可能性が残る候補を分ける。同値で未確定の波及を取り消す処理は変更検知に対応する |
| `test/incremental/add_decl_namespaced`、`make_decl_pub`、`change_fn_type` と issue #25872 | 無名前変更の対照、名前追加、公開性、型の編集を別々に扱える。#25872 は構造体の既定値だけ変えた場合に古い実行結果が出た報告であり、0.16.0 の特定関数がその事例を直した証拠としては扱わない |

0.16.0 の公式配布アーカイブは SHA-256 `43186959edc87d5c7a1be7b7d2a25efffd22ce5807c7af99067f86f99641bfdf`。読む箇所を上表で固定した。 [開発者の解説](https://mlugg.co.uk/posts/incremental-compilation-internals/) · [公式配布索引](https://ziglang.org/download/index.json) · [ソースと増分テスト](https://codeberg.org/ziglang/zig/src/commit/24fdd5b7a4c1c8b5deb5b56756b9dbc8e08c86a8/test/incremental/add_decl_namespaced) · [既定値の問題報告](https://github.com/ziglang/zig/issues/25872)
