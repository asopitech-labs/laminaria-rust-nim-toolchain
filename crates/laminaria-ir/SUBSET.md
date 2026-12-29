# Declared source subsets

## Rust LLVM units (Phase 2 Steps 2.3a–2.3c)

`lower_named_rust_unit` lowers an ordinary Rust source unit to owned IR and
its A6 public interface. `lower_rust_graph` also resolves generic definitions
and concrete uses across dependency-ordered source units. The LLVM handoff's
`build_rust_graph` consumes that result and links the resulting objects on Linux.

| Construct | Supported Rust source | Boundary |
|---|---|---|
| Scalar and unit values | `i32`, `i64`, `bool`, and `()` in parameters, results, locals, and aggregate fields | Unsuffixed integers use a known type or default to `i32`. |
| Structs | Named fields, literals, and field access | Named types use the defining unit's identity. Layout follows declaration order. Initializers run in source order. |
| Enums and `match` | Unit and tuple variants with declaration-order tags. Match arms support variant patterns, identifier bindings, ignored payload slots, and wildcard arms. | A match evaluates its scrutinee once. Arms must return the same type. Missing variants, duplicate patterns, and unreachable arms are diagnosed. |
| `use` and qualified paths | Direct dependency exports via `unit::Name`, `use unit::Name;`, or `use unit::Name as Alias;` | Local declarations and explicit imports have priority. Unqualified dependency lookup requires a unique name. Private types or transitive ABI layouts can be passed by value through public signatures. |
| Inherent `impl` | Associated functions, `Self`, and methods with `self`, `&self`, or `&mut self` on local named types | Public methods and associated functions enter A6 with their qualified signatures. Trait and generic impl blocks are outside the subset. |
| References and assignment | `&T` and `&mut T` parameters and locals, `&x`, `&mut x`, `*r`, field autodereference, and assignment to mutable bindings and places | References lower to typed LLVM pointers. Return and aggregate storage of references, nested references, reference rebinding, explicit lifetimes, and full Rust move and borrow checking are outside this slice. |
| Generic functions and structs | Unbounded type parameters on functions and named-field structs, explicit type arguments, and inference from arguments, field values, and available result types | Available through the source graph. The graph owns each concrete function by its A7 key and shares the symbol across callers. Bounds, const parameters, default type arguments, generic enums, and polymorphic recursion are outside the subset. |
| Expressions and control flow | `wrapping_add/sub/mul`, zero comparisons on integers, boolean negation, calls, returns, `let`, and conditional branches | Value blocks support straight-line bindings and expressions. A unit `main` exits with status 0. |
| Attributes and unsupported syntax | Documentation attributes are accepted. | Unsupported constructs produce diagnostics. Selective lowering can ignore unrelated items. |

A6 records public type schemes, typed function signatures, and the layouts
reachable through them. Private bodies and source positions are excluded from
that projection. Downstream units depend on direct published interfaces. A
change reaches further consumers when their intermediate unit's public
interface changes. A generic body edit changes the concrete owner's IR while
preserving the call symbol and interface.

## Nim and scalar code generators

Nim selective lowering accepts top-level `proc` definitions with `int32`
parameters and results, integer literals, calls, local bindings, wrapping
arithmetic, and conditional expressions in the declared Nim subset. It can
ignore unrelated trailing driver code. The scalar Wasm and native AArch64
targets diagnose IR types or operations outside their supported subsets.
