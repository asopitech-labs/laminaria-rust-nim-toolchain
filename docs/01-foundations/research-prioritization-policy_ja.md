# 研究Issueの優先順位・最小仮説検証ポリシー

## 目的

LAMINARIAの目的は、LAMINARIAそのものを、実プロジェクト（alopexDB全体）を速く、生成・保持するファイルのディスク容量を最小にしてビルドできるツールチェーンに仕上げることである。各Issueは、依存解決からリンクまでを一つの共有グラフとして扱い、実プロジェクトのビルド全体の時間とディスクを縮める決定を実現または確認する単位である。計測は結果を確かめる手段であり、作業の目的ではない。実装は一部から始めてよいが、合格条件は系全体の目的に結びつける。

2026-12-29の方針で改めた。以前は各Issueを、完成品を納品するものではなく「プロジェクト全体のarchitectureを決めるために、反証可能な研究仮説を最小の実験で判定する単位」としていた。それ以前の実験と判定は、当時の対象についての記録として残す。小さな対象での支持・棄却・再定式化は、全体設計についての判定ではない。

Issueのcloseは、その領域の実装が完成したことを意味しない。仮説を支持、棄却、または未解決として次へ送るための証拠と判断が揃ったことを意味する。

## 全Issueに優先する判断基準

次の作業は、依存で止まっていない限り番号の小さいopen Issueから選ぶ。選んだIssueの中では、[エンティティモデル](../02-research-areas/compiler/laminaria-entity-model_ja.md)の共有グラフの決定のうち、まだ実プロジェクトのビルドで実現されていないものを、次の基準で評価する。

1. **代替不可能性**: Cargo、Nimble、C、C++の異種依存を一つのgraphとして解くことなど、既存compiler、build system、scheduler、CAS、remote execution、OS機構を並べるだけでは答えられないLAMINARIA固有の問いか。
2. **反証力**: 失敗した場合に、LAMINARIAの依存graph、解決algorithm、IR、意味保持、変換、native target生成またはself-hostingの仮説を棄却・変更できるか。
3. **architecture識別力**: 複数のcandidate architectureから一つを選ぶ証拠になるか。単に「実装できた」だけでは研究上の優先度は低い。
4. **系全体への効果**: 共有グラフの決定（依存クローズ全体での`InstantiationKey`の一意性、LLVMへ渡す内容と単位、増分再利用と無効化の範囲、保持する生成物、A12リンクへの単一収束）によって、alopexDBビルド全体の時間と生成・保持ディスクがどう縮むかを示せるか。2026-12-29の方針で、以前の「最小性」（判断に必要な最小のsource subset、workload、target、node数、failure case）をこの基準に改めた。
5. **波及性**: 後続の複数Issueの前提を決めるか。
6. **工学コスト**: 上記が同等なら、短く、可逆で、既存資産を再利用できる実験を先にする。

## プロジェクト全体最適の拘束条件

最適化の単位は、要求されたartifactと、それを生成・検証・発展させるproject progressionである。
個別component、pass、cache、scheduler、resolver、test harness、measurement subsystemを
それ自体で目的にしない。

局所的に改善した結果を採用する前に、次の全体decision boundaryで評価する。

1. **Parent outcome**: その変更が進めるproject outcomeとactive milestoneを特定する。
2. **End-to-end effect**: 編集したcomponentだけでなく、requested artifactのcorrectness、
   completion latency、peak／retained resource、output quality、reproducibility、operabilityへの
   影響を測定または説明する。
3. **Displaced cost**: upstream、downstream、または別research laneへ移されたwork、memory、I/O、
   complexity、failure risk、maintenanceを含める。
4. **Opportunity cost**: 遅延する高leverageな実験と、証拠なしに狭める将来architecture／targetの
   選択肢を記録する。
5. **Trade-off position**: 同じboundaryでalternativeを比較し、採用するtrade-offを明示する。
   correctness、time、memory、artifact quality、maintainabilityの比較不能な影響を、projectが
   utility functionを明示していない状態で一つのscalarへ潰さない。

局所metricの改善は観測であってproject上の結論ではない。全体outcomeを改善する、境界外に
中立である、またはcostを記録したproject-level trade-offを成立させる場合に採用できる。
costを別の場所へ移しただけの場合や、解消する不確実性より多くのproject effortを消費する場合は、
棄却または再定式化する。

Measurementにも同じ規則を適用する。計測精度は、現在生きているarchitecture候補を識別するか、
active hypothesisを反証できる地点まで高めればよい。measurement infrastructure、benchmark coverage、
telemetry detailにはimplementation、runtime、storage、analysis、maintenance costがある。判断に不要な
精緻化は、evidence system自体の局所最適化として扱う。

