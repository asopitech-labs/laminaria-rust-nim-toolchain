# Declared source subsets

## Rust LLVM units (Phase 2 Steps 2.3a–2.5k)

`lower_named_rust_unit` lowers an ordinary Rust source unit to owned IR and
its A6 public interface. `lower_rust_graph` also resolves generic definitions
and concrete uses across dependency-ordered source units. The LLVM handoff's
`build_rust_graph` consumes that result and links the resulting objects on Linux.
`build_rust_workspace(manifest, binary)` starts from a workspace or package
manifest on disk and produces a native executable for the selected binary.
`build_rust_workspace_with_features` accepts a feature request for that
binary's package, including a switch for its default features.
`build_rust_workspace_with_source_roots` also accepts local vendor or registry
source roots. It reads the workspace's `Cargo.lock` and selects registry packages
using the locking package's dependency edges and the manifest's version
requirements. It loads `<root>/<name>-<version>` or `<root>/<name>`, checks the
manifest name and version, and assigns one graph owner per `name@version`.

| Construct | Supported Rust source | Boundary |
|---|---|---|
| Disk manifests | Workspace members, path dependencies, local locked registry packages, workspace inheritance, aliases, and custom library and binary targets. Per-package feature unification supports optional dependencies, implicit optional features, `dep:name`, strong `name/feature` and weak `name?/feature` forwarding, and default-feature opt-out. Target `cfg(...)` dependency tables use host facts. | Lockfile checksums must be lowercase SHA-256. A local `.cargo-checksum.json` package field must agree with the lockfile when present. Graph inspection reports build scripts, build dependencies, and ordinary, native, or unsupported proc-macro boundaries. Unsupported proc-macro targets are diagnosed before code generation. Git and custom registry dependencies, patch application, and development targets are outside the subset. |
| Modules | Inline and external modules, including `#[path = "..."]` relative to the declaring source directory. Nested modules retain their Rust lookup directories. Module and type names can coexist with value names of the same spelling. Items and struct fields accept `pub`, `pub(crate)`, `pub(super)`, `pub(self)`, and `pub(in crate::...)`, `pub(in super::...)`, or `pub(in self::...)` naming an ancestor. | The disk graph enforces visibility on lexical paths and re-exports before code generation. A6 exposes items reachable through public paths or permitted public re-exports. Missing and recursive module files are diagnosed. |
| Scalar and unit values | `i8`, `i16`, `i32`, `i64`, `i128`, `u8`, `u16`, `u32`, `u64`, `u128`, `usize`, `isize`, `f32`, `f64`, `char`, `bool`, and `()` in parameters, results, locals, and aggregate fields | Unsuffixed numeric literals use the expected type when available and otherwise default to `i32` or `f64`. Pointer-sized integers use the LLVM lane's 64-bit Linux ABI. Character literals carry Unicode scalar values. |
| Integer operations | Integer comparisons, division, remainder, `&`, `\|`, `^`, `<<`, `>>`, integer `as` casts, and `wrapping_add`, `wrapping_sub`, `wrapping_mul`, `checked_add`, `checked_sub`, `checked_mul`, `saturating_add`, `saturating_sub`, `rotate_left`, and `rotate_right`. All supported widths have `to_le_bytes` / `from_le_bytes` and `to_be_bytes` / `from_be_bytes` using fixed-size byte arrays. | Checked arithmetic returns `None` on overflow or underflow. Rotations take a `u32` count modulo the integer width. Byte conversion requires exactly `[u8; N]` for that width. Division, remainder, comparison, and right shift follow operand signedness. Shift counts can use any supported integer type. Invalid division, remainder, and shift counts trap. Widening casts follow source signedness. |
| Floating-point operations and casts | Floating-point `+`, `-`, `*`, `/`, unary negation, and comparisons. Numeric `as` casts between integer and float widths, integer casts from `char` and `bool`, and `u8 as char`. `f32::from_bits` / `to_bits` use `u32` and `f64::from_bits` / `to_bits` use `u64`. | Bit conversions preserve the representation, including NaN payloads and signed zero. Float-to-integer casts truncate toward zero and saturate. NaN casts to zero and compares unequal to itself. `char` comparisons use Unicode scalar order. |
| Structs | Named fields, literals, and field access. Tuple structs with positional fields, e.g. `ColumnId(id)`, `id.0`, and destructuring in `let` or an irrefutable `match` arm. Unit structs can be used as values. | Layout follows declaration order and retains the defining unit's identity. Initializers run in source order and destructuring evaluates the scrutinee once. Type-parameterized structs require named fields. |
| Enums and `match` | Unit, tuple, and named-field variants with declaration-order tags. Match supports variant, literal, tuple, named-field struct, OR, identifier and wildcard patterns, and arm guards. `if let`, `while let`, and `matches!` share the same pattern selection. | The scrutinee is evaluated once per match or loop iteration. Guards run after binding and may fall through to later alternatives. OR alternatives bind the same locals and types. The frontend checks exhaustiveness. Owning pattern bindings are available in the arm body. |
| Tuples | Tuple types and literals with at least two elements, `t.0` projections, and `let (a, b) = t` destructuring | Tuple values use LLVM structures in element order. Destructuring evaluates the initializer once. |
| Prelude enums and `?` | `Option<T>` with `Some` and `None`, and `Result<T, E>` with `Ok` and `Err`. They participate in match, public signatures, and generic type schemes. | `?` evaluates its operand once. It extracts the success payload or returns the residual from the enclosing function. A different result error type requires a resolved `From` conversion, called only on the error path. |
| Conversions | Concrete `impl From<A> for B` on a local named destination type, `B::from(a)`, and `a.into()` with an expected destination type. | The reflexive conversion passes its argument through. `Into` and `?` share the same conversion lookup. Conversion signatures pass through A6. Generic conversion impls and generic conversion bounds are outside the subset. |
| `use` and qualified paths | The disk graph resolves renamed imports, nested groups with `self`, and globs over local modules and dependencies. Public and restricted re-exports use the same forms. | Explicit declarations and named imports or re-exports shadow glob bindings in the same namespace, regardless of order. Duplicate explicit bindings in one namespace are errors. Glob bindings to distinct declarations are ambiguous when used. Glob bindings to the same declaration share the widest visibility of those imports. Paths may start at the crate root, the lexical module or its ancestors, or a direct dependency alias. Re-exports preserve the declaration's owner and symbol through intermediate crates. Private and transitive layouts needed by signatures can travel through A6 as ABI data. |
| Inherent `impl` | Associated functions, constants, `Self`, and methods with `self`, `&self`, or `&mut self` on local named types | A6 carries public method and associated function signatures and associated constant values. Generic impl blocks are outside the subset. |
| Traits | Receiver methods with `self`, `&self`, or `&mut self`, associated functions, associated types and constants, and fully qualified calls such as `<T as Trait>::method(&x)`. Concrete impls also support default bodies and supertraits. | A6 records trait schemes, supertrait edges, default availability, and public impl items. Default bodies resolve lexical names in the trait's defining module and call the selected concrete methods. Trait parameters, generic methods, and explicit receiver types are outside the subset. |
| Trait objects | Concrete coercions to `&dyn Trait`, `&mut dyn Trait`, `Box<dyn Trait>`, and `Arc<dyn Trait>`, borrowed views of owned objects, and dynamic method calls. | The declared trait and supported supertraits supply a stable method order and signatures. Object methods take `&self` or `&mut self` and use concrete types outside the receiver. A6 carries the object type and trait contract. LLVM 14 passes two pointers and dispatches method calls, owner destruction, and Arc retention through the vtable. Trait associated items, explicit object bounds, and user-defined destructors are outside this slice. |
| References and assignment | `&T` and `&mut T` parameters and locals, `&x`, `&mut x`, `*r`, field autodereference, and assignment to mutable bindings and places | References lower to typed LLVM pointers. Named structs and enums can carry borrowed fields. Borrowed results must derive from borrowed inputs or static storage. Temporary nested references can bind iterator closure inputs. Nested references in function signatures and reference rebinding are outside this slice. |
| Fixed arrays | `[T; N]`, `[a, b, c]`, `[value; N]`, `a[i]`, `a[i] = value`, `a.len()`, and array borrows | Lengths are constant expressions of type `usize`. Repeats evaluate their operand once. Repeating a heap-owning value more than once is diagnosed. |
| Slices and strings | `&[T]`, `&mut [T]`, `&str`, UTF-8 and byte string literals, `len`, `is_empty`, `as_bytes`, indexed slice reads and mutable writes, and half-open subslices | Slice and string views carry an element pointer and a 64-bit length by value across units. Bounds failures trap. String lengths count UTF-8 bytes. String element access uses `as_bytes`. Results can forward input views or static literals. |
| Compile-time environment | `env!("KEY")`, `env!("KEY", "message")` and `option_env!("KEY")` read the owning unit's manifest variables, `OUT_DIR` when it has a build script, and that script's `rustc-env` values. `concat!` combines string, numeric, boolean and character literals and nested `env!` or `concat!`. | Keys and optional diagnostics are string literals. Missing `env!` values are rejected before code generation, and `option_env!` produces an `Option<&str>`. Direct frontend callers can supply their own compile-time environment. |
| Compile-time file includes | `include!` parses Rust items or expressions. `include_str!` and `include_bytes!` produce immutable `&str` and `&[u8]`. File arguments can be literal paths or paths built with `env!` and `concat!`, including `concat!(env!("OUT_DIR"), "/generated.rs")`. Relative paths use the containing source file. | Missing files, invalid paths, invalid UTF-8 in text includes, and included Rust syntax errors are diagnosed before code generation. Canonical paths and SHA-256 file contents enter the owning crate's body fingerprint. |
| Heap owners | `Box::new`, dereference and field access, `Vec::new`, `vec![a, b]`, `vec![value; count]`, `push`, `pop`, `len`, `is_empty`, slice views and indexing, `String::new`, `String::from`, `push_str`, `as_str`, `as_bytes`, and `drop` | Values can move across calls and return by value. Scope exit or explicit `drop` releases owned storage. The LLVM lane uses libc allocation, copying, and deallocation. A bare `Vec::new` can infer its element from an expected type or a direct, type-resolvable `push` in the same block. Full move checking and borrow checking remain outside this subset. |
| Standard library paths | Qualified paths, grouped imports, aliases, and workspace re-exports for the supported items under `std`, `core`, and `alloc`. An `extern crate` declaration for one of these libraries can introduce or re-export a root alias. | LAMINARIA resolves these names internally. Public signatures and generic schemes carry the owned types through A6. |
| Paths and file I/O | `Path::new`, `PathBuf::from`, `join`, `as_path`, `to_str`, `fs::{read, write, remove_file}`, and `File::{open, create}` with `Read::read_to_end` and `Write::write_all` or their method forms. | Paths preserve Linux filesystem bytes and follow Linux path joining. `to_str` returns `None` for non-UTF-8 bytes. `io::Result<T>` uses the owned `Result<T, io::Error>`. Errors expose `kind` and `raw_os_error`, with unclassified errno values retained as `Other`. LLVM uses Linux libc, and file handles close at scope exit or explicit `drop`. |
| Runtime environment | `std::env::var` returns `Result<String, VarError>`. `std::env::var_os` returns `Option<OsString>` with the original bytes and supports conversion to `PathBuf`. LLVM 14 uses libc `getenv`, and the interpreter uses the process environment. | Missing or invalid keys produce absence. Non-UTF-8 values produce a distinct error for `var` and a byte-preserving value for `var_os`. The subset uses the scalar error representation for `VarError`. Matching on `VarError` variants and recovering the bytes through the error are outside this subset. |
| OS strings | `OsStr::new`, `OsString::{new, from}`, `as_os_str`, `as_encoded_bytes`, `to_str`, `to_string_lossy`, and `into_string`. `&OsStr` is a byte view and `OsString` owns the encoded bytes. | Both execution lanes preserve Linux filesystem bytes. `into_string` returns the original owner on invalid UTF-8. `to_string_lossy` returns an owned `String` and replaces each invalid UTF-8 sequence with U+FFFD. The borrowed variant of Rust's `Cow<str>` is outside the subset. |
| Formatting and buffer writes | `format!`, `format_args!`, `println!`, `eprintln!`, `write!`, and `writeln!` use literal templates with `{}`, `{:?}`, positional indices, named captures and arguments, and escaped braces. Integer `x` and `X` support `#`, static width up to 255, and zero padding. Display values include integers, booleans, characters, strings, and supported native errors. | Explicit arguments evaluate once in source order. `format!` owns its string and the print macros append a line feed. `format_args!` eagerly renders an owned `fmt::Arguments` snapshot that can be copied and used repeatedly with `fmt::format`, `write_fmt`, and other formatting macros. Borrowed argument bundles and deferred formatting are outside the subset. `write!` and `writeln!` append UTF-8 to mutable `String` and `Vec<u8>` buffers, write to a mutable `File`, or call a destination's `write_str(&mut self, &str) -> Result<(), E>` once with the rendered text. Byte vectors and files return `io::Result<()>`, and strings return the owned `fmt::Result`. A destination-only `writeln!` writes a line feed. Alignment specifiers, precision, dynamic width, and pretty-print formatting are outside the subset. |
| Formatting implementations | Concrete `core::fmt` and `std::fmt` implementations of `Display::fmt`, `Debug::fmt`, and `Write::write_str` on local named types. `Formatter<'_>` lowers to an owned string sink and `fmt::Result` to `Result<(), ()>`. | Rendering through a `Display` or `Debug` implementation calls the owning unit's typed function. An error returned while rendering that temporary string traps. A custom destination's `write_str` result is propagated to the caller. The subset uses buffered rendering and supports a single `write_str` method on a `fmt::Write` implementation. |
| Assertions and panic | `assert!`, `assert_eq!`, `assert_ne!` and their `debug_assert*` forms accept optional literal messages with formatting arguments. `panic!`, `unimplemented!`, `todo!`, and `unreachable!` accept zero arguments, a literal template with arguments, or a direct `format_args!(...)` message. | Conditions and operands evaluate once when enabled. Assertion message arguments evaluate only on failure. Inactive debug assertions still pass syntax and type checking. Panic expressions diverge and can take their surrounding type in value contexts, including match arms, if branches and function tails. The native path traps with `llvm.trap` and the interpreter returns `EvalError::Trap`. Panic diagnostics on stderr and unwinding are outside the subset. |
| Keyed collections | `BTreeMap<K, V>` and `HashMap<K, V>` support `new`, `insert`, `get`, `contains_key`, `remove`, `len`, and `is_empty`. `HashSet<T>` supports `new`, `insert`, `contains`, `remove`, `len`, and `is_empty`. | Keys use structural equality, including integers, `String`, `Vec<u8>`, and derived `PartialEq`/`Eq` records. The tree API uses sorted contiguous entries and lexicographic structural order. The hash APIs sort entries by a structural fingerprint and resolve collisions by equality. Map `get` returns `Option<&V>` tied to the receiver. Mutation can invalidate entry references. Constructors infer from an expected type or a direct, type-resolvable `insert` in the same block. |
| Shared owners and locks | `Arc::new`, `Arc::clone(&a)`, `a.clone()`, and shared dereference. `Mutex::new` / `lock`, `RwLock::new` / `read` / `write`, `unwrap`, and dereference of the corresponding guards. | LLVM 14 uses libc heap storage, atomic reference counts, and spin locks with shared readers and exclusive writers. Scope exit or `drop` releases guards. The single-threaded interpreter reports an acquisition that would block. Lock poisoning and fairness are outside the subset. |
| Interior mutability | `Cell<T>` supports `new`, `get` for `T: Copy`, `set`, `replace`, and `into_inner`. `UnsafeCell<T>` supports `new`, `get` yielding `*mut T`, and `into_inner`. `RefCell<T>` supports `new`, `borrow`, `borrow_mut`, and `into_inner`. | Cell types and guard types retain their identities in A6 and A7. Both execution lanes share the owned layout across calls and release `Ref` and `RefMut` guards at scope exit or explicit `drop`. A conflicting borrow traps. The cells use runtime storage. Constant cell initialization and full lifetime checking are outside the subset. |
| Comparison and replacement | `cmp::Ordering` (including matches), structural `.cmp(&other)` and `.partial_cmp(&other)`, `Ord::cmp`, `PartialOrd::partial_cmp`, comparison operators, `cmp::min`, `cmp::max`, `mem::swap`, and `mem::replace`. `Option` and `Result` support `unwrap` and presence tests. | Structural ordering compares fields lexicographically and orders enum variants by declaration. A NaN in the first differing field is unordered. `swap` and `replace` transfer owned values through mutable places. `unwrap` of an absent or error value traps. |
| Generic functions and structs | Function bounds `T: Trait` and `where T: Trait<Output = U>`, projections such as `T::Output` and `Self::Output`, bounded or unbounded named-field structs, explicit type arguments, and inference from arguments, fields, and result types | The source graph resolves projection types and checks supertrait obligations and associated type equalities before code generation. It owns each concrete function by its A7 key and shares the symbol across callers. Bound-method calls support direct parameter and local bindings, including borrows and dereferences. Default arguments, user-defined generic enums, and polymorphic recursion are outside the subset. |
| Expressions and control flow | Boolean negation and short-circuit `&&` / `\|\|`, calls, returns, `let`, conditional branches, `while`, `loop`, `break`, `break value`, and `continue` | Unlabeled exits target the innermost loop. Only `loop` accepts a break value, and its breaks must agree on the result type. Value blocks support bindings, expressions, and conditional values. A unit `main` exits with status 0. `std::process::exit(i32)` terminates the native executable or returns a process-exit outcome from the interpreter. |
| Conditional compilation | `target_os`, `target_arch`, `target_endian`, `target_pointer_width`, `target_family`, `target_env`, `target_vendor`, `target_feature`, `feature`, `test`, `debug_assertions`, `unix`, and `windows` predicates with nested `all`, `any`, and `not`. `cfg!` uses the same evaluator. `cfg_attr` can generate multiple attributes and can nest. Source cfg applies to items, statements, fields, variants, match arms, and removable expressions in argument and element lists. | Workspace dependency selection uses host target facts. The frontend uses the explicit target environment and vendor when the triple supplies them and otherwise uses the target resolver defaults. The native workspace build uses Linux GNU with vendor `unknown`. The owned x86-64 baseline enables `sse` and `sse2`. Native workspace builds leave `test`, `debug_assertions`, `doctest`, and `docsrs` inactive by default and omit zero-argument `#[test]` functions. Build-script cfg applies to the owning package's sources. Inactive custom flags and key-value pairs evaluate to false. A value outside a declared `rustc-check-cfg` set is still rejected. Configured lowering can activate `debug_assertions` by supplying the bare name in the unit's custom cfg list. Function and method `target_feature(enable = "...")` accept comma-separated feature names as metadata, including on unsafe trait methods. The baseline cfg and LLVM target stay at the unit target. Malformed source predicates and unknown combinators are diagnosed before code generation. |
| Built-in derives | `Clone`, `Copy`, `PartialEq`, `Eq`, `Hash`, `PartialOrd`, `Ord`, `Default`, and `Debug` on supported types. Named, tuple and unit structs and enums accept qualified paths such as `std::fmt::Debug`. | A6 carries structural capabilities. Hash keys use the existing structural fingerprint and equality scan. Default initializes fields and selects the unit variant annotated `#[default]` for enums. Debug emits named fields and active variant payloads. Recursive owned layouts are outside the subset. |
| Declarative macros | `macro_rules!` with multiple arms, `expr`, `ty`, `ident`, `tt`, `meta`, `vis`, `literal`, `lifetime`, `path`, `item`, `block`, `pat`, and `pat_param` captures, nested `*` / `+` / `?` repetitions, and item, statement, expression, and type expansions. Direct dependencies may expose `#[macro_export]` macros, including explicit imports and `$crate` paths. `local_inner_macros` qualifies unqualified macro calls written in the exported template with the defining crate. | Expansion is in the frontend and has matcher and recursion limits. Repetitions with multiple captures require matching lengths at each level. A module marked `#[macro_use]` brings its declarations into the enclosing textual scope after the module is processed. General procedural macros, full Rust name hygiene, and macro re-exports are outside the subset. Undefined calls are diagnosed before code generation. |
| For loops | Integer `start..end` and `start..=end`, slice views, and borrowed vectors and arrays. The loop provides integer values for ranges and element references for borrowed collections. | Bounds and iterable expressions are evaluated once. Unlabeled `break` and `continue` target the innermost loop. Labels and general iterator traits are outside the `for` subset. |
| Iterator chains | Shared `iter()` and consuming or borrowing `into_iter()` on slices, vectors, and arrays. Integer ranges work directly and with `into_iter()`. Adapters include `enumerate`, `map`, and `filter`. Terminals include `collect::<Vec<_>>()`, type-directed `collect()`, `sum`, `count`, `any`, and `all`. | Each chain evaluates its source once and traverses it in one IR loop. Only `collect` creates a result vector. `filter` borrows its input item, `enumerate` counts at its position in the chain, and `any` / `all` stop at the first decisive item. Collection elements must be owned values. Generic chains lower in their existing A7 instance. First-class iterator values and user-defined iterator implementations are outside the subset. |
| Closures and prelude combinators | Immediate closure calls, `Option::map`, `Option::unwrap_or`, `Option::unwrap_or_else`, `Result::map`, `Result::map_err`, and `Result::unwrap_or_else`. Inline closures may read or mutate captured bindings, and `move` captures bind before dispatch. | Closures lower in the enclosing function or A7 instance. Escaping closures, first-class closure types, and `?` inside closures are outside the subset. Use explicit prelude type arguments where constructor inference needs them. |
| Constants and statics | Module and crate-level `const` and immutable `static` with integer, floating-point, character, boolean, `&str`, and `&[u8]` values. Initializers support literals, declaration references, scalar operations and casts, and byte arrays borrowed as slices. | Constant arithmetic diagnoses overflow and division by zero. Declaration cycles are diagnosed. A6 carries public values, and references to an immutable static use persistent storage with its declaration's identity. Mutable statics are outside the subset. Initializers may call supported const functions. |
| Type aliases | `type Alias = Target` and type-parameterized aliases, including the leaf idiom `type Result<T> = Result<T, Error>` with a two-argument prelude `Result` on the right. | A6 carries public alias schemes. Normalization substitutes type arguments before layout or A7 identity is determined. Recursive aliases and type-parameter bounds on aliases are outside this subset. |
| Lifetime syntax | Lifetime parameters and arguments, reference annotations such as `&'a mut T` and `&'static [u8]`, and ordinary lifetime bounds on parameters and in `where` clauses. | The frontend erases lifetime annotations before type resolution. Full lifetime, borrow, and move checking remain outside the subset. |
| Other attributes | Inner and outer `doc`, `allow`, `warn`, `deny`, `forbid`, and `expect`, and item annotations `inline`, `must_use`, `non_exhaustive`, `cold`, `track_caller`, `repr`, `no_mangle`, `export_name`, `automatically_derived`, `macro_use`, and `deprecated`. The inner `no_std` marker is accepted for code using LAMINARIA’s owned library subset. | The frontend accepts these as metadata. Rust lint levels, caller-location propagation, ABI and symbol linkage overrides, legacy external-crate macro imports, and a separate freestanding runtime are outside the subset. Unsupported active attributes produce diagnostics. |

