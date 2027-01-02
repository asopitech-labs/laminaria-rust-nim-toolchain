# 末端編集2例の object 過剰予測

`c826ba5` の公開 `predict_impact` を、編集前の発行済み共有グラフと編集後のソースで実行した。予測への挿入理由を記録する診断だけを作業用コピーに追加した。編集後に別の空CASを使ってビルドし、同じ完全識別子の object バイト・A9入力・物理objectを共有する項目集合を照合した。両ケースで増分と独立冷間の出力は一致した。

1行は公開採点で使う項目別object識別子。表では名前の共通接頭辞 `entry::` を省いた。同じ物理objectを共有する複数の行がある。旧同居は同じLLVM作業単位への配置、バイト共有はCASで同じバイト列を指していることを示す。

| 記号 | objectのSHA-256 |
| --- | --- |
| O1 | `27906fc04b98cb4dc2c916922850fdc6b1fbb07935026f31850ff1008b4faac9` |
| O2 | `4e22e46cfeed87a902d34bded45d3c1e46931337de3ad30530a1006f8ef32503` |
| O3 | `ff0b0cb6fc05d69dd6c881e26b3fe5db61241609b1dc9093399be97fac15e05a` |

経路の矢印は依存元から依存先へ向く。共有生成候補は編集した起点の旧到達集合を共有生成候補と交差した結果で、本文コピーを測った記録ではない。旧参照は前回のネイティブ呼び出し、旧同居は候補を含む作業単位の構成員への展開を示す。

## `shared-region/terminal-edge/255`

`shared255` が直接行っていた `putchar(65)` を、同じ作用・戻り値の `shared254()` に置き換えた。旧予測は新しい呼び出しを結果需要の起点にし、共有生成候補 `shared255` への旧参照から `shared127` の作業単位へ広がった。旧同居は71件、`shared127` 自体を含む作業単位は72件。実際に変わったobjectは0件。

| 識別子 | 旧予測の根拠 | 実際のobjectバイト | A9入力 | 物理バイト共有の構成員 |
| --- | --- | --- | --- | --- |
| `shared3` | 旧同居 `shared3 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared6` | 旧同居 `shared6 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared7` | 旧同居 `shared7 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared12` | 旧同居 `shared12 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared13` | 旧同居 `shared13 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared14` | 旧同居 `shared14 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared15` | 旧同居 `shared15 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared24` | 旧同居 `shared24 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared25` | 旧同居 `shared25 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared26` | 旧同居 `shared26 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared27` | 旧同居 `shared27 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared28` | 旧同居 `shared28 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared29` | 旧同居 `shared29 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared30` | 旧同居 `shared30 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared31` | 旧同居 `shared31 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared48` | 旧同居 `shared48 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared49` | 旧同居 `shared49 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared50` | 旧同居 `shared50 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared51` | 旧同居 `shared51 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared52` | 旧同居 `shared52 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared53` | 旧同居 `shared53 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared54` | 旧同居 `shared54 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared55` | 旧同居 `shared55 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared56` | 旧同居 `shared56 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared57` | 旧同居 `shared57 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared58` | 旧同居 `shared58 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared59` | 旧同居 `shared59 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared60` | 旧同居 `shared60 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared61` | 旧同居 `shared61 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared62` | 旧同居 `shared62 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared63` | 旧同居 `shared63 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared96` | 旧同居 `shared96 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared97` | 旧同居 `shared97 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared98` | 旧同居 `shared98 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared99` | 旧同居 `shared99 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared100` | 旧同居 `shared100 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared101` | 旧同居 `shared101 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared102` | 旧同居 `shared102 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared103` | 旧同居 `shared103 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared104` | 旧同居 `shared104 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared105` | 旧同居 `shared105 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared106` | 旧同居 `shared106 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared107` | 旧同居 `shared107 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared108` | 旧同居 `shared108 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared109` | 旧同居 `shared109 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared110` | 旧同居 `shared110 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared111` | 旧同居 `shared111 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared112` | 旧同居 `shared112 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared113` | 旧同居 `shared113 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared114` | 旧同居 `shared114 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared115` | 旧同居 `shared115 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared116` | 旧同居 `shared116 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared117` | 旧同居 `shared117 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared118` | 旧同居 `shared118 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared119` | 旧同居 `shared119 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared120` | 旧同居 `shared120 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared121` | 旧同居 `shared121 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared122` | 旧同居 `shared122 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared123` | 旧同居 `shared123 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared124` | 旧同居 `shared124 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared125` | 旧同居 `shared125 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared126` | 旧同居 `shared126 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared127` | 旧参照 `shared127 → shared255` | O2 一致 | 一致 | 一致 |
| `shared192` | 旧同居 `shared192 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared193` | 旧同居 `shared193 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared194` | 旧同居 `shared194 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared195` | 旧同居 `shared195 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared196` | 旧同居 `shared196 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared197` | 旧同居 `shared197 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared198` | 旧同居 `shared198 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared199` | 旧同居 `shared199 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared200` | 旧同居 `shared200 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared254` | A9候補、結果需要 `shared255 → shared254` | O3 一致 | 一致 | 一致 |
| `shared255` | A9候補、共有生成候補 | O3 一致 | 変更 | 一致 |