## 実プロジェクトのビルド全体で評価する

評価は、alopexDBの依存解決からbuild script、意味解析、単相化、LLVMへの受け渡しとLLVM、リンク、保持される生成物までのビルド全体について、cleanと増分の時間、および生成・保持される全ファイルのディスク容量が系としてどれだけ縮んだかで行う。時間とディスクは両方を並べて見る。Cargo・rustc・LLVM・Nimを部品ごとに比べたり、工程ごとのボトルネックを一つずつ解消したりすることを、進め方や合格条件にしない。各作業・checkpointは[ゴール駆動の作業指示ポリシー](goal-driven-work-instruction-policy_ja.md)に定めるフェーズ別の条件で判定し、小さな変更のたびにalopexDB全体を再ビルドしない。

既存経路の参照には、alopexDBの既存のビルドログと過去の計測（[#59](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/59)など）を使う。効率・速さの検証の節目に追加で確かめるときは、同じsource revision、manifest／lock設定、target、feature集合、適格environmentで、要求された成果物と同じ成果物を作ったことを先に確かめる。既存経路の数字は全体の内訳を読むための参照であり、「`cargo build`に勝つか」を合格条件にしない。LAMINARIA内部のcandidate同士の比較や局所的な高速化だけを、系全体の改善の証拠にもしない。

2026-12-29の方針で改めた。2026-10-02の`0049b62`で導入した節「現行Rust pipelineを現実のbaselineにする」は、Rust buildの改善を主張するすべての実験に、同条件の現行Cargo + rustc pipelineとの比較を求めていた。制御したeditでは、edit後のcleanな`cargo build`と通常のincrementalな`cargo build`の両方を記録し、artifact・test behaviorの同値性を確認してから、end-to-endのwall time、CPU time、peak／retained memory、disk／I/O、実行・再計算したwork、運用上の前提を比較した。これはLAMINARIA内部の比較だけを優位の証拠にしないための規則だった。当時の判定は当時の記録として保持する。

## 優先度

### P0 — LAMINARIA固有仮説

- Cargo/Nimble/C/C++から得るversion、feature、target、source、header制約をsource semantics、language/intermediate IR、ABI、symbol、toolchain、linkと需要駆動で協調解決し、全依存義務をdischarge／externalize／rejectできるか。
- 候補の直積を生成せず、正しいclosureを高速・省メモリ・増分的に求め、その選択／拒否理由を説明できるか。
- 解決済みclosureから、一般的なOSが直接起動できるnative executableを生成できるか。
- Rust/Nimのsource semanticsを、既存のRust MIR／LLVM IRなどの表現も使って共有グラフ上で管理し、依存クローズ全体で各`InstantiationKey`を一度だけ所有できるか。
- 言語境界を越えてsemantic factsを保持・合成し、合法な変換と拒否を説明できるか。
- semantic factsに基づいて、何をどの単位でLLVMへ渡し、どこまで増分再利用し、何をディスクに保持するかを、共有グラフ全体で一緒に決められるか。
- composed/selected IRをLLVMへ渡してコード生成と最適化を行い、A12（リンク）だけに収束させて実行可能artifactを生成できるか。
- 同じowned pathをRust-only、Nim-only、mixed、最終的にはLAMINARIA自身へ拡張できるか。

P0のLLVMへの受け渡しに関する項目は2026-12-29の方針で改めた。コード生成と最適化にはLLVMを使い続ける。以前の項目は「既存compiler IRを入口にせずLAMINARIA-owned representationを導けるか」「既存のtranslation-unit、LLVM module、generic Action境界とは異なる分割／融合を示せるか」「composed/selected IRをLAMINARIA-owned target loweringへ渡し、実行可能artifactを生成できるか」であった。その過去の研究と証拠は限定された実験として保持する。

### P1 — P0を判定するためのenabler

identity、最小計測、planner/runtime接続、diagnostic、runtime/ABI contractなど、P0実験の正当性を保つために必要な範囲。enabler単独の網羅性やproduction化を目的にしない。

### P2 — 代替可能な工学・baseline

汎用thread pool、一般的なCPU/RAM admission、CAS、atomic publication、remote transport、CLI polish、全OS対応、既存toolchain matrixなど。技術的feasibilityはprior artで確認できるため、P0/P1実験が要求する最小範囲だけ実装する。独立して完成品を目指さない。

## Issueの判定契約

各Issueの作業は、現段階では次の5項目を必須契約とする。

1. **共有グラフの決定**: 実現または確認する共有グラフの決定と、それがalopexDBビルド全体の時間・生成・保持ディスクのどこをどう縮めるはずかを一文で書く。
2. **フェーズと検証**: [ゴール駆動の作業指示ポリシー](goal-driven-work-instruction-policy_ja.md)の三つのフェーズのうち、どのフェーズかを定める。方式・論理の検証では、既存ログ・計測・グラフ解析・机上見積もりに加え、TLA+・Alloyなどのモデル化言語によるモデル検査をはじめ、事前に検証できる手段を何でも使う。
3. **観測**: そのフェーズの合格条件に直接必要な証拠だけ。汎用telemetryの完成を要求しない。
4. **停止条件**: 全体目的とのつながりを保ったまま、そのフェーズの合格条件について、採用、棄却、再定式化、保留のいずれかを決定できた時点。
5. **非ゴール**: 全機能、全target、全OS、全failure、production運用。研究段階ではLinuxだけで進め、macOS・Windows対応をブロッカーにしない。

正しさの欠陥や、ビルドが通らない不具合の修正は、部分だけの正しさの確認で合格としてよい。ただし全体最適の成果とは呼ばず、設計を進めた判定とは分けて扱う。小さな入力は、共有グラフの一つの決定を確かめる反例としてだけ使う。

2026-12-29の方針で改めた。以前の「Issueの最小判定契約」は、最小仮説、最小のpositive case（必要なら一つのcounterexample）による最小実験、観測、停止条件、非ゴールを必須としていた。既存Issueに記録されたその契約と判定は残すが、次の作業は上記の契約で読み替える。

既存Issue本文の長いAcceptance criteria、extension、将来要件は研究backlog／候補証拠として保持するが、現段階で全項目を一括達成するclose条件とは解釈しない。次の作業に採用する項目は、着手前にこの判定契約へ明示する。

## レビュー規則

レビュー指摘が現在の実験を止めるのは、次のいずれかの場合だけである。

- 証拠が仮説を実際には判定していない。
- correctness、identity、provenance、比較条件の欠陥により結論が変わり得る。
- 既存compilerへのhidden fallbackなど、研究責務を破っている。
- negative caseがなく、成功がvacuousである。
- 報告された局所改善がproject内の別領域へ重大なcostまたはriskを移しているのに、end-to-endの
  trade-offが評価されていない。

汎用性、完全性、拡張性、性能調整、API polish、追加platform対応は、現在の仮説判定に必要でなければblockerにしない。後続候補として記録し、同じIssueへ無断で追加しない。

## プロジェクト全体の現在の優先順

具体的な現在地、当面の終了条件、後続フェーズは [LAMINARIA 全体進行と当面の研究ゴール](../near-term-research-program_ja.md) をcanonical roadmapとする。このポリシーは選び方を定め、roadmapは現在どの判断を選んだかを定める。

1. Cargo/Nimble/C/C++のpackage制約、source semantics、language/intermediate IR、artifact、toolchain、ABI、symbol、link関係を一つの型付きgraphで協調解決し、依存義務のdischarge状態を表す。
2. 要求native executableから必要closureだけを展開し、整合する一例とcompile前に拒否する一例を示す。
3. 解決済みclosureをproduction planner/runtimeで実行し、通常実行できるnative binaryを生成・起動する。
4. 共有グラフで所有する単相化インスタンスをLLVMへ渡し、増分再利用と保持する生成物を一緒に決めて、alopexDB全体のビルド時間と生成・保持ディスクが系として縮むことを、効率・速さの検証の節目に確かめる。
5. そのgraphを壊す反例に必要な範囲でsemantic IR、融合／分割、identity、persistence、heterogeneous placementを追加する。
6. 有効だった範囲をLAMINARIA自身の推移的dependency closureとself-hostingへ拡張する。

WebAssemblyは任意targetとして後続比較できるが、この優先順のgoalまたは必須gateではない。

上記は共有グラフの決定どうしの関係を示す。実際に次に取り組む作業は、依存で止まっていない限り番号の小さいIssueを優先し、そのIssueの中で、まだ実プロジェクトのビルドに実現されていない共有グラフの決定を進める。新しい証拠でarchitecture上の不確実性が変われば、上記の内容を更新する。

2026-12-29の方針で改めた。以前は4を「eager baselineと需要駆動candidateを、wall-clock、peak memory、探索state、再計算量で比較する」とし、「この順序はIssue番号順でも、未完了チェックボックス数順でもない」と定めていた。