### Registered procedural derives

Disk source graphs execute the locked `serde_derive 1.0.228` and
`thiserror-impl 1.0.69` library expanders. The crate closure uses the same
rust-analyzer expansion for name resolution and owned lowering. Generated
items are subject to the owned subset, including its trait and library
limits. Inspection exposes `RustWorkspaceCrate::proc_macro_boundary`. A
registered provider terminates executable dependency traversal and emits
no target object or build script. Other targets diagnose at that boundary,
with the resolved and supported versions reported when they differ.
See [Step 2.6d](../../docs/02-research-areas/compiler/step-26d-shared-derive-expansions.md).

### Source-text compatibility with Step 2.5d

The source-text entry points accept `thiserror::Error` (or `Error`) for concrete structs and
enums. `#[error("...")]` reads positional and named fields and supports
`{:?}`. `#[error(transparent)]` forwards formatting to its one field.
`format!("{}", error)` and `error.to_string()` call the generated body.
`#[from]` on a single-field error generates a concrete `From` implementation
used by `?`. `#[source]` is accepted on fields.

`serde::{Serialize, Deserialize}` (or the unqualified derive names) generates
`value.serialize()` and `Type::deserialize(bytes)`, with equivalent
`serde::to_vec(&value)` and `serde::from_slice::<Type>(bytes)` entry points.
They use LAMINARIA's binary format and return `Result<_, ()>`. The format
uses little-endian scalar values and length-prefixed UTF-8 names, fields,
strings, and vector elements. Field entries are emitted in declaration
order. The decoder uses field names, skips unknown fields, and rejects
duplicate known fields, missing required fields, malformed data, and
trailing data. `rename` and `rename_all` set wire names. `skip` omits
fields and initializes them with Default on read. `default` initializes
missing fields. Supported field encodings include scalars, String, named
derived types, fixed arrays with literal lengths, tuples, Box, Vec, and
Option. Both the IR interpreter and LLVM execute the generated functions.