## `shared-region/terminal-signature/255`

`shared255` に `i32` 引数を加え、唯一の呼び出し元 `shared127` が67を渡す。ネイティブ引数投影は定数を `shared255` の中に置く。旧予測は起点 `shared127`（旧辺 `shared127 → shared254` と `shared127 → shared255`）と `shared255` から共有生成候補を作り、旧参照 `shared63 → shared127` と旧同居まで広がった。実際にバイトが変わったのは `shared255` の1件。 `shared254` は以前共有していた同一バイトのobjectを引き続き使う。

| 識別子 | 旧予測の根拠 | 実際のobjectバイト | A9入力 | 物理バイト共有の構成員 |
| --- | --- | --- | --- | --- |
| `shared3` | 旧同居 `shared3 ↔ shared127`、旧同居 `shared3 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared6` | 旧同居 `shared6 ↔ shared127`、旧同居 `shared6 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared7` | 旧同居 `shared7 ↔ shared127`、旧同居 `shared7 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared12` | 旧同居 `shared12 ↔ shared127`、旧同居 `shared12 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared13` | 旧同居 `shared13 ↔ shared127`、旧同居 `shared13 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared14` | 旧同居 `shared14 ↔ shared127`、旧同居 `shared14 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared15` | 旧同居 `shared15 ↔ shared127`、旧同居 `shared15 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared24` | 旧同居 `shared24 ↔ shared127`、旧同居 `shared24 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared25` | 旧同居 `shared25 ↔ shared127`、旧同居 `shared25 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared26` | 旧同居 `shared26 ↔ shared127`、旧同居 `shared26 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared27` | 旧同居 `shared27 ↔ shared127`、旧同居 `shared27 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared28` | 旧同居 `shared28 ↔ shared127`、旧同居 `shared28 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared29` | 旧同居 `shared29 ↔ shared127`、旧同居 `shared29 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared30` | 旧同居 `shared30 ↔ shared127`、旧同居 `shared30 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared31` | 旧同居 `shared31 ↔ shared127`、旧同居 `shared31 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared48` | 旧同居 `shared48 ↔ shared127`、旧同居 `shared48 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared49` | 旧同居 `shared49 ↔ shared127`、旧同居 `shared49 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared50` | 旧同居 `shared50 ↔ shared127`、旧同居 `shared50 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared51` | 旧同居 `shared51 ↔ shared127`、旧同居 `shared51 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared52` | 旧同居 `shared52 ↔ shared127`、旧同居 `shared52 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared53` | 旧同居 `shared53 ↔ shared127`、旧同居 `shared53 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared54` | 旧同居 `shared54 ↔ shared127`、旧同居 `shared54 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared55` | 旧同居 `shared55 ↔ shared127`、旧同居 `shared55 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared56` | 旧同居 `shared56 ↔ shared127`、旧同居 `shared56 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared57` | 旧同居 `shared57 ↔ shared127`、旧同居 `shared57 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared58` | 旧同居 `shared58 ↔ shared127`、旧同居 `shared58 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared59` | 旧同居 `shared59 ↔ shared127`、旧同居 `shared59 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared60` | 旧同居 `shared60 ↔ shared127`、旧同居 `shared60 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared61` | 旧同居 `shared61 ↔ shared127`、旧同居 `shared61 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared62` | 旧同居 `shared62 ↔ shared127`、旧同居 `shared62 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared63` | 旧参照 `shared63 → shared127`、旧同居 `shared63 ↔ shared127` | O2 一致 | 一致 | 一致 |
| `shared96` | 旧同居 `shared96 ↔ shared127`、旧同居 `shared96 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared97` | 旧同居 `shared97 ↔ shared127`、旧同居 `shared97 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared98` | 旧同居 `shared98 ↔ shared127`、旧同居 `shared98 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared99` | 旧同居 `shared99 ↔ shared127`、旧同居 `shared99 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared100` | 旧同居 `shared100 ↔ shared127`、旧同居 `shared100 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared101` | 旧同居 `shared101 ↔ shared127`、旧同居 `shared101 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared102` | 旧同居 `shared102 ↔ shared127`、旧同居 `shared102 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared103` | 旧同居 `shared103 ↔ shared127`、旧同居 `shared103 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared104` | 旧同居 `shared104 ↔ shared127`、旧同居 `shared104 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared105` | 旧同居 `shared105 ↔ shared127`、旧同居 `shared105 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared106` | 旧同居 `shared106 ↔ shared127`、旧同居 `shared106 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared107` | 旧同居 `shared107 ↔ shared127`、旧同居 `shared107 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared108` | 旧同居 `shared108 ↔ shared127`、旧同居 `shared108 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared109` | 旧同居 `shared109 ↔ shared127`、旧同居 `shared109 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared110` | 旧同居 `shared110 ↔ shared127`、旧同居 `shared110 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared111` | 旧同居 `shared111 ↔ shared127`、旧同居 `shared111 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared112` | 旧同居 `shared112 ↔ shared127`、旧同居 `shared112 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared113` | 旧同居 `shared113 ↔ shared127`、旧同居 `shared113 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared114` | 旧同居 `shared114 ↔ shared127`、旧同居 `shared114 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared115` | 旧同居 `shared115 ↔ shared127`、旧同居 `shared115 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared116` | 旧同居 `shared116 ↔ shared127`、旧同居 `shared116 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared117` | 旧同居 `shared117 ↔ shared127`、旧同居 `shared117 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared118` | 旧同居 `shared118 ↔ shared127`、旧同居 `shared118 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared119` | 旧同居 `shared119 ↔ shared127`、旧同居 `shared119 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared120` | 旧同居 `shared120 ↔ shared127`、旧同居 `shared120 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared121` | 旧同居 `shared121 ↔ shared127`、旧同居 `shared121 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared122` | 旧同居 `shared122 ↔ shared127`、旧同居 `shared122 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared123` | 旧同居 `shared123 ↔ shared127`、旧同居 `shared123 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared124` | 旧同居 `shared124 ↔ shared127`、旧同居 `shared124 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared125` | 旧同居 `shared125 ↔ shared127`、旧同居 `shared125 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared126` | 旧同居 `shared126 ↔ shared127`、旧同居 `shared126 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared127` | A9候補、旧参照 `shared127 → shared254`、旧参照 `shared127 → shared255`、旧同居 `shared127 ↔ shared63`、共有生成候補 | O2 一致 | 変更 | 一致 |
| `shared192` | 旧同居 `shared192 ↔ shared127`、旧同居 `shared192 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared193` | 旧同居 `shared193 ↔ shared127`、旧同居 `shared193 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared194` | 旧同居 `shared194 ↔ shared127`、旧同居 `shared194 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared195` | 旧同居 `shared195 ↔ shared127`、旧同居 `shared195 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared196` | 旧同居 `shared196 ↔ shared127`、旧同居 `shared196 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared197` | 旧同居 `shared197 ↔ shared127`、旧同居 `shared197 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared198` | 旧同居 `shared198 ↔ shared127`、旧同居 `shared198 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared199` | 旧同居 `shared199 ↔ shared127`、旧同居 `shared199 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared200` | 旧同居 `shared200 ↔ shared127`、旧同居 `shared200 ↔ shared63` | O2 一致 | 一致 | 一致 |
| `shared254` | 共有生成候補 `shared127 → shared254` | O3 一致 | 一致 | 200 → 199 |
| `shared255` | A9候補、共有生成候補 | O3 → O1 | 変更 | 200 → 1 |

いずれも前回の本文コピー受領書の辺を根拠に追加された項目は0件だった。安定した旧配置のもとで、通常参照は参照先のABI・名前が変わるときに読む。本文の差は、本文を配置した作業単位と、実際にその本文を読んだ旧作業単位に伝える。
