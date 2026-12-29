# Declared source subsets

## Rust LLVM units (Phase 2 Steps 2.3a–2.3g)

`lower_named_rust_unit` lowers an ordinary Rust source unit to owned IR and
its A6 public interface. `lower_rust_graph` also resolves generic definitions
and concrete uses across dependency-ordered source units. The LLVM handoff's
`build_rust_graph` consumes that result and links the resulting objects on Linux.
`build_rust_workspace(manifest, binary)` starts from a workspace or package
manifest on disk and produces a native executable for the selected binary.
`build_rust_workspace_with_features` accepts a feature request for that
binary's package, including a switch for its default features.

| Construct | Supported Rust source | Boundary |
|---|---|---|
| Disk manifests | Workspace members and path-only dependencies, including workspace inheritance and dependency aliases. Default and explicit library and binary targets, with custom names and root paths. Local feature dependencies, `default`, `dependency/feature` forwarding, and path-edge `features` / `default-features` are resolved and unified per package. | Literal members and single-component `*` patterns. Optional dependencies, build presets, registry and git dependencies, and build scripts are outside the subset. |
| Modules | Inline modules and `mod name;` / `pub mod name;` files. A module loads from `name.rs` or `name/mod.rs`, with child modules under `name/`. | The disk graph resolves `crate::`, `super::`, `self::`, and named imports in each lexical module. A6 exposes names reachable through public modules. `#[path]`, glob and grouped imports, and public re-exports are outside this subset. |
| Scalar and unit values | `i32`, `i64`, `u8`, `u32`, `u64`, `usize`, `isize`, `bool`, and `()` in parameters, results, locals, and aggregate fields | Unsuffixed integers use a known type or default to `i32`. Pointer-sized integers use the LLVM lane's 64-bit Linux ABI. |
| Integer operations | Integer comparisons, division, remainder, `&`, `\|`, `^`, `<<`, `>>`, integer `as` casts, and wrapping addition, subtraction, and multiplication | Division, remainder, comparison, and right shift follow operand signedness. Shift counts can use any supported integer type. Invalid division, remainder, and shift counts trap. Widening casts follow source signedness. |
| Structs | Named fields, literals, and field access | Named types use the defining unit's identity. Layout follows declaration order. Initializers run in source order. |
| Enums and `match` | Unit and tuple variants with declaration-order tags. Match arms support variant patterns, identifier bindings, ignored payload slots, and wildcard arms. | A match evaluates its scrutinee once. Arms must return the same type. Missing variants, duplicate patterns, and unreachable arms are diagnosed. |
| Tuples | Tuple types and literals with at least two elements, `t.0` projections, and `let (a, b) = t` destructuring | Tuple values use LLVM structures in element order. Destructuring evaluates the initializer once. |
| Prelude enums and `?` | `Option<T>` with `Some` and `None`, and `Result<T, E>` with `Ok` and `Err`. They participate in match, public signatures, and generic type schemes. | `?` evaluates its operand once, extracts the success payload, or returns the corresponding residual from the enclosing function. The return type must use the same enum and, for `Result`, the same error type. |
| `use` and qualified paths | Direct dependency exports via `unit::Name`, `use unit::Name;`, or `use unit::Name as Alias;` | The in-memory source graph also allows unique unqualified dependency names. Private types or transitive ABI layouts can be passed by value through public signatures. |
| Inherent `impl` | Associated functions, `Self`, and methods with `self`, `&self`, or `&mut self` on local named types | Public methods and associated functions enter A6 with their qualified signatures. Generic impl blocks are outside the subset. |
| Traits | Receiver methods with `self`, `&self`, or `&mut self`. Concrete implementations for local named types can implement traits from a dependency. | A6 records trait signatures and implemented pairs. The frontend checks impl signatures and emits typed calls to concrete methods. Default methods, supertraits, associated items, generic methods, trait objects, and qualified trait calls are outside this subset. |
| References and assignment | `&T` and `&mut T` parameters and locals, `&x`, `&mut x`, `*r`, field autodereference, and assignment to mutable bindings and places | References lower to typed LLVM pointers. Return and aggregate storage of references, nested references, reference rebinding, explicit lifetimes, and full Rust move and borrow checking are outside this slice. |
| Fixed arrays | `[T; N]`, `[a, b, c]`, `[value; N]`, `a[i]`, `a[i] = value`, `a.len()`, and array borrows | Lengths are `usize` literals. Repeats evaluate their operand once. Repeating a heap-owning value more than once is diagnosed. |
| Slices and strings | `&[T]`, `&mut [T]`, `&str`, UTF-8 and byte string literals, `len`, `is_empty`, `as_bytes`, indexed slice reads and mutable writes, and half-open subslices | Slice and string views carry an element pointer and a 64-bit length by value across units. Bounds failures trap. String lengths count UTF-8 bytes. String element access uses `as_bytes`. Results can forward input views or static literals. |
| Heap owners | `Box::new`, dereference and field access, `Vec::new`, `push`, `pop`, `len`, `is_empty`, slice views and indexing, `String::new`, `String::from`, `push_str`, `as_str`, `as_bytes`, and `drop` | Values can move across calls and return by value. Scope exit or explicit `drop` releases owned storage. The LLVM lane uses libc allocation, copying, and deallocation. A bare `Vec::new` can infer its element from an expected type or a direct, type-resolvable `push` in the same block. Full move checking and borrow checking remain outside this subset. |
| Generic functions and structs | Function bounds `T: Trait` and `where T: Trait`, unbounded named-field structs, explicit type arguments, and inference from arguments, fields, and result types | The source graph checks bounds before code generation. It owns each concrete function by its A7 key and shares the symbol across callers. Bound-method calls support direct parameter and local bindings, including borrows and dereferences. Const parameters, default arguments, user-defined generic enums, and polymorphic recursion are outside the subset. |
| Expressions and control flow | Boolean negation, calls, returns, `let`, conditional branches, `while`, `loop`, `break`, `break value`, and `continue` | Unlabeled exits target the innermost loop. Only `loop` accepts a break value, and its breaks must agree on the result type. Value blocks support straight-line bindings and expressions. A unit `main` exits with status 0. |
| Conditional compilation | `cfg(target_os = "...")`, `feature = "..."`, `test`, `unix`, `windows`, and nested `all`, `any`, and `not`. Applied to items, statements, fields, variants, match arms, and removable expressions in argument and element lists. | Workspace binaries evaluate `test` as false. The configured frontend can supply its own target and test configuration. Invalid and unsupported predicates are diagnosed before code generation. |
| Built-in derives | `Clone`, `Copy`, `PartialEq`, and `Eq` on named-field structs and enums in the owned subset. `.clone()` recursively duplicates owned fields. `==` and `!=` compare fields and active enum payloads by value. `Debug` is accepted. | `Copy` requires `Clone`, and `Eq` requires `PartialEq`. A6 carries the declared capabilities. Heap-owning fields cannot be `Copy`. Recursive owned layouts and formatting via `Debug` are outside the subset. |
| Declarative macros | `macro_rules!` with multiple arms, `expr`, `ty`, and `ident` captures, one level of `*` / `+` repetition, and item, statement, expression, and type expansions. Direct dependencies may expose `#[macro_export]` macros, including explicit imports and `$crate` paths. | Expansion is in the frontend. Procedural macros, full Rust name hygiene, nested repetitions, and macro re-exports are outside the subset. Undefined calls are diagnosed before code generation. |
| For loops | Integer `start..end` and `start..=end`, slice views, and borrowed vectors and arrays. The loop provides integer values for ranges and element references for borrowed collections. | Bounds and iterable expressions are evaluated once. Unlabeled `break` and `continue` target the innermost loop. General iterator traits, consuming collection iteration, and labels are outside the subset. |
| Closures and prelude combinators | Immediate closure calls, `Option::map`, `Option::unwrap_or`, `Option::unwrap_or_else`, `Result::map`, `Result::map_err`, and `Result::unwrap_or_else`. Inline closures may read or mutate captured bindings, and `move` captures bind before dispatch. | Closures lower in the enclosing function or A7 instance. Escaping closures, first-class closure types, and `?` inside closures are outside the subset. Use explicit prelude type arguments where constructor inference needs them. |
| Other attributes | Documentation attributes are accepted. | Unsupported constructs produce diagnostics. Selective lowering can ignore unrelated items. |

A6 records public type schemes, typed function signatures, and the layouts
reachable through them. Private bodies and source positions are excluded from
that projection. Downstream units depend on direct published interfaces. A
change reaches further consumers when their intermediate unit's public
interface changes. A generic body edit changes the concrete owner's IR while
preserving the call symbol and interface. Editing a non-inline function or trait
implementation body retains downstream objects and reuses any concrete generic
caller whose IR and imported ABI are unchanged. A7 keys preserve array lengths,
element types, and slice mutability when sharing concrete instances. Resolved
features contribute to each owning unit and instance's cache input. Changes to
macro expansions follow the typed bodies that actually use them.

## Nim and scalar code generators

Nim selective lowering accepts top-level `proc` definitions with `int32`
parameters and results, integer literals, calls, local bindings, wrapping
arithmetic, and conditional expressions in the declared Nim subset. It can
ignore unrelated trailing driver code. The scalar Wasm and native AArch64
targets diagnose IR types or operations outside their supported subsets.