### Unsafe, raw pointers, C declarations and const generics in Step 2.5e

The frontend accepts `unsafe { ... }` and `unsafe fn`. It requires an unsafe
context to dereference a raw pointer, call an unsafe Rust or declared C
function, or use `add`, `sub`, `offset`, `read`, `write`,
`copy_nonoverlapping`, `from_raw_parts`, or `from_raw_parts_mut`.
Unsafe Rust declarations retain their call constraint across crate imports.

Raw pointers have typed `*const T` and `*mut T` forms. A shared `&T` can cast
to `*const T`. A mutable `&mut T` can cast to `*const T` or `*mut T`. The
frontend diagnoses a direct cast from `&T` to `*mut T`. Arrays, slices and
vectors expose their backing storage through `as_ptr` and, when mutable, `as_mut_ptr`. Raw pointers
support `null`, `null_mut`, `is_null`, `cast::<U>`, `cast_const`,
`cast_mut`, element offsets, reads and writes. The `core` and `std`
paths for the pointer and slice functions share the same IR. Raw slices
share their backing storage. Raw read, write and nonoverlapping copy
operations support initialized values without owned storage or contained
borrows. Interpreter byte reinterpretation covers scalar and array
representations on the little-endian Linux lane. Valid address ranges,
alignment, aliasing, and lifetimes are the unsafe caller's responsibility.

