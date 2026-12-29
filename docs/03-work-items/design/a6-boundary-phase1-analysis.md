# A6 境界の方式・論理検証（Phase 1）：公開インターフェースの取得元と BodyOnly 再リンクの障壁

- 日付：2026-12-29（JST）
- 基準：main `749eef4`
- フェーズ：方式・論理の検証のみ。製品コードは変更していない。alopexDB 全体のビルド・速度・ディスク計測は行っていない。
- 実験環境：hayabusa-dbook の `laminaria-bootstrap:latest`（stable `rustc 1.98.1 (48a229cea 2026-09-01)`、Linux x86_64）。入力は `/tmp` に置いた 2〜3 クレートの極小例（`up` ← `down` ← `app`）だけで、共有グラフの決定（A6 の境界、A12 の再リンク）が成り立つかを見る反例として使った。実プロジェクト全体が速く・小さくなった証拠ではない。
- 位置づけ：本書は [alopexDB 全体の LLVM 受け渡し設計と実装計画](alopexdb-owned-pipeline-blockers-and-plan.md) の設計判断 4（本体のみ編集時の下流 A6 スキップと A12 再リンク）について、方式を観測で決めるための記録である。

## 1. なぜこの検証をしたか

`syn` の構文木で A6 の公開インターフェースを投影する実装（`crates/laminaria-run/src/llvm_handoff/projection.rs`）を、`5d87358` → `f870296` → `749eef4` と 3 回続けて直した。それでも、マクロ展開・`cfg`・無名定数やクロージャの番号・`--extern` のリンク依存を構文木の経験則で追う限り、古い結果を返す誤り（健全性の破れ）と、本体だけの編集で下流まで再実行してしまう後退（`BodyOnly` の効果の喪失）が交互に出た。構文木は、マクロ展開・`cfg` 評価・型検査の前の姿しか見ていない。そこで、展開後の姿を rustc 自身から取れるか、そして下流を再コンパイルせずに上流の生成物だけ差し替えて A12 で再リンクできるかを、小さい実験で確かめた。

## 2. 過去資産とのつながり（再発見ではない）

