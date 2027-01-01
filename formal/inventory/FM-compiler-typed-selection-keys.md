# 型付き宣言と成果物の再利用キー

Step 2.9c の選択済み宣言、A7 具体化、A6 要求の照合と A12 保持枠を検査する。対象は `ra_frontend/typed/lowering.rs`、`ra_frontend/typed/incremental.rs` と `llvm_handoff/items/artifact.rs`。

同じキーの項目は同じ本体を選び、編集と成果物の要求を任意の順で行っても直前の出力が冷間と一致する。別閉包の同名成果物も保持される。キーの射影と操作順の両方を扱うため TLC を使う。部分特殊化、具象引数、閉包の差を有限集合に縮約している。

- モデル [TypedSelectionKeys.tla](../tla/compiler/TypedSelectionKeys.tla)
- 設定 [TypedSelectionKeys.cfg](../scenarios/TypedSelectionKeys.cfg)
- 実行記録 [FM-compiler-typed-selection-keys_20270101.md](../evidence/FM-compiler-typed-selection-keys_20270101.md)

状態は active。選択、具体化、要求、保持枠のキーを変更した場合は対応する変異とともに再実行する。型付き増分経路を置き換えたときに後継モデルへ移す。