An `extern "C" { ... }` block declares C symbols with scalar or thin
raw-pointer parameters and scalar, raw-pointer or unit results. LLVM
emits C ABI declarations, supports `#[link_name = "..."]`, and resolves
symbols at native link time. Common IR interprets `memcmp` and `strlen`
using bytes from its own storage. External symbol execution beyond those
functions, C variadics, and C aggregate ABIs are outside this subset.

Named-field generic structs, their inherent methods, and generic functions
accept integer, boolean, and character const parameters. A `usize` const
parameter can supply an array length and can be inferred from an array
argument. Const arguments may be literals, forwarded parameters, or
concrete constant expressions. A7 incorporates canonical constant values
into `InstantiationKey` alongside the type arguments. Callers sharing the
same key import one instance from its defining declaration, including
across crate boundaries.

Supported `const fn` calls evaluate at compile time in array lengths,
constant definitions and const arguments. Constant expressions share
checked scalar arithmetic, shifts and bitwise operations, comparisons,
`if`, casts and local bindings. A const function can also be called as a
regular function from runtime code. Generic-dependent const expressions
beyond direct parameter forwarding, generic const evaluation, and const aliases are
outside this subset. Step 2.5k extends this lane to trait impls.

### Library paths and macros in Step 2.5i

The resolver recognizes operator traits and ranges in `core::ops`, unwind
traits and panic types, iterator traits and adapters, allocation names such
as `alloc::alloc::Layout`, and `std::io` names including `IoSlice` and
`IoSliceMut`. Qualified names, groups, and renames use their canonical library
paths. Recognition of a standard library name does not supply its layout,
trait implementation, or executable operations. Lowering diagnoses uses
that require library semantics outside the owned subset, including types
without an owned layout such as `collections::VecDeque`. Arithmetic, bitwise,
shift and corresponding compound-assignment operators on named structs or
enums require operator trait dispatch outside the subset, as do unary
`-`, `!` and `*` on these types.