| 資産 | すでに分かっていたこと | 今回の観測との関係 |
|---|---|---|
| [#6](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/6) コメント | `alopex-core::RowKeyRange::new` の本体だけを変えると `alopex-core` と下流 `alopex-sql` が再コンパイルされ 5.03 秒。原因は、SVH（`crate_hash`）が全アイテムの HIR を 1 個のハッシュに潰していること。提案は公開 API 面のハッシュと本体ハッシュの分離。 | SVH が本体だけの編集で変わることは既知。今回はさらに、その SVH を **rustc がリンク時にも照合し、下流の再リンクを E0460 で拒む** ことを実測した（§3.3）。 |
| [#52](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/52)・[#14](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/14) | 39 rlib で重複コピー 3,304 個。ジェネリック関数の MIR は `.rmeta` 経由でクレート境界を越えて伝播している（`alopex_core` の `.rmeta` の 30.1% が `mir`）。 | ジェネリック本体が下流のオブジェクトに実体化されることを、極小例のシンボルで再確認した（§3.4）。だからジェネリック本体は公開インターフェースの一部である。 |
| [#54](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/54) | `alopex_sql` の `.rmeta` 12.18 MB の 38.2% がゼロバイト（`DefIndex` 全域の固定幅テーブル）。 | `.rmeta` は下流が読むための配布形式であり、本体ハッシュ・SVH・ソースファイル情報も含む。A6 の判定に使うなら、そこから公開部分だけを取り出す必要がある（§3.1）。 |
| [#59](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/59) | クリティカルパスと pipelining。 | 下流 A6 を本体編集で起こさないことは、直列連鎖の下流側の再実行を減らす方向に効く。 |
| [#71](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/71)・[#74](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/74)・[#83](https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/83) | A6 は公開署名・型レイアウト・`#[inline]`/ジェネリック MIR と非インライン本体を分けて持つ。A12 が唯一の収束点。 | 今回の結果は、この分離を **rustc の解析後の情報から作る** ことと、A12 を **rustc のクレート照合を通さずに行う** ことを要求する。 |
| `origin/codex/issue67-real-artifact-comparison` の `experiments/rustc-driver-poc` | #68 のために、nightly の `rustc_driver::run_compiler` と `Callbacks::after_analysis` で `TyCtxt` に入り、`mir_borrowck`・`optimized_mir`・実際の `Ty` を読めることを確かめた資産。目的は独自機械語生成の前段だった。 | 独自機械語生成は本線にしない（オーナー方針）。ただし「解析後の `TyCtxt` に入れる」技術は、A6 の公開インターフェースと A7 の単相化インスタンスを取り出す手段として再利用できる。 |

## 3. 観測事実

### 3.1 `.rmeta` は本体だけの編集でも変わる

同じソースパス `src/up.rs` で、`-C metadata=fixedmeta -C extra-filename=-x` を固定して `up` を作った。`up` は非インライン関数 `plain`、`#[inline]` 関数 `inl`、ジェネリック関数 `gen`、クロージャ、定数を持つ。

| 変更 | `.rmeta` の SHA-256 先頭 | サイズ | v1 と異なるバイト数 |
|---|---|---|---|
| v1 基準 | `313c69c9709d082e` | 3532 | — |
| v1 を同じ内容で再コンパイル | `313c69c9709d082e` | 3532 | 0（決定的） |
| v2 `plain` の本体だけ（`x + 1` → `x + 100`） | `99677d9678a20108` | 3532 | 68 |
| v3 `inl` の本体だけ | `877fa6fa14462a1c` | 3532 | 67 |
| v4 `gen` の本体だけ（`{ x }` → `{ let y = x; y }`） | `4dfc1a694c5b90b0` | 3554 | 1691 |

v2 の差分は、項目ごとのハッシュと見られる領域（オフセット 1061〜1972）と、ソースファイルのハッシュ領域（3092〜3107）、そして `CrateHeader` の SVH（トリプル `x86_64-unknown-linux-gnu` の直後、3191〜3206）に出た。つまり **`.rmeta` のバイト列やファイル全体のハッシュを比べるだけでは、本体だけの編集と公開インターフェースの変更を区別できない**。

ソースのファイル名を版ごとに変えた最初の試行では、下流オブジェクトの `.rodata.str1.1` に上流のファイル名（`src/up_v1.rs` と `src/up_v2.rs`）が入り、差分に見えた。これは実験の作り方による差なので、同じパスで測り直した結果だけを上に載せた。

### 3.2 シンボル名は本体だけの編集で変わらない

v0 マングリングの関数シンボルは、v1〜v4 のすべてで同じだった。

```
_RNvCsd5C0ztakvkm_2up5plain
_RNvCsd5C0ztakvkm_2up13takes_closure
```

クレートの識別部分 `Csd5C0ztakvkm` とオブジェクト名の `up.987939a092658b8c` も変わらない。rustc ソース（`.reference/rust`、`55c4dfe`）では、`stable_crate_id` はクレート名と `-C metadata` から作られ、SVH は入らない（`rustc_middle/src/ty/context.rs`）。SVH は `crate_hash` が全 owner の HIR（本体を含む）から作る（`rustc_middle/src/hir/map.rs:1165`）。**「SVH が変わるとシンボル名が変わって下流の参照が壊れる」という懸念は、v0 マングリングでは当たらない。**

クロージャのシンボル `_RNCNvCsd5C0ztakvkm_2up3clo0B3_` は、本体だけの編集でも、前に別の関数を足しても変わらなかった。同じ関数の中でクロージャの順序を入れ替えても、`_RNCNv…1h0B3_` と `_RNCNv…1hs_0B3_` の組は同じだった。一方、無名定数のローカルシンボル `.Lanon.<hash>.<n>` は、前に項目を足すと `.Lanon.7109d191…` から `.Lanon.4d313e12…` に変わった。これは上流オブジェクト内のローカルシンボルであり、下流からの参照が壊れるかは今回確かめていない。

### 3.3 下流を再コンパイルせず上流だけ差し替えると、rustc はリンクを拒む

`down` を v1 の `up` に対して作り、その `libdown.rlib` を残したまま、`app` を v2〜v4 の `up` と一緒に rustc でリンクした。

| 上流 | rustc でリンク | 結果 |
|---|---|---|
| v1 | 成功 | `2 3 1` |
| v2（非インライン本体だけ） | 失敗 | `error[E0460]: found possibly newer version of crate up which down depends on` |
| v3（`#[inline]` 本体） | 失敗 | E0460 |
| v4（ジェネリック本体） | 失敗 | E0460 |

E0460 は、下流のメタデータに記録された依存先の SVH と、見つかった上流の SVH が一致しないときに出る（`rustc_metadata/src/creader.rs` の依存解決、診断は `rustc_metadata/src/diagnostics.rs:364`）。**本体だけの編集でも SVH は変わるので、最終リンクを rustc に任せると、BodyOnly の再リンクは必ず止まる。** 障壁はシンボル名ではなく、rustc のクレート照合である。

### 3.4 リンカーを直接呼べば再リンクでき、ただし下流に複製された本体は古いまま残る

rustc のリンク手順（`--print link-args`）から、`app` のオブジェクト、`down` の rlib、`up` の rlib、標準ライブラリを取り出した。std を使う実行ファイルでは、rustc がリンク時に作るアロケータ用オブジェクトが手元に残らず、代わりのスタブでは解決できなかった。そのため同じ構成を `#![no_std]` の極小例で行い、`rust_eh_personality` のスタブだけを足して `cc -fuse-ld=lld` で直接リンクした。

| 組み合わせ | 直接リンク | 出力（`call_plain call_inl call_gen`） | 判定 |
|---|---|---|---|
| `down`(v1) + `up` v1 | 成功 | `2 3 1` | 基準 |
| `down`(v1) + `up` v2（非インライン本体） | 成功 | `A 3 1`（100 以上を `A` と表示） | 下流を作り直した場合（`A 3 1`）と一致。**BodyOnly の再リンクは正しい** |
| `down`(v1) + `up` v3（`#[inline]` 本体） | 成功 | `2 3 1` | 下流を作り直すと `2 B 1`。**古い複製が残り、誤り** |
| `down`(v1) + `up` v4（ジェネリック本体、意味は同じ） | 成功 | `2 3 1` | 意味が同じなので出力では判定できない |

ジェネリック本体の意味を変える例（`gen` が `1` を返す版から `7` を返す版へ）では、次のとおりだった。

| 組み合わせ | 出力（`call_plain call_gen`） |
|---|---|
| `down`(旧) + `up` 旧 | `2 1` |
| `down`(旧) + `up` 新 | `2 1`（古いまま） |
| `down`(新) + `up` 新 | `2 7` |

下流オブジェクトの定義シンボルに、ジェネリックの実体 `_RINvCsd5C0ztakvkm_2up3genlECseaQea83Cexr_4down` と `#[inline]` の複製 `_RNvCsd5C0ztakvkm_2up3inlCseaQea83Cexr_4down` があり、下流は上流の `plain` を未定義参照 `_RNvCsd5C0ztakvkm_2up5plain` として呼んでいた。非インライン本体の編集（v2）では、下流オブジェクトはバイト単位で同一だった（下流の `.rmeta` は、記録している上流 SVH のために変わった）。`#[inline]` 本体の編集（v3）では、下流の複製セクションと `.llvmbc` が変わった。

結論：**BodyOnly として下流を再実行せず再リンクだけでよいのは、その本体が下流のオブジェクトに複製されない場合だけである。`#[inline]` とジェネリックの本体は下流に複製されるので、公開インターフェース側に入れる。** これは #71 の A6 の定義（公開署名・型レイアウト・`#[inline]`/ジェネリック MIR を公開側に置く）と一致する。

### 3.5 stable で取れる出力の範囲

- `--emit=metadata`：展開・型検査後の情報を含むが、本体ハッシュ・SVH・ソースファイル情報も混ざり、stable には復号する公開手段がない。
- `--emit=dep-info`：読んだファイルの一覧だけで、インターフェースの中身は出ない。
- `--print link-args`：リンク手順は取れる。A12 を直接リンクにするための入力になる。
- `-Z` は stable では拒否される（`the option Z is only accepted on the nightly compiler`）。現行の `cargo.rs` は `RUSTC_BOOTSTRAP` を設定して `-Zshare-generics=no` などを渡しており、`RUSTC_BOOTSTRAP=1` なら stable でも通ることを確かめた。
- nightly ツールチェーンは、コンテナにもホストにも入っていない（`rustup toolchain list` は stable のみ）。したがって nightly `rustc_driver` での取り出しは、今回は実行していない。

## 4. 候補方式の比較

| 観点 | 候補 1：stable rustc の出力（`syn` 投影、`.rmeta` の正規化比較） | 候補 2：nightly `rustc_driver`（`after_analysis` で `TyCtxt` を読む） | 候補 3：`RUSTC_WRAPPER` ＋ `rustc_driver`／`CodegenBackend` ラッパーの併用 |
|---|---|---|---|
| A6 の真の公開インターフェース | `syn` は展開前しか見えない。マクロ・`cfg`・`impl Trait` の実体・定数評価値を構文木で再現する限り、いたちごっこが続く。`.rmeta` は情報を持つが、本体ハッシュと SVH が混ざり、stable では復号できない。構造的に、展開後の姿を漏れなく取り出す手段がない。 | 展開・`cfg` 評価・型検査の後の HIR/MIR、型レイアウト、評価済み定数、`DefId` を直接読める。項目単位のハッシュ（rustc 自身の項目ハッシュなど）を公開側と本体側に分けて取れる見込み。nightly の内部 API に固定される。 | 候補 2 と同じ取得手段を、Cargo が起動する rustc 呼び出しに差し込んで使う。 |
| BodyOnly の効果 | 判定が保守的になると下流スキップが消える（前回レビューの後退）。 | 公開側ダイジェストが変わらなければ下流 A6 を 0 件にできる。 | 同じ。 |
| A7 重複排除との統合 | `-Zshare-generics=no` のため、Cargo 経路では重複が残る（前回レビュー）。 | 単相化インスタンスの集合を rustc 内部から読めるので、`InstantiationKey` の単一所有者決定と直結できる。 | `CodegenBackend` ラッパーで、所有しないインスタンスの LLVM IR 生成を省く計画の Tier 2 に当たる。 |
| build script・proc macro | 現行の Cargo 経路は build script か proc macro を持つ依存を拒否する。 | build script と proc macro は Cargo が実行し、その結果（生成ソース、展開結果）を rustc が読んだ後の姿を driver が見る。実行そのものは Cargo の境界を LAMINARIA が持つ必要がある。 | `RUSTC_WRAPPER` なら Cargo が build script・proc macro を実行する流れにそのまま入れる。 |
| ディスク | `.rmeta` のゼロバイト（#54）はそのまま残る。 | 公開側ダイジェストと必要な MIR だけを CAS に持てば、判定用に `.rmeta` 全体を複製しなくてよい。 | 同じ。 |
| A12 再リンク | どの候補でも、最終リンクを rustc に任せると E0460 で止まる。A12 はリンカーを直接呼ぶ必要がある。 | 同じ。 | 同じ。 |

一つの系として見ると、#6 の 5.03 秒（本体編集で下流まで再コンパイル）、#52 の 3,304 重複、`alopex-cli` の build script 45 件・proc macro 25 件、`alopex-sql` の Nim パーサー、#54/#62 のディスクは、別々の工程の問題ではなく、**「rustc が解析した後の情報を誰が持ち、どの単位で LLVM に渡し、どこで収束させるか」** という同じ境界の問題である。候補 1 はこの境界の情報を展開前の構文木から推定するので、健全性と BodyOnly のどちらかを崩しやすい。候補 2・3 は境界の情報を rustc 自身の解析結果から取り、A7 の単一所有と A12 の直接リンクを同じグラフ上で決められる。

## 5. 推奨方式

**候補 3 の形（Cargo の起動する rustc に `RUSTC_WRAPPER` で入り、nightly の `rustc_driver` で解析後の情報を取る）を本命とし、A12 はリンカーの直接呼び出しにする。** 根拠は次のとおり。

1. 展開後の公開インターフェースは、構文木からは構造的に取れない（§1、前回までの 3 回の修正）。
2. `.rmeta` は本体だけの編集でも変わるので、stable の出力をそのまま比べる方式では BodyOnly を判定できない（§3.1）。
3. シンボル名は本体だけの編集で変わらず、リンカーの直接呼び出しなら非インライン本体の編集後も正しい結果になる（§3.2、§3.4）。止めていたのは rustc の SVH 照合だけである（§3.3）。
4. `#[inline]` とジェネリックの本体は下流に複製されるので、公開側に含める必要がある（§3.4）。driver なら、その MIR を項目単位で読める。
5. `rustc-driver-poc` が、解析後の `TyCtxt` に入れる手順をすでに確かめている（§2）。
6. `RUSTC_WRAPPER` なら、Cargo が行う build script と proc macro の実行を迂回せずに済む。

残る条件：nightly への固定、`rustc_driver` の内部 API の版依存、Nim（N1〜N9）と外部ネイティブ（F1〜F6）の成果物を A12 で同じリンカー呼び出しに合流させること。LLVM は置き換えない。

## 6. 形式モデルへの反映

`formal/tla/compiler/LlvmHandoffBoundary.tla` は、`ifaceVer` と `bodyVer` を抽象的な版として持ち、リンク時のシンボル名や SVH の照合を持たない。今回の観測から、次の不変条件を足す必要がある。

1. **複製される本体は公開側に属する**：`#[inline]` またはジェネリックの本体が変わったら、それは `BodyOnly` ではなくインターフェース変更として下流を無効化する。モデル上は、`EditBodyOnlyCore` が非インライン・非ジェネリックの本体だけを対象にしていることを明示し、複製本体の変更を `EditInterfaceCore` 側に置く。
2. **シンボル ABI の不変性**：本体だけの編集では、下流が参照する上流シンボル名が変わらない。
3. **A12 は SVH 照合で BodyOnly の差し替えを拒まない**：A12 が rustc のクレート照合を通ると、本体だけの編集でも E0460 で止まる。A12 の動作をリンカーの直接呼び出しとして表し、SVH の不一致がリンクの失敗条件にならないことを不変条件にする。
4. **未使用依存のリンク非干渉**：下流が使っていない依存の変更が、A12 の入力選択や照合で下流の再リンクを妨げないこと。今回は実験していないので、モデルで先に置く候補にとどめる。

## 7. 次の Phase 2（実装の検証）の具体ステップ

1. §6 の不変条件を TLA+ モデルに加え、TLC と、各不変条件に対応する変異で検出を確かめる。ビルドは回さない。
2. nightly ツールチェーン（`rustc_driver` と `rustc_private` を含む）を検証用に用意し、`rustc-driver-poc` の `after_analysis` を土台に、項目単位の公開側ダイジェスト（署名・レイアウト・`#[inline]`/ジェネリック MIR・展開後の `#[macro_export]`・`impl Trait` の実体・評価済み定数）と本体側ダイジェストを出す試作を作る。
3. これまでの独立レビューで見つかった反例（`include_str!`、マクロ内の `mod`、`option_env!`、型マクロに隠れた `impl Trait`、`cfg` の raw 文字列、クロージャ番号、本体で初めて使う依存のリンク漏れ）と、今回の v2〜v4 を、試作の判定に当てる。合格条件は、誤った再利用が 0 件で、非インライン本体だけの編集では下流 A6 の再実行が 0 件であること。
4. A12 を、rustc を経由しないリンカー直接呼び出しにする小さな実装を作り、古い下流 rlib と新しい上流 rlib の組み合わせで、非インライン本体の編集は結果が一致し、`#[inline]`／ジェネリック本体の編集は下流が再実行されることを確かめる。std を使う実行ファイルでは、rustc がリンク時に作るアロケータ用オブジェクトを保持するか再現する必要がある。
5. 3 と 4 が通ったあとで、build script・proc macro を含む Cargo 経路への接続を実装の検証に入れる。alopexDB 全体のビルドと時間・ディスクの計測は、実装の検証が固まってから、効率・速さの検証として少数回だけ行う。

## 8. 言える範囲

- 実験は stable `rustc 1.98.1`、Linux x86_64、コンテナ内、極小例での観測である。
- 直接リンクの正しさは `#![no_std]` の極小例で確かめた。std を使う実行ファイルでの直接リンクは、アロケータ用オブジェクトが残らなかったため確かめていない。
- nightly `rustc_driver` で公開側ダイジェストを実際に取り出せることは、今回は実行して確かめていない。既存の `rustc-driver-poc` が解析後の `TyCtxt` を読めることを根拠にした見込みである。
