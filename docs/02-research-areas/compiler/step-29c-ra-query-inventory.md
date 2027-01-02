# Step 2.9c rust-analyzer の tracked 問い合わせ照合台帳

固定リビジョン `28ea28964d5e8630bceedf6edb1bc86b325add4a`。Cargo.lock で Salsa に直接依存する RA 10 パッケージの配布ソースを照合。
tracked 宣言 126 件。infer・next_solver に同じ綴りがある候補は 32 件。

★ は対象ソースに同じ識別子がある候補。DB の委譲メソッド・型を介した呼び出し・同名の別関数もあるため、
★のない宣言も候補から除かない。これは定義の保守的な全目録で、型解決済みの実行時呼び出し頻度は表さない。
番号は配布ソースの関数名の行。「補助問い合わせ」の48宣言も設計文書では一件ずつ状態・キーと対応する。

| パッケージとファイル | 移行先 | tracked 関数・生成アクセサー（配布ソース行） |
| --- | --- | --- |
| `ra_ap_base_db/src/editioned_file_id.rs` | 構文・モジュール・展開の補助問い合わせ | `parse`:23、`parse_errors`:32 |
| `ra_ap_base_db/src/lib.rs` | 構文・モジュール・展開の補助問い合わせ | `source_root_crates`:370 |
| `ra_ap_hir-analysis/src/drop.rs` | 評価・配置・型の補助問い合わせ | `destructor`:22★ |
| `ra_ap_hir-analysis/src/dyn_compatibility.rs` | 評価・配置・型の補助問い合わせ | `dyn_compatibility_violations`:130、`generics_require_sized_self`:331★ |
| `ra_ap_hir-analysis/src/layout.rs` | 評価・配置・型の補助問い合わせ | `layout_of_ty_query`:76 |
| `ra_ap_hir-analysis/src/layout/adt.rs` | 評価・配置・型の補助問い合わせ | `layout_of_adt_query`:25 |
| `ra_ap_hir-analysis/src/layout/target.rs` | 評価・配置・型の補助問い合わせ | `target_data_layout_query`:9 |
| `ra_ap_hir-analysis/src/specialization.rs` | 評価・配置・型の補助問い合わせ | `specializes_query`:42 |
| `ra_ap_hir_def/src/attrs.rs` | 属性と属性フラグ | `crate_supports_no_std`:397、`query`:609★、`field_attr_flags`:623、`generic_params_attr_flags`:654、`lang_item`:756★、`repr_assume_has`:785★、`legacy_const_generic_indices`:831、`doc_html_root_url`:851、`target_features`:892★、`rustc_layout_scalar_valid_range`:938、`doc_aliases`:984、`fields_doc_aliases`:991、`cfgs`:1025、`fields_cfgs`:1037、`doc_keyword`:1065、`docs`:1086、`fields_docs`:1110、`derive_info`:1137、`unstable_feature`:1182、`must_use_message`:1218、`must_implement_one_of`:1239 |
| `ra_ap_hir_def/src/expr_store/body.rs` | 本体の式表現 | `with_source_map`:90、`of`:138★ |
| `ra_ap_hir_def/src/expr_store/lower.rs` | 本体の式表現 | `get_constrained_lifetimes`:3714 |
| `ra_ap_hir_def/src/expr_store/scope.rs` | 式スコープと resolver | `body_expr_scopes`:67、`sig_expr_scopes`:75、`variant_scopes`:84 |
| `ra_ap_hir_def/src/import_map.rs` | 構文・モジュール・展開の補助問い合わせ | `of`:67★ |
| `ra_ap_hir_def/src/item_tree.rs` | 構文・モジュール・展開の補助問い合わせ | `file_item_tree_query`:141、`block_item_tree_query`:192 |
| `ra_ap_hir_def/src/lang_item.rs` | lang item | `crate_lang_items`:41、`crate_extern_prelude`:126、`lang_items`:144★、`crate_notable_traits`:413 |
| `ra_ap_hir_def/src/lib.rs` | 構文・モジュール・展開の補助問い合わせ | `definition`:765、`include_macro_invoc`:1558 |
| `ra_ap_hir_def/src/nameres.rs` | 構文・モジュール・展開の補助問い合わせ | `def_map`:392、`crate_local_def_map`:398、`block_def_map`:432 |
| `ra_ap_hir_def/src/nameres/assoc.rs` | 構文・モジュール・展開の補助問い合わせ | `query_with_diagnostics`:49、`of`:116★ |
| `ra_ap_hir_def/src/signatures.rs` | シグネチャ | `of`:80★、`with_source_map`:85、`of`:169★、`with_source_map`:174、`of`:245★、`with_source_map`:250、`of`:327★、`with_source_map`:332、`of`:395★、`with_source_map`:400、`of`:467★、`with_source_map`:472、`of`:538★、`with_source_map`:543、`of`:626★、`with_source_map`:631、`of`:812★、`with_source_map`:817、`with_source_map`:880、`of`:938★、`of`:1065★、`extern_block_abi`:1148 |
| `ra_ap_hir_def/src/unstable_features.rs` | 構文・モジュール・展開の補助問い合わせ | `query`:51★ |
| `ra_ap_hir_def/src/upvars.rs` | 入れ子の定数、opaque の隠れた型、upvar | `signature_upvars_mentioned`:85、`body_upvars_mentioned`:93、`variant_fields_upvars_mentioned`:101 |
| `ra_ap_hir_def/src/visibility.rs` | 構文・モジュール・展開の補助問い合わせ | `field_visibilities`:292★、`assoc_visibility`:333 |
| `ra_ap_hir_expand/src/declarative.rs` | 構文・モジュール・展開の補助問い合わせ | `decl_macro_expander`:100 |
| `ra_ap_hir_expand/src/lib.rs` | 構文・モジュール・展開の補助問い合わせ | `parse_macro_expansion`:508、`macro_arg`:557、`expand_proc_macro`:755、`proc_macro_span`:986、`ast_id_map`:1771 |
| `ra_ap_hir_expand/src/proc_macro.rs` | 構文・モジュール・展開の補助問い合わせ | `get_for_crate`:133 |
| `ra_ap_hir_expand/src/span_map.rs` | 構文・モジュール・展開の補助問い合わせ | `real_span_map`:54 |
| `ra_ap_hir_ty/src/builtin_derive.rs` | impl の自己型と trait 参照 | `predicates`:173★ |
| `ra_ap_hir_ty/src/consteval.rs` | 評価・配置・型の補助問い合わせ | `const_eval_discriminant_variant`:445、`const_eval_query`:500、`anon_const_eval_query`:539、`const_eval_static_query`:579 |
| `ra_ap_hir_ty/src/infer.rs` | 入れ子の定数、opaque の隠れた型、upvar | `for_body`:1097★、`for_anon_const`:1107★ |
| `ra_ap_hir_ty/src/lower.rs` | 宣言の型とジェネリクスの既定値 | `type_for_const_with_diagnostics`:1664、`type_for_static_with_diagnostics`:1696、`type_for_type_alias_with_diagnostics`:1775、`generic_defaults_with_diagnostics`:3011 |
| `ra_ap_hir_ty/src/lower.rs` | 評価・配置・型の補助問い合わせ | `const_param_types_with_diagnostics`:1894、`supertraits_info`:2025、`resolve_type_param_assoc_type_shorthand`:2116、`type_alias_bounds_with_diagnostics`:2282★、`query_with_diagnostics`:2625 |
| `ra_ap_hir_ty/src/lower.rs` | フィールドの型 | `field_types_with_diagnostics`:1970 |
| `ra_ap_hir_ty/src/lower.rs` | impl の自己型と trait 参照 | `impl_trait_with_diagnostics`:1503、`impl_self_ty_with_diagnostics`:1835 |
| `ra_ap_hir_ty/src/lower.rs` | シグネチャ | `fn_sig_for_fn`:3094、`fn_sig_for_struct_constructor`:3174、`fn_sig_for_enum_variant_constructor`:3182 |
| `ra_ap_hir_ty/src/lower.rs` | trait 環境 | `trait_environment_query`:2807 |
| `ra_ap_hir_ty/src/method_resolution.rs` | impl の索引 | `crates_containing_incoherent_inherent_impls`:525、`for_crate`:578、`for_block`:587、`for_crate`:694、`for_block`:703、`for_crate_and_deps`:715 |
| `ra_ap_hir_ty/src/mir/lower.rs` | 評価・配置・型の補助問い合わせ | `mir_body_for_closure_query`:2003、`mir_body_query`:2163 |
| `ra_ap_hir_ty/src/mir/monomorphization.rs` | 評価・配置・型の補助問い合わせ | `monomorphized_mir_body_query`:239、`monomorphized_mir_body_for_closure_query`:263 |
| `ra_ap_hir_ty/src/next_solver/util.rs` | 評価・配置・型の補助問い合わせ | `of`:516★、`impl_super_outlives`:552★ |
| `ra_ap_hir_ty/src/opaques.rs` | 入れ子の定数、opaque の隠れた型、upvar | `rpit_hidden_types`:103★、`tait_hidden_types`:117★ |
| `ra_ap_hir_ty/src/representability.rs` | 評価・配置・型の補助問い合わせ | `representability`:27★ |
| `ra_ap_hir_ty/src/variance.rs` | 評価・配置・型の補助問い合わせ | `variances_of_query`:42 |