Single-file units accept grouped imports, nested paths, aliases, inline
modules, and supported local trait declarations and implementations. An
external module or a generic call that requires a new A7 instance needs a
source graph. A single-file unit needs a supplied interface for imports
whose definitions belong to another file or crate. Selected functions load
layouts named through tuple and unit struct constructors, including immediate
projections such as `S(3).0`.

`concat!` expands nested declarative and built-in expressions before joining
string, character, number, and boolean literals. It also accepts expressions
that the constant evaluator can resolve in the enclosing scope. File paths
in `include!`, `include_str!`, and `include_bytes!` must become strings in
preprocessing, before declaration resolution. A `concat!` format template
can use declaration constants.

`stringify!` prints the argument's token trees before expanding macros
inside them. For source tokens it preserves adjacency, reduces whitespace
and ordinary comments at token boundaries to a single space where needed,
and keeps literal spelling. The printer omits certain spaces around
punctuation and delimiters, including before a comma after an identifier
and inside parentheses or brackets. A nonempty brace group is padded
symmetrically according to the spacing after its opening brace. For
example, `a::b`, `1+2` and `a+b * c` keep their spelling. This follows Rust
1.92.0's token printer and lexer.
[Pretty printer](https://github.com/rust-lang/rust/blob/1.92.0/compiler/rustc_ast_pretty/src/pprust/state.rs)
[Token-tree lexer](https://github.com/rust-lang/rust/blob/1.92.0/compiler/rustc_parse/src/lexer/tokentrees.rs)

Supported `macro_rules!` forwarding retains captured token spacing, while
literal tokens from a macro template use the printer's conservative spacing.
For example, a template containing `stringify!(1+2)` produces `1 + 2`.
The frontend uses its existing fragment representation and keyword handling.
Exact formatting of documentation comments, expansion tokens without
source spans, and rustc's width-dependent line wrapping are outside this
subset.
[Declarative macro transcription](https://github.com/rust-lang/rust/blob/1.92.0/compiler/rustc_expand/src/mbe/transcribe.rs)

`is_x86_feature_detected!` folds x86_64 baseline `sse` and `sse2` to `true`
using the same target facts as `cfg(target_feature = ...)`. Known x86 features
fold to `false` on other architectures. Runtime checks on x86 use CPUID and,
for AVX features, check the OS-enabled extended register state before reporting
availability. This covers `sse`, `sse2`, `sse3`, `ssse3`, `sse4.1`, `sse4.2`,
`pclmulqdq`, `popcnt`, `aes`, `avx`, `avx2`, `avx512f`, `avx512bw`, `fma`,
`bmi1`, and `bmi2`. Other feature strings and requests for runtime detection
inside constant evaluation receive diagnostics.

The owned logging fallback accepts qualified and imported `log` level macros
and `log!`, plus `tracing` level macros with positional messages, structured
fields, and display or debug prefixes. The frontend checks their argument
expressions and formatting through the supported formatting subset. Without
an installed logger, neither backend evaluates the arguments or emits a
message. Logger registration, an explicit `logger:` argument, filtering,
and tracing subscriber dispatch are outside the owned fallback.

### Crate trees, Default, and legacy macros in Step 2.5j

The disk frontend starts from the selected crate root, follows configured
external modules and inline module scopes, and resolves imports after collecting
the crate's declarations. A6 publishes separate type and value bindings with
the original qualified declaration identity. A module and a function of the
same name can be re-exported through another crate and looked up in the
appropriate namespace. One generic declaration keeps its A7 instances when
called through multiple such paths. Editing a nongeneric body in an external
module can relink the owner without recompiling its consumers or their
unchanged A7 instances.

`inspect_rust_crate` uses the same loader and import resolver to report resolved
modules, distinct source files, and discovery or import diagnostics. It continues
through independent inputs after an error. Import resolution uses the dependency
interfaces supplied by the caller. The inspection stops before type and body
lowering and does not invoke LLVM.

The owned `Default` subset accepts an explicit safe `default()` function
returning the implementing type for local named types, including implementations on local generic named-field
structs. Default calls use the concrete type and its declared implementation.
Generic calls and bounds are resolved through A7 with the supported type
arguments and where predicates. Independent calls to the same concrete
implementation share the defining declaration's instance. A recognized
standard type with no owned representation, such as `VecDeque<T>`, reports a
standard-library subset diagnostic in type position before LLVM runs.

The legacy `try!` macro on `Result` shares the residual conversion and early
return used by `?`. The owned `core::ptr` and `std::ptr` forms of `addr_of!`
and `addr_of_mut!`, including imported names, share lowering with raw address
expressions on addressable places. The frontend checks the same place and
mutability rules as for the supported pointer casts. Rust's full alignment,
aliasing and lifetime semantics remain outside the owned pointer subset.

Step 2.5j advanced the LLVM handoff to IR output version 24. Explicit bindings can change which
declaration a glob-shadowed name lowers to. A6 carries ambiguous public glob
names so consumers can diagnose references to them across crate boundaries.

### Generic trait implementations in Step 2.5k

The graph accepts safe, positive `impl<T> Trait for Receiver<T>` for a local
generic named-field struct or a local trait. A local trait can also use a
blanket receiver parameter, tuple, array, `Option`, `Result`, `Box`, or
`Vec` receiver pattern. The receiver determines all type and scalar const
arguments. Every generic implementation supplies its associated types and an
explicit definition of each required or default method. Associated constants
and supertraits in generic impls, reference receivers in impl headers,
type arguments on the trait itself, and specialization remain outside this
slice. Within a receiver family, impls can coexist when structural
comparison proves the headers disjoint. The graph diagnoses potential
overlaps without using where clauses to prove disjointness.

Generic named-field structs and impls accept the existing type-parameter
trait bounds and associated type equalities. An unqualified type parameter
shadows a module import or prelude type of the same name. Layout construction checks a
generic struct's bounds for its concrete arguments. `Sized` and `?Sized` on
type parameters admit the concrete sized types represented in the owned
subset. Associated type declarations can specify `Sized`. Unsized values in
generic type arguments and other associated type declaration bounds remain
outside this slice.

A6 publishes the receiver pattern, parameter obligations, associated type
definitions, and method schemes, with the original implementation owner
retained through re-exports. Static dispatch and supported vtables request
the same A7 method instance for the same concrete arguments. The shared
graph checks implementation signatures, resolves associated types, and
rejects unsatisfied bounds before LLVM. Editing a method body can regenerate
its native instance and relink while retaining the caller objects.

The resolver recognizes `std::sync::Condvar` in qualified imports and
aliases. Types and operations that require its runtime representation are
outside the owned subset and are diagnosed during lowering.

The original Step 2.5k handoff used IR output version 25. The reference
review advanced the version to 26 when A6 impl keys and A7 method symbols
adopted stable impl identities. Previous handoff state is invalidated.
[Reference review](../../docs/02-research-areas/compiler/step-25k-reference-review.md)

### Workspace build scripts

The workspace resolver selects the default `build.rs` or the path in
`package.build` unless the package declares `build = false`. Each script and
its active build dependencies use the owned Rust frontend, common IR, and
LLVM 14. Build dependencies can come from workspace paths or locked local
registry sources. Their libraries are linked into the script's host
executable through its dependency closure. Features are unified per resolved
package across normal and build edges.

A script runs in its package manifest directory with a package-specific
`OUT_DIR` under the handoff cache. Its environment includes the package name,
version and manifest directory, `TARGET`, `HOST`, `OPT_LEVEL=2`, `PROFILE=release`,
`DEBUG=false`, the Linux target cfg variables and enabled features as
`CARGO_FEATURE_<NAME>` with uppercase letters and underscores in place of
hyphens. The process inherits other environment entries. A nonzero exit
reports its status, stdout and stderr before code generation for the selected
application graph.

Both `cargo::` and `cargo:` prefixes accept `rustc-cfg`, `rustc-env`,
`rustc-check-cfg`, `rerun-if-changed` and `rerun-if-env-changed`.
`rustc-cfg` activates a name or a string-valued predicate. `rustc-check-cfg`
declares known names and values, including inactive ones. Source uses of an
unexpected value for a checked custom predicate produce a diagnostic.
Other stdout directives have no effect in this subset.

The script receipt tracks script and build-dependency sources, fixed build
environment, and the files and environment variables named by the rerun
directives. Relative watch paths resolve against the package manifest
directory. With no `rerun-if-changed` paths, the default scans the package
tree, excluding VCS metadata, `target`, and LAMINARIA's own cache and scratch
directories. A hit reuses the verified `OUT_DIR` tree and directives without
native compilation or script execution. A changed watch input can rerun the
existing executable. The output fingerprint affects the owner's compilation
input and its A7 definitions. Downstream invalidation follows the existing
public interface and ABI rules. `BuildResult` reports script executions and
LLVM compilations of script entry units separately from application rebuilds.

A6 records public names, normalized alias schemes, constant values, typed
function signatures, and the layouts reachable through them. Private bodies and source positions are excluded from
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
