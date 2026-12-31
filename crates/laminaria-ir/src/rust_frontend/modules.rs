use std::collections::btree_map::Entry;
use std::io;
use std::path::PathBuf;
use std::rc::Rc;

use super::preprocess::Preprocessor;
use super::*;
use crate::ra_frontend::{self as ra, DefinitionPath};

pub(super) struct SourceTree {
    pub root: PathBuf,
    pub files: Vec<SourceModule>,
    pub source_files: BTreeMap<PathBuf, [u8; 32]>,
    pub absent_modules: BTreeSet<PathBuf>,
    pub source_paths: BTreeMap<PathBuf, PathBuf>,
    pub scopes: Option<Rc<ModuleScopes>>,
    pub entry_point: bool,
    pub resolution: Option<Rc<ResolvedCrates>>,
    resolver_macros: Vec<syn::ItemMacro>,
}

pub(super) struct SourceModule {
    pub name: String,
    pub path: PathBuf,
    pub file: syn::File,
}

#[derive(Clone, Default)]
pub(super) struct ExternalNames {
    pub exports: BTreeMap<String, String>,
    pub value_exports: BTreeMap<String, String>,
    pub ambiguous_type_exports: BTreeSet<String>,
    pub ambiguous_value_exports: BTreeSet<String>,
    pub exported_modules: BTreeSet<String>,
}

#[derive(Clone, Default, PartialEq, Eq)]
pub(super) struct ModuleScopes {
    types: Bindings,
    values: Bindings,
    modules: BTreeSet<String>,
    module_declarations: BTreeMap<String, (syn::Visibility, syn::Ident)>,
    anonymous_uses: BTreeMap<String, BTreeSet<String>>,
    pub dependencies: BTreeMap<String, String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Namespace {
    Type,
    Value,
}

impl Namespace {
    const ALL: [Self; 2] = [Self::Type, Self::Value];
}

#[derive(Clone, Default, PartialEq, Eq)]
struct Bindings {
    declarations: BTreeMap<String, Access>,
    imports: BTreeMap<String, Binding>,
    // Per spelling, keep each distinct declaration and its widest visibility.
    // None records an already ambiguous name from a dependency interface.
    globs: BTreeMap<String, BTreeMap<Option<String>, Access>>,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) enum Access {
    Public,
    Within(String),
}

#[derive(Clone, PartialEq, Eq)]
struct Binding {
    target: String,
    access: Access,
}

// These are source names. Lowering still checks whether a referenced type,
// operation, or trait has an implementation in the owned IR subset.
const LIBRARY_MODULES: &[(&str, &[&str])] = &[
    // These are the legacy library modules. The primitive type names live
    // in the builtin scope, independently of imports from these modules.
    ("f32", &[]),
    ("f64", &[]),
    (
        "alloc",
        &[
            "Layout",
            "LayoutError",
            "LayoutErr",
            "Allocator",
            "Global",
            "System",
            "alloc",
            "alloc_zeroed",
            "dealloc",
            "realloc",
            "handle_alloc_error",
        ],
    ),
    ("arch", &["x86", "x86_64", "aarch64"]),
    ("ascii", &["AsciiExt"]),
    ("borrow", &["Borrow", "BorrowMut", "Cow", "ToOwned"]),
    (
        "char",
        &[
            "from_u32",
            "from_u32_unchecked",
            "decode_utf16",
            "MAX",
            "REPLACEMENT_CHARACTER",
        ],
    ),
    (
        "collections",
        &[
            "BTreeMap",
            "BTreeSet",
            "BinaryHeap",
            "HashMap",
            "HashSet",
            "VecDeque",
            "LinkedList",
        ],
    ),
    ("cell", &["Cell", "UnsafeCell", "RefCell", "Ref", "RefMut"]),
    (
        "sync",
        &[
            "Arc",
            "Mutex",
            "RwLock",
            "Condvar",
            "MutexGuard",
            "RwLockReadGuard",
            "RwLockWriteGuard",
            "atomic",
            "Once",
            "OnceLock",
        ],
    ),
    (
        "sync::atomic",
        &[
            "AtomicBool",
            "AtomicI8",
            "AtomicU8",
            "AtomicI16",
            "AtomicU16",
            "AtomicI32",
            "AtomicU32",
            "AtomicI64",
            "AtomicU64",
            "AtomicIsize",
            "AtomicUsize",
            "AtomicPtr",
            "Ordering",
            "fence",
            "compiler_fence",
            "ATOMIC_BOOL_INIT",
            "ATOMIC_ISIZE_INIT",
            "ATOMIC_USIZE_INIT",
        ],
    ),
    (
        "sync::atomic::Ordering",
        &["Relaxed", "Acquire", "Release", "AcqRel", "SeqCst"],
    ),
    (
        "cmp",
        &[
            "Ordering",
            "min",
            "max",
            "Ord",
            "PartialOrd",
            "Eq",
            "PartialEq",
            "Reverse",
        ],
    ),
    ("cmp::Ord", &["cmp"]),
    ("cmp::PartialOrd", &["partial_cmp"]),
    ("default", &["Default"]),
    ("default::Default", &["default"]),
    (
        "fmt",
        &[
            "Arguments",
            "Debug",
            "Display",
            "Formatter",
            "Result",
            "Error",
            "Write",
            "format",
            "Alignment",
            "Binary",
            "LowerHex",
            "UpperHex",
            "LowerExp",
            "UpperExp",
            "Octal",
            "Pointer",
        ],
    ),
    ("fmt::Write", &["write_str", "write_fmt"]),
    (
        "serde",
        &["Serialize", "Deserialize", "to_vec", "from_slice"],
    ),
    ("serde::Serialize", &["serialize"]),
    ("serde::Deserialize", &["deserialize"]),
    ("error", &["Error"]),
    ("thiserror", &["Error"]),
    (
        "mem",
        &[
            "swap",
            "replace",
            "take",
            "drop",
            "forget",
            "size_of",
            "size_of_val",
            "align_of",
            "align_of_val",
            "discriminant",
            "needs_drop",
            "zeroed",
            "transmute",
            "MaybeUninit",
            "ManuallyDrop",
        ],
    ),
    (
        "convert",
        &[
            "From",
            "Into",
            "TryFrom",
            "TryInto",
            "AsRef",
            "AsMut",
            "Infallible",
            "identity",
        ],
    ),
    (
        "future",
        &[
            "Future",
            "IntoFuture",
            "Ready",
            "Pending",
            "ready",
            "pending",
            "poll_fn",
        ],
    ),
    ("hint", &["black_box", "unreachable_unchecked", "spin_loop"]),
    (
        "iter",
        &[
            "Iterator",
            "IntoIterator",
            "FromIterator",
            "DoubleEndedIterator",
            "ExactSizeIterator",
            "FusedIterator",
            "Extend",
            "empty",
            "once",
            "once_with",
            "repeat",
            "repeat_with",
            "from_fn",
            "successors",
            "zip",
            "Chain",
            "Cloned",
            "Copied",
            "Empty",
            "Enumerate",
            "Filter",
            "FlatMap",
            "Fuse",
            "Map",
            "Once",
            "Peekable",
            "Repeat",
            "Rev",
            "Skip",
            "Take",
            "Zip",
        ],
    ),
    (
        "num",
        &[
            "NonZero",
            "NonZeroI8",
            "NonZeroI16",
            "NonZeroI32",
            "NonZeroI64",
            "NonZeroI128",
            "NonZeroIsize",
            "NonZeroU8",
            "NonZeroU16",
            "NonZeroU32",
            "NonZeroU64",
            "NonZeroU128",
            "NonZeroUsize",
            "Wrapping",
            "Saturating",
            "ParseIntError",
            "ParseFloatError",
            "TryFromIntError",
            "IntErrorKind",
        ],
    ),
    (
        "ops",
        &[
            "Add",
            "AddAssign",
            "Sub",
            "SubAssign",
            "Mul",
            "MulAssign",
            "Div",
            "DivAssign",
            "Rem",
            "RemAssign",
            "BitAnd",
            "BitAndAssign",
            "BitOr",
            "BitOrAssign",
            "BitXor",
            "BitXorAssign",
            "Not",
            "Neg",
            "Shl",
            "ShlAssign",
            "Shr",
            "ShrAssign",
            "Deref",
            "DerefMut",
            "Index",
            "IndexMut",
            "Bound",
            "Range",
            "RangeFrom",
            "RangeFull",
            "RangeInclusive",
            "RangeTo",
            "RangeToInclusive",
            "RangeBounds",
            "ControlFlow",
            "Fn",
            "FnMut",
            "FnOnce",
            "Drop",
            "Try",
        ],
    ),
    ("ops::Bound", &["Included", "Excluded", "Unbounded"]),
    ("option", &["Option"]),
    ("option::Option", &["Some", "None"]),
    ("result", &["Result"]),
    ("result::Result", &["Ok", "Err"]),
    (
        "panic",
        &[
            "RefUnwindSafe",
            "UnwindSafe",
            "AssertUnwindSafe",
            "PanicInfo",
            "PanicHookInfo",
            "Location",
            "catch_unwind",
            "resume_unwind",
            "set_hook",
            "take_hook",
        ],
    ),
    (
        "path",
        &[
            "Path",
            "PathBuf",
            "Component",
            "Components",
            "StripPrefixError",
        ],
    ),
    ("pin", &["Pin"]),
    ("rc", &["Rc", "Weak"]),
    (
        "str",
        &[
            "FromStr",
            "Utf8Error",
            "from_utf8",
            "from_utf8_mut",
            "from_utf8_unchecked",
            "from_utf8_unchecked_mut",
            "Chars",
            "Split",
            "Lines",
        ],
    ),
    (
        "task",
        &[
            "Context",
            "Poll",
            "Waker",
            "RawWaker",
            "RawWakerVTable",
            "Wake",
        ],
    ),
    ("task::Poll", &["Ready", "Pending"]),
    ("env", &["var", "var_os", "VarError"]),
    (
        "ffi",
        &[
            "OsString",
            "OsStr",
            "CStr",
            "CString",
            "c_void",
            "c_char",
            "c_schar",
            "c_uchar",
            "c_short",
            "c_ushort",
            "c_int",
            "c_uint",
            "c_long",
            "c_ulong",
            "c_longlong",
            "c_ulonglong",
            "c_float",
            "c_double",
        ],
    ),
    (
        "ptr",
        &[
            "NonNull",
            "null",
            "null_mut",
            "copy_nonoverlapping",
            "copy",
            "read",
            "write",
            "write_bytes",
            "drop_in_place",
            "eq",
        ],
    ),
    (
        "slice",
        &[
            "from_raw_parts",
            "from_raw_parts_mut",
            "from_ref",
            "from_mut",
            "Iter",
            "IterMut",
            "Chunks",
            "ChunksExact",
            "SliceIndex",
        ],
    ),
    (
        "process",
        &["exit", "abort", "Command", "ExitStatus", "Output", "Stdio"],
    ),
    (
        "fs",
        &[
            "File",
            "OpenOptions",
            "Metadata",
            "read",
            "write",
            "remove_file",
            "rename",
            "create_dir",
            "create_dir_all",
            "read_dir",
            "metadata",
        ],
    ),
    (
        "io",
        &[
            "Error",
            "ErrorKind",
            "Result",
            "Read",
            "Write",
            "BufRead",
            "Seek",
            "SeekFrom",
            "IoSlice",
            "IoSliceMut",
            "Cursor",
            "BufReader",
            "BufWriter",
            "Stdout",
            "Stderr",
            "Stdin",
            "stdout",
            "stderr",
            "stdin",
        ],
    ),
    ("io::SeekFrom", &["Start", "End", "Current"]),
    ("io::Write", &["write_all", "write_fmt"]),
    (
        "time",
        &[
            "Duration",
            "Instant",
            "SystemTime",
            "SystemTimeError",
            "UNIX_EPOCH",
        ],
    ),
    (
        "thread",
        &[
            "Thread",
            "ThreadId",
            "JoinHandle",
            "Builder",
            "spawn",
            "current",
            "park",
            "yield_now",
            "sleep",
            "panicking",
        ],
    ),
    (
        "net",
        &[
            "IpAddr",
            "Ipv4Addr",
            "Ipv6Addr",
            "SocketAddr",
            "SocketAddrV4",
            "SocketAddrV6",
            "ToSocketAddrs",
            "TcpListener",
            "TcpStream",
            "UdpSocket",
        ],
    ),
    (
        "hash",
        &["Hash", "Hasher", "BuildHasher", "BuildHasherDefault"],
    ),
    (
        "marker",
        &[
            "Copy",
            "Send",
            "Sync",
            "Sized",
            "Unpin",
            "PhantomData",
            "PhantomPinned",
        ],
    ),
    ("clone", &["Clone"]),
    ("vec", &["Vec"]),
    (
        "string",
        &["String", "ToString", "FromUtf8Error", "FromUtf16Error"],
    ),
    ("boxed", &["Box"]),
];
const LIBRARY: &str = "$lib";

fn library_prelude(name: &str) -> Option<String> {
    let module = match name {
        "AsRef" | "AsMut" | "From" | "Into" | "TryFrom" | "TryInto" => "convert",
        "Option" => "option",
        "Result" => "result",
        "Default" => "default",
        "Clone" => "clone",
        "Eq" | "PartialEq" | "Ord" | "PartialOrd" => "cmp",
        "ToOwned" => "borrow",
        "Box" => "boxed",
        "Vec" => "vec",
        "String" | "ToString" => "string",
        "Fn" | "FnMut" | "FnOnce" | "Drop" => "ops",
        "Iterator" | "IntoIterator" | "FromIterator" | "Extend" => "iter",
        "Copy" | "Send" | "Sync" | "Sized" | "Unpin" => "marker",
        _ => return None,
    };
    Some(format!("{LIBRARY}::{module}::{name}"))
}

fn library_children(target: &str) -> Option<Vec<(&'static str, String)>> {
    if target == LIBRARY {
        return Some(
            LIBRARY_MODULES
                .iter()
                .filter(|(name, _)| !name.contains("::"))
                .map(|(name, _)| (*name, qualify(LIBRARY, name)))
                .collect(),
        );
    }
    let module = target.strip_prefix("$lib::")?;
    if module == "cmp::Ordering" {
        return Some(
            ["Less", "Equal", "Greater"]
                .into_iter()
                .map(|name| (name, qualify(target, name)))
                .collect(),
        );
    }
    if module == "io::ErrorKind" {
        return Some(
            crate::types::IO_ERROR_KINDS
                .iter()
                .map(|(name, _)| (*name, qualify(target, name)))
                .collect(),
        );
    }
    LIBRARY_MODULES
        .iter()
        .find(|(name, _)| *name == module)
        .map(|(_, items)| {
            items
                .iter()
                .map(|name| (*name, qualify(target, name)))
                .collect()
        })
}

fn library_path(target: &str, tail: &str) -> Option<String> {
    let mut target = target.to_owned();
    for name in tail.split("::").filter(|part| !part.is_empty()) {
        target = library_children(&target)?
            .into_iter()
            .find(|(child, _)| *child == name)?
            .1;
    }
    Some(target)
}

pub(super) fn library_root(name: &str) -> bool {
    matches!(name, "std" | "core" | "alloc")
}

pub(super) fn flat_library_path(uses: &BTreeMap<String, String>, path: &str) -> Option<String> {
    if let Some(absolute) = path.strip_prefix("::") {
        let (head, tail) = split(absolute);
        return library_root(head)
            .then(|| library_path(LIBRARY, tail))
            .flatten();
    }
    let (head, tail) = split(path);
    let prelude;
    let root = if let Some(root) = uses.get(head) {
        root
    } else if library_root(head) {
        LIBRARY
    } else if matches!(head, "serde" | "thiserror") {
        prelude = qualify(LIBRARY, head);
        &prelude
    } else {
        prelude = library_prelude(head)?;
        &prelude
    };
    library_path(root, tail)
}

pub(super) fn flat_library_uses(items: &[(&str, &syn::ItemUse)]) -> BTreeMap<String, String> {
    let mut uses = BTreeMap::new();
    let mut leaves = Vec::new();
    for (_, item) in items {
        use_leaves(item, &mut leaves);
    }
    loop {
        let mut changed = false;
        leaves.retain(|(path, alias)| {
            let Some(target) = flat_library_path(&uses, path) else {
                return true;
            };
            if let Some(alias) = alias {
                uses.insert(alias.clone(), target);
            } else if let Some(children) = library_children(&target) {
                uses.extend(children.into_iter().map(|(name, path)| (name.into(), path)));
            }
            changed = true;
            false
        });
        if !changed {
            return uses;
        }
    }
}

pub(super) fn qualify(module: &str, item: &str) -> String {
    if item.is_empty() {
        module.into()
    } else {
        owned_name(module, item)
    }
}

impl ModuleScopes {
    fn with_dependencies(dependencies: &[(&str, &str)]) -> Self {
        Self {
            dependencies: dependencies
                .iter()
                .map(|(alias, id)| ((*alias).into(), (*id).into()))
                .collect(),
            ..Self::default()
        }
    }
}

impl SourceTree {
    // Project the module tree after LAMINARIA has applied cfg, includes and
    // supported item macros. The original files and spans stay with lowering.
    pub fn resolver_source(&self) -> String {
        let mut modules = BTreeMap::<&str, proc_macro2::TokenStream>::new();
        for module in &self.files {
            let tokens = modules.entry(&module.name).or_default();
            for item in &module.file.items {
                quote::ToTokens::to_tokens(item, tokens);
            }
        }
        if let Some(scopes) = &self.scopes {
            for (path, (vis, ident)) in scopes.module_declarations.iter().rev() {
                let items = modules.remove(path.as_str());
                modules
                    .entry(parent(path))
                    .or_default()
                    .extend(quote::quote! {
                        #vis mod #ident { #items }
                    });
            }
        }
        let root_attrs = self
            .files
            .iter()
            .find(|module| module.name.is_empty() && module.path == self.root)
            .map(|module| module.file.attrs.as_slice())
            .unwrap_or_default();
        let macros = &self.resolver_macros;
        let items = modules.remove("");
        quote::quote!(#(#root_attrs)* #items #(#macros)*).to_string()
    }

    pub fn flat_inline(
        path: &Path,
        file: syn::File,
        dependencies: &[(&str, &str)],
        preprocess: &mut Preprocessor,
    ) -> Result<Self, Vec<LoweringError>> {
        let mut reader = ModuleReader {
            files: Vec::new(),
            source_files: BTreeMap::new(),
            absent_modules: BTreeSet::new(),
            source_paths: BTreeMap::new(),
            scopes: ModuleScopes::with_dependencies(dependencies),
            ancestors: BTreeSet::new(),
            allow_external: false,
            inspection_errors: None,
        };
        preprocess.set_source_path(path);
        let directory = source_directory(path);
        reader.read_module(String::new(), path, directory, directory, file, preprocess)?;
        preprocess.take_errors()?;
        Ok(Self {
            root: path.to_owned(),
            files: reader.files,
            source_files: reader.source_files,
            absent_modules: reader.absent_modules,
            source_paths: reader.source_paths,
            scopes: Some(Rc::new(reader.scopes)),
            entry_point: false,
            resolution: None,
            resolver_macros: std::mem::take(&mut preprocess.resolver_macros),
        })
    }

    pub fn flat(
        path: &Path,
        mut file: syn::File,
        preprocess: &mut Preprocessor,
    ) -> Result<Self, Vec<LoweringError>> {
        preprocess.set_source_path(path);
        file.items = if preprocess.configured(&mut file.attrs) {
            preprocess.items(file.items)
        } else {
            Vec::new()
        };
        preprocess.take_errors()?;
        Ok(Self {
            root: path.to_owned(),
            files: vec![SourceModule {
                name: String::new(),
                path: path.to_owned(),
                file,
            }],
            source_files: BTreeMap::new(),
            absent_modules: BTreeSet::new(),
            source_paths: BTreeMap::new(),
            scopes: None,
            entry_point: true,
            resolution: None,
            resolver_macros: std::mem::take(&mut preprocess.resolver_macros),
        })
    }

    pub fn read(
        path: &Path,
        dependencies: &[(&str, &str)],
        entry_point: bool,
        preprocess: &mut Preprocessor,
    ) -> Result<Self, Vec<LoweringError>> {
        let (source, _) = Self::read_disk(path, dependencies, entry_point, preprocess, false)?;
        Ok(source)
    }

    pub fn read_disk(
        path: &Path,
        dependencies: &[(&str, &str)],
        entry_point: bool,
        preprocess: &mut Preprocessor,
        inspect: bool,
    ) -> Result<(Self, Vec<LoweringError>), Vec<LoweringError>> {
        let mut reader = ModuleReader {
            files: Vec::new(),
            source_files: BTreeMap::new(),
            absent_modules: BTreeSet::new(),
            source_paths: BTreeMap::new(),
            scopes: ModuleScopes::with_dependencies(dependencies),
            ancestors: BTreeSet::new(),
            allow_external: true,
            inspection_errors: inspect.then(Vec::new),
        };
        let result = reader.read(String::new(), path, source_directory(path), preprocess);
        reader.check(result)?;
        reader.check(preprocess.take_errors())?;
        Ok((
            Self {
                root: path.to_owned(),
                files: reader.files,
                source_files: reader.source_files,
                absent_modules: reader.absent_modules,
                source_paths: reader.source_paths,
                scopes: Some(Rc::new(reader.scopes)),
                entry_point,
                resolution: None,
                resolver_macros: std::mem::take(&mut preprocess.resolver_macros),
            },
            reader.inspection_errors.unwrap_or_default(),
        ))
    }
}

fn module_error(path: &Path, detail: String, span: Span) -> Vec<LoweringError> {
    vec![LoweringError::ParseError {
        detail: format!("{}: {detail}", path.display()),
        span: to_provenance(path, span).span,
    }]
}

fn source_directory(path: &Path) -> &Path {
    path.parent().unwrap_or_else(|| Path::new("."))
}

fn module_path(
    item: &mut syn::ItemMod,
    declaring_file: &Path,
) -> Result<Option<PathBuf>, Vec<LoweringError>> {
    let mut result = None;
    for attr in item
        .attrs
        .iter()
        .filter(|attr| attr.path().is_ident("path"))
    {
        let invalid = || {
            module_error(
                declaring_file,
                format!(
                    "invalid #[path] for module '{}': expected one non-empty string",
                    item.ident
                ),
                attr.span(),
            )
        };
        let syn::Meta::NameValue(pair) = &attr.meta else {
            return Err(invalid());
        };
        let SynExpr::Lit(syn::ExprLit {
            lit: Lit::Str(value),
            ..
        }) = &pair.value
        else {
            return Err(invalid());
        };
        let value = value.value();
        if value.is_empty() || value.contains('\0') || result.is_some() {
            return Err(invalid());
        }
        result = Some(PathBuf::from(value));
    }
    item.attrs.retain(|attr| !attr.path().is_ident("path"));
    Ok(result)
}

struct ModuleReader {
    files: Vec<SourceModule>,
    source_files: BTreeMap<PathBuf, [u8; 32]>,
    absent_modules: BTreeSet<PathBuf>,
    source_paths: BTreeMap<PathBuf, PathBuf>,
    scopes: ModuleScopes,
    ancestors: BTreeSet<PathBuf>,
    allow_external: bool,
    inspection_errors: Option<Vec<LoweringError>>,
}

impl ModuleReader {
    fn check(&mut self, result: Result<(), Vec<LoweringError>>) -> Result<(), Vec<LoweringError>> {
        match (&mut self.inspection_errors, result) {
            (Some(diagnostics), Err(errors)) => {
                diagnostics.extend(errors);
                Ok(())
            }
            (_, result) => result,
        }
    }

    fn read(
        &mut self,
        name: String,
        path: &Path,
        directory: &Path,
        preprocess: &mut Preprocessor,
    ) -> Result<(), Vec<LoweringError>> {
        let canonical = path
            .canonicalize()
            .map_err(|error| module_error(path, error.to_string(), Span::call_site()))?;
        if !preprocess.can_read(&canonical) {
            return Err(module_error(
                path,
                "path is outside the compiler input roots".into(),
                Span::call_site(),
            ));
        }
        self.source_paths.insert(path.to_owned(), canonical.clone());
        if !self.ancestors.insert(canonical.clone()) {
            return Err(module_error(
                path,
                "recursive module file".into(),
                Span::call_site(),
            ));
        }
        let result = (|| {
            let source = std::fs::read_to_string(&canonical)
                .map_err(|error| module_error(path, error.to_string(), Span::call_site()))?;
            use sha2::{Digest, Sha256};
            self.source_files
                .insert(path.to_owned(), Sha256::digest(source.as_bytes()).into());
            let file = syn::parse_file(&source)
                .map_err(|error| module_error(path, error.to_string(), error.span()))?;
            preprocess.set_source_path(path);
            self.read_module(
                name,
                path,
                directory,
                source_directory(path),
                file,
                preprocess,
            )
        })();
        self.ancestors.remove(&canonical);
        result
    }

    fn read_module(
        &mut self,
        name: String,
        path: &Path,
        directory: &Path,
        attribute_directory: &Path,
        mut file: syn::File,
        preprocess: &mut Preprocessor,
    ) -> Result<(), Vec<LoweringError>> {
        if !preprocess.configured(&mut file.attrs) {
            file.items.clear();
        }
        let mut errors = Vec::new();
        reject_unsupported_attrs(&file.attrs, &mut errors);
        if !errors.is_empty() {
            self.check(Err(errors))?;
        }
        for raw in std::mem::take(&mut file.items) {
            let items = preprocess.item(raw);
            self.check(preprocess.take_errors())?;
            for (item, origin) in items {
                let result = self.read_item(
                    &name,
                    path,
                    directory,
                    attribute_directory,
                    &mut file,
                    item,
                    origin,
                    preprocess,
                );
                self.check(result)?;
            }
        }
        self.files.push(SourceModule {
            name,
            path: path.to_owned(),
            file,
        });
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn read_item(
        &mut self,
        name: &str,
        path: &Path,
        directory: &Path,
        attribute_directory: &Path,
        file: &mut syn::File,
        item: Item,
        origin: PathBuf,
        preprocess: &mut Preprocessor,
    ) -> Result<(), Vec<LoweringError>> {
        use Namespace::{Type, Value};
        let declaration = match &item {
            Item::Mod(item) => Some((&item.ident, &item.vis, &[Type][..])),
            Item::Fn(item) => Some((&item.sig.ident, &item.vis, &[Value][..])),
            Item::Struct(item) => Some((
                &item.ident,
                &item.vis,
                if matches!(item.fields, syn::Fields::Named(_)) {
                    &[Type][..]
                } else {
                    &[Type, Value][..]
                },
            )),
            Item::Enum(item) => Some((&item.ident, &item.vis, &[Type][..])),
            Item::Trait(item) => Some((&item.ident, &item.vis, &[Type][..])),
            Item::Const(item) if item.ident != "_" => Some((&item.ident, &item.vis, &[Value][..])),
            Item::Static(item) => Some((&item.ident, &item.vis, &[Value][..])),
            Item::Type(item) => Some((&item.ident, &item.vis, &[Type][..])),
            _ => None,
        };
        if let Some((ident, visibility, namespaces)) = declaration {
            for &namespace in namespaces {
                self.scopes.declare(name, ident, visibility, namespace)?;
            }
        }
        if let Item::ForeignMod(item) = &item {
            for member in &item.items {
                if let syn::ForeignItem::Fn(function) = member {
                    self.scopes
                        .declare(name, &function.sig.ident, &function.vis, Value)?;
                }
            }
        }
        let Item::Mod(mut item) = item else {
            if origin == path {
                file.items.push(item);
            } else {
                self.files.push(SourceModule {
                    name: name.to_owned(),
                    path: origin,
                    file: syn::File {
                        shebang: None,
                        attrs: Vec::new(),
                        items: vec![item],
                    },
                });
            }
            return Ok(());
        };
        let (module_directory, attribute_directory) = if origin == path {
            (directory, attribute_directory)
        } else {
            let included_directory = source_directory(&origin);
            (included_directory, included_directory)
        };
        let custom_path =
            module_path(&mut item, &origin)?.map(|relative| attribute_directory.join(relative));
        let mut errors = Vec::new();
        reject_unsupported_attrs(&item.attrs, &mut errors);
        if !errors.is_empty() {
            return Err(errors);
        }
        let child = item.ident.to_string();
        let module = qualify(name, &child);
        self.scopes.modules.insert(module.clone());
        self.scopes
            .module_declarations
            .insert(module.clone(), (item.vis.clone(), item.ident.clone()));
        let child_directory = module_directory.join(child.strip_prefix("r#").unwrap_or(&child));
        let macro_use = item
            .attrs
            .iter()
            .any(|attr| attr.path().is_ident("macro_use"));
        let from_include = origin != path;
        if from_include && !self.ancestors.insert(origin.clone()) {
            return Err(module_error(
                &origin,
                "recursive include!".into(),
                item.span(),
            ));
        }
        let scope = preprocess.enter_module(macro_use);
        let result = (|| {
            if let Some((_, items)) = item.content {
                let child_directory = custom_path.unwrap_or(child_directory);
                preprocess.set_source_path(&origin);
                self.read_module(
                    module,
                    &origin,
                    &child_directory,
                    &child_directory,
                    syn::File {
                        shebang: None,
                        attrs: item.attrs,
                        items,
                    },
                    preprocess,
                )
            } else if !self.allow_external {
                Err(module_error(
                    &origin,
                    format!("external module '{child}' requires a disk source graph"),
                    item.span(),
                ))
            } else if let Some(custom_path) = custom_path {
                self.read(
                    module,
                    &custom_path,
                    source_directory(&custom_path),
                    preprocess,
                )
            } else {
                let sibling = child_directory.with_extension("rs");
                let nested = child_directory.join("mod.rs");
                let child_path = match (file_exists(&sibling)?, file_exists(&nested)?) {
                    (true, false) => {
                        self.absent_modules.insert(nested);
                        sibling
                    }
                    (false, true) => {
                        self.absent_modules.insert(sibling);
                        nested
                    }
                    (true, true) => {
                        return Err(module_error(
                            &origin,
                            format!(
                                "ambiguous module '{module}' at {} and {}",
                                sibling.display(),
                                nested.display()
                            ),
                            item.span(),
                        ));
                    }
                    (false, false) => {
                        return Err(module_error(
                            &origin,
                            format!(
                                "missing module '{module}' at {} or {}",
                                sibling.display(),
                                nested.display()
                            ),
                            item.span(),
                        ));
                    }
                };
                self.read(module, &child_path, &child_directory, preprocess)
            }
        })();
        if from_include {
            self.ancestors.remove(&origin);
        }
        preprocess.leave_module(scope);
        preprocess.set_source_path(path);
        result
    }
}

fn file_exists(path: &Path) -> Result<bool, Vec<LoweringError>> {
    match std::fs::metadata(path) {
        Ok(metadata) => Ok(metadata.is_file()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(module_error(path, error.to_string(), Span::call_site())),
    }
}

fn split(path: &str) -> (&str, &str) {
    path.split_once("::").unwrap_or((path, ""))
}

pub(super) fn parent(path: &str) -> &str {
    path.rsplit_once("::").map_or("", |(parent, _)| parent)
}

fn within(module: &str, ancestor: &str) -> bool {
    ancestor.is_empty()
        || module == ancestor
        || module
            .strip_prefix(ancestor)
            .is_some_and(|suffix| suffix.starts_with("::"))
}

pub(super) fn access(
    visibility: &syn::Visibility,
    module: &str,
) -> Result<Access, Vec<LoweringError>> {
    match visibility {
        syn::Visibility::Public(_) => Ok(Access::Public),
        syn::Visibility::Inherited => Ok(Access::Within(module.into())),
        syn::Visibility::Restricted(restriction) => {
            let invalid = || {
                vec![unsupported_shape(
                "restricted visibility must name an ancestor module using crate, self, or super",
                visibility.span(),
            )]
            };
            if restriction.path.leading_colon.is_some()
                || restriction
                    .path
                    .segments
                    .iter()
                    .any(|part| !part.arguments.is_empty())
            {
                return Err(invalid());
            }
            let mut segments = restriction
                .path
                .segments
                .iter()
                .map(|part| part.ident.to_string())
                .peekable();
            let mut scope = match segments.next().as_deref() {
                Some("crate") => "",
                Some("self") => module,
                Some("super") if !module.is_empty() => {
                    let mut scope = parent(module);
                    while segments.next_if(|part| part == "super").is_some() {
                        if scope.is_empty() {
                            return Err(invalid());
                        }
                        scope = parent(scope);
                    }
                    scope
                }
                _ => return Err(invalid()),
            }
            .to_owned();
            for segment in segments {
                scope = qualify(&scope, &segment);
            }
            if !within(module, &scope) {
                return Err(invalid());
            }
            Ok(Access::Within(scope))
        }
    }
}

impl Access {
    pub fn allows(&self, module: &str) -> bool {
        match self {
            Self::Public => true,
            Self::Within(ancestor) => within(module, ancestor),
        }
    }

    fn permits_reexport(&self, visibility: &Self) -> bool {
        match (self, visibility) {
            (Self::Public, _) => true,
            (Self::Within(allowed), Self::Within(requested)) => within(requested, allowed),
            _ => false,
        }
    }
}

/// The resolver and its owned A6 name projection are shared across the closure.
pub(super) struct ResolvedCrates {
    resolution: ra::Resolution,
    import_errors: BTreeMap<String, Vec<String>>,
    exports: BTreeMap<DefinitionPath, Vec<ra::Export>>,
    ambiguous: BTreeMap<DefinitionPath, Vec<(String, ra::Namespace)>>,
}

impl ResolvedCrates {
    pub fn into_lowering(mut self) -> (Rc<Self>, ra::DeriveOutputs) {
        let outputs = self.resolution.project_derives();
        (Rc::new(self), outputs)
    }

    pub fn new(
        inputs: &[ra::CrateInput<'_>],
        derives: &BTreeMap<&str, RustDeriveCrate>,
    ) -> Result<Self, Vec<LoweringError>> {
        let resolution = ra::Resolution::for_sources(inputs, derives)
            .map_err(|error| vec![unsupported_shape(error, Span::call_site())])?;
        let mut import_errors = BTreeMap::<_, Vec<_>>::new();
        for diagnostic in resolution
            .import_diagnostics()
            .into_iter()
            .chain(resolution.derives_diagnostics())
        {
            if let ra::DiagnosticSite::Module(path) = diagnostic.site {
                if let Some(unit) = path.crate_key {
                    import_errors
                        .entry(unit)
                        .or_default()
                        .push(diagnostic.message);
                }
            }
        }
        let (exports, ambiguous) = resolution.exports();
        let mut by_module = BTreeMap::<_, Vec<_>>::new();
        for row in ambiguous {
            by_module
                .entry(row.module)
                .or_default()
                .push((row.name, row.namespace));
        }
        Ok(Self {
            resolution,
            import_errors,
            exports,
            ambiguous: by_module,
        })
    }

    pub fn import_errors(&self, unit: &str) -> impl Iterator<Item = LoweringError> + '_ {
        self.import_errors
            .get(unit)
            .into_iter()
            .flatten()
            .map(|message| unsupported_shape(message.clone(), Span::call_site()))
    }

    pub fn path(
        &self,
        unit: &str,
        module: &str,
        spelling: &str,
        span: Span,
        namespace: Namespace,
    ) -> Result<Option<String>, Vec<LoweringError>> {
        let namespace = match namespace {
            Namespace::Type => ra::Namespace::Type,
            Namespace::Value => ra::Namespace::Value,
        };
        self.resolution
            .lookup(unit, module, spelling, namespace)
            .map(|path| path.map(|path| canonical(&path)))
            .map_err(|error| vec![unsupported_shape(error.message(spelling), span)])
    }

    fn imports_macro(&self, unit: &str, module: &str, path: &str) -> bool {
        matches!(
            self.resolution
                .lookup(unit, module, path, ra::Namespace::Macro),
            Ok(Some(_))
        )
    }

    pub fn native_derive(
        &self,
        unit: &str,
        module: &str,
        name: &str,
        span: Span,
    ) -> Result<Option<String>, Vec<LoweringError>> {
        self.resolution
            .native_derive(unit, module, name)
            .map(|target| target.and_then(|path| path.segments.into_iter().last()))
            .map_err(|error| vec![unsupported_shape(error.message(name), span)])
    }

    pub fn exported(&self, unit: &str, legacy: ExternalNames) -> ExternalNames {
        let mut names = ExternalNames::default();
        let mut pending = vec![DefinitionPath {
            crate_key: Some(unit.into()),
            segments: Vec::new(),
        }];
        while let Some(module) = pending.pop() {
            let canonical_module = canonical(&module);
            if !names.exported_modules.insert(canonical_module.clone()) {
                continue;
            }
            for row in self.exports.get(&module).into_iter().flatten() {
                let bindings = match row.namespace {
                    ra::Namespace::Type => &mut names.exports,
                    ra::Namespace::Value => &mut names.value_exports,
                    ra::Namespace::Macro => continue,
                };
                bindings.insert(
                    qualify(&canonical_module, &row.name),
                    canonical(&row.target),
                );
                if row.kind == ra::ItemKind::Module {
                    pending.push(row.target.clone());
                }
            }
            for (name, namespace) in self.ambiguous.get(&module).into_iter().flatten() {
                let ambiguous = match namespace {
                    ra::Namespace::Type => &mut names.ambiguous_type_exports,
                    ra::Namespace::Value => &mut names.ambiguous_value_exports,
                    ra::Namespace::Macro => continue,
                };
                ambiguous.insert(qualify(&canonical_module, name));
            }
        }
        // The owned library catalogue supplies names while this lane has no sysroot.
        for (bindings, supplement) in [
            (&mut names.exports, legacy.exports),
            (&mut names.value_exports, legacy.value_exports),
        ] {
            for (key, target) in supplement {
                if target == LIBRARY || target.starts_with("$lib::") {
                    bindings.entry(key).or_insert(target);
                }
            }
        }
        names
    }
}

fn canonical(path: &DefinitionPath) -> String {
    qualify(
        path.crate_key.as_deref().unwrap_or_default(),
        &path.segments.join("::"),
    )
}

impl ExternalNames {
    fn bindings(&self, namespace: Namespace) -> &BTreeMap<String, String> {
        match namespace {
            Namespace::Type => &self.exports,
            Namespace::Value => &self.value_exports,
        }
    }

    fn ambiguities(&self, namespace: Namespace) -> &BTreeSet<String> {
        match namespace {
            Namespace::Type => &self.ambiguous_type_exports,
            Namespace::Value => &self.ambiguous_value_exports,
        }
    }
}

impl From<&PublicInterface> for ExternalNames {
    fn from(interface: &PublicInterface) -> Self {
        Self {
            exports: interface.exports.clone(),
            value_exports: interface.value_exports.clone(),
            ambiguous_type_exports: interface.ambiguous_type_exports.clone(),
            ambiguous_value_exports: interface.ambiguous_value_exports.clone(),
            exported_modules: interface.exported_modules.clone(),
        }
    }
}

impl ModuleScopes {
    fn bindings(&self, namespace: Namespace) -> &Bindings {
        match namespace {
            Namespace::Type => &self.types,
            Namespace::Value => &self.values,
        }
    }

    fn bindings_mut(&mut self, namespace: Namespace) -> &mut Bindings {
        match namespace {
            Namespace::Type => &mut self.types,
            Namespace::Value => &mut self.values,
        }
    }

    fn declare(
        &mut self,
        module: &str,
        ident: &syn::Ident,
        visibility: &syn::Visibility,
        namespace: Namespace,
    ) -> Result<(), Vec<LoweringError>> {
        let id = qualify(module, &ident.to_string());
        let declarations = &mut self.bindings_mut(namespace).declarations;
        if declarations.contains_key(&id) {
            return Err(vec![unsupported_shape(
                format!("duplicate declaration '{id}'"),
                ident.span(),
            )]);
        }
        declarations.insert(id, access(visibility, module)?);
        Ok(())
    }

    pub fn exported(&self, unit: &str, imports: &ExternalNames) -> ExternalNames {
        let mut public = ExternalNames::default();
        let mut pending = BTreeSet::from([unit.to_owned()]);
        while let Some(module) = pending.pop_first() {
            if !public.exported_modules.insert(module.clone()) {
                continue;
            }
            for namespace in Namespace::ALL {
                let mut children = BTreeMap::new();
                for (alias, target) in
                    self.children(unit, &module, imports, &module, &Access::Public, namespace)
                {
                    children
                        .entry(alias)
                        .and_modify(|current| {
                            if *current != target {
                                *current = None;
                            }
                        })
                        .or_insert(target);
                }
                for (alias, target) in children {
                    let key = qualify(&module, &alias);
                    let Some(target) = target else {
                        match namespace {
                            Namespace::Type => &mut public.ambiguous_type_exports,
                            Namespace::Value => &mut public.ambiguous_value_exports,
                        }
                        .insert(key);
                        continue;
                    };
                    let bindings = match namespace {
                        Namespace::Type => {
                            if self.is_module(unit, imports, &target) {
                                pending.insert(target.clone());
                            }
                            &mut public.exports
                        }
                        Namespace::Value => &mut public.value_exports,
                    };
                    bindings.insert(key, target);
                }
            }
        }
        public
    }

    pub fn aliases<'a>(&'a self, module: &'a str) -> impl Iterator<Item = &'a String> + 'a {
        self.types
            .imports
            .iter()
            .filter(move |(path, _)| parent(path) == module)
            .map(|(_, binding)| &binding.target)
            .chain(
                self.types
                    .globs
                    .iter()
                    .filter(move |(path, _)| parent(path) == module)
                    .flat_map(|(_, targets)| targets.keys().flatten()),
            )
            .chain(self.anonymous_uses.get(module).into_iter().flatten())
    }

    pub fn public(&self, mut module: &str) -> bool {
        while !module.is_empty() {
            if !matches!(self.types.declarations.get(module), Some(Access::Public)) {
                return false;
            }
            module = parent(module);
        }
        true
    }

    fn local<'a>(&self, unit: &str, target: &'a str) -> Option<&'a str> {
        if unit.is_empty()
            && (self.types.declarations.contains_key(target)
                || self.values.declarations.contains_key(target))
        {
            Some(target)
        } else if target == unit {
            Some("")
        } else {
            target
                .split_once("::")
                .filter(|(owner, _)| *owner == unit)
                .map(|(_, local)| local)
        }
    }

    pub fn path(
        &self,
        unit: &str,
        module: &str,
        imports: &ExternalNames,
        path: &str,
        span: Span,
        namespace: Namespace,
    ) -> Result<String, Vec<LoweringError>> {
        self.binding(unit, module, imports, path, span, namespace)
            .or_else(|error| {
                // Owned prelude values and associated items may be catalogued
                // with their library type.
                if namespace == Namespace::Value && matches!(error, PathError::Unresolved(_)) {
                    match self.binding(unit, module, imports, path, span, Namespace::Type) {
                        Ok(binding) if binding.target.starts_with("$lib::") => return Ok(binding),
                        _ => {}
                    }
                }
                Err(error)
            })
            .map(|binding| binding.target)
            .map_err(Into::into)
    }

    #[allow(clippy::too_many_arguments)]
    fn binding(
        &self,
        unit: &str,
        module: &str,
        imports: &ExternalNames,
        spelling: &str,
        span: Span,
        namespace: Namespace,
    ) -> Result<ResolvedPath, PathError> {
        let absolute = spelling.starts_with("::");
        let path = spelling.strip_prefix("::").unwrap_or(spelling);
        let (head, tail) = split(path);
        let bindings = self.bindings(if tail.is_empty() {
            namespace
        } else {
            Namespace::Type
        });
        let local = qualify(module, head);
        let (root, rest) = match head {
            "crate" if !absolute => (unit.to_owned(), tail),
            "self" if !absolute => (qualify(unit, module), tail),
            "super" if !absolute => {
                let mut scope = module;
                let mut rest = path;
                while let ("super", tail) = split(rest) {
                    if scope.is_empty() {
                        return Err(PathError::Unresolved(unsupported_shape(
                            "super above crate root",
                            span,
                        )));
                    }
                    scope = parent(scope);
                    rest = tail;
                }
                (qualify(unit, scope), rest)
            }
            _ if !absolute
                && (bindings.declarations.contains_key(&local)
                    || bindings.imports.contains_key(&local)
                    || bindings.globs.contains_key(&local)) =>
            {
                (qualify(unit, module), path)
            }
            _ => match self.dependencies.get(head) {
                Some(dep) => (dep.clone(), tail),
                None if matches!(head, "serde" | "thiserror") => (qualify(LIBRARY, head), tail),
                None if library_root(head)
                    && (tail.is_empty() || library_path(LIBRARY, split(tail).0).is_some()) =>
                {
                    (LIBRARY.into(), tail)
                }
                None => {
                    let prelude = (!absolute)
                        .then(|| library_prelude(head))
                        .flatten()
                        .ok_or_else(|| {
                            PathError::Unresolved(unsupported_shape(
                                format!("unknown name '{spelling}' in module '{module}'"),
                                span,
                            ))
                        })?;
                    (prelude, tail)
                }
            },
        };
        let mut target = root;
        let mut visibility = self
            .local(unit, &target)
            .and_then(|path| self.types.declarations.get(path))
            .cloned()
            .unwrap_or(Access::Public);
        let mut segments = rest
            .split("::")
            .filter(|segment| !segment.is_empty())
            .peekable();
        while let Some(segment) = segments.next() {
            let namespace = if segments.peek().is_none() {
                namespace
            } else {
                Namespace::Type
            };
            let next = qualify(&target, segment);
            if target == LIBRARY || target.starts_with("$lib::") {
                if let Some(resolved) = library_path(&target, segment) {
                    target = resolved;
                    visibility = Access::Public;
                    continue;
                }
            } else if let Some(local) = self.local(unit, &target) {
                if !self.modules.contains(local) && !local.is_empty() {
                    target = next;
                    continue;
                }
                let key = qualify(local, segment);
                let bindings = self.bindings(namespace);
                if let Some(binding) = bindings.imports.get(&key) {
                    if binding.access.allows(module) {
                        target.clone_from(&binding.target);
                        visibility = binding.access.clone();
                        continue;
                    }
                } else if let Some(access) = bindings.declarations.get(&key) {
                    if access.allows(module) {
                        target = next;
                        visibility = access.clone();
                        continue;
                    }
                } else if let Some(candidates) = bindings.globs.get(&key) {
                    let mut visible = candidates
                        .iter()
                        .filter(|(_, access)| access.allows(module));
                    match visible.next() {
                        Some((Some(candidate), access)) if visible.next().is_none() => {
                            target.clone_from(candidate);
                            visibility = access.clone();
                            continue;
                        }
                        Some(_) => return Err(PathError::ambiguous(spelling, span)),
                        None => {}
                    }
                }
            } else if let Some(export) = imports.bindings(namespace).get(&next) {
                target.clone_from(export);
                visibility = Access::Public;
                continue;
            } else if imports.ambiguities(namespace).contains(&next) {
                return Err(PathError::ambiguous(spelling, span));
            } else if imports.exports.values().any(|id| id == &target)
                && !imports.exported_modules.contains(&target)
            {
                // Associated items and enum variants are resolved by the
                // type/value lookup after resolving their named receiver.
                target = next;
                continue;
            }
            return Err(PathError::Unresolved(unsupported_shape(
                format!("unknown or private item '{spelling}'"),
                span,
            )));
        }
        Ok(ResolvedPath {
            target,
            access: visibility,
        })
    }

    pub fn is_module(&self, unit: &str, imports: &ExternalNames, target: &str) -> bool {
        if target == LIBRARY
            || LIBRARY_MODULES
                .iter()
                .any(|(name, _)| !name.contains("::") && qualify(LIBRARY, name) == target)
            || matches!(
                target,
                "$lib::sync::atomic"
                    | "$lib::arch::x86"
                    | "$lib::arch::x86_64"
                    | "$lib::arch::aarch64"
            )
        {
            true
        } else if let Some(local) = self.local(unit, target) {
            local.is_empty() || self.modules.contains(local)
        } else {
            self.dependencies.values().any(|dep| dep == target)
                || imports.exported_modules.contains(target)
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn children(
        &self,
        unit: &str,
        module: &str,
        imports: &ExternalNames,
        target: &str,
        visibility: &Access,
        namespace: Namespace,
    ) -> Vec<(String, Option<String>)> {
        let permits =
            |access: &Access| access.allows(module) && access.permits_reexport(visibility);
        if let Some(children) = library_children(target) {
            if namespace == Namespace::Value {
                return Vec::new();
            }
            children
                .into_iter()
                .map(|(name, id)| (name.into(), Some(id)))
                .collect()
        } else if let Some(local) = self.local(unit, target) {
            let bindings = self.bindings(namespace);
            bindings
                .declarations
                .iter()
                .filter(|(path, access)| parent(path) == local && permits(access))
                .map(|(path, _)| (short_name(path).into(), Some(qualify(unit, path))))
                .chain(
                    bindings
                        .imports
                        .iter()
                        .filter(|(path, binding)| parent(path) == local && permits(&binding.access))
                        .map(|(path, binding)| {
                            (short_name(path).into(), Some(binding.target.clone()))
                        }),
                )
                .chain(
                    bindings
                        .globs
                        .iter()
                        .filter(|(path, _)| parent(path) == local)
                        .flat_map(|(path, candidates)| {
                            candidates
                                .iter()
                                .filter(|(_, access)| permits(access))
                                .map(|(target, _)| (short_name(path).into(), target.clone()))
                        }),
                )
                .collect()
        } else {
            imports
                .bindings(namespace)
                .iter()
                .filter(|(path, _)| parent(path) == target)
                .map(|(path, id)| (short_name(path).into(), Some(id.clone())))
                .chain(
                    imports
                        .ambiguities(namespace)
                        .iter()
                        .filter(|path| parent(path) == target)
                        .map(|path| (short_name(path).into(), None)),
                )
                .collect()
        }
    }

    pub fn add_uses(
        &mut self,
        unit: &str,
        imports: &ExternalNames,
        items: Vec<(&str, &syn::ItemUse)>,
        resolution: Option<&ResolvedCrates>,
    ) -> Vec<LoweringError> {
        let mut pending = Vec::new();
        let mut diagnostics = Vec::new();
        for (module, item) in items {
            let mut errors = Vec::new();
            reject_unsupported_attrs(&item.attrs, &mut errors);
            let visibility = match access(&item.vis, module) {
                Ok(visibility) => visibility,
                Err(errors) => {
                    diagnostics.extend(errors);
                    continue;
                }
            };
            if !errors.is_empty() {
                diagnostics.extend(errors);
                continue;
            }
            let mut leaves = Vec::new();
            use_leaves(item, &mut leaves);
            for (path, alias) in leaves {
                pending.push(Import {
                    module,
                    path,
                    alias,
                    visibility: visibility.clone(),
                    span: item.span(),
                });
            }
        }

        if pending.is_empty() {
            return diagnostics;
        }
        // Resolve each import against the same scope snapshot. Rebuild the
        // glob closure from the new explicit bindings so a provisional glob
        // target cannot survive a later shadow, even in a glob cycle.
        let declarations = self.clone();
        let mut seen = Vec::new();
        loop {
            let mut next = declarations.clone();
            let mut globs = Vec::new();
            let mut errors = Vec::new();
            for import in &pending {
                match self.bind_import(unit, imports, import, &mut next, resolution) {
                    Ok(Some(target)) => globs.push((import, target)),
                    Ok(None) => {}
                    Err(error) => errors.extend(error),
                }
            }
            next.expand_globs(unit, imports, &globs);
            if next == *self {
                diagnostics.extend(errors);
                return diagnostics;
            }
            if seen.contains(&next) {
                diagnostics.extend(errors);
                diagnostics.push(unsupported_shape(
                    "cyclic import resolution",
                    pending[0].span,
                ));
                return diagnostics;
            }
            seen.push(std::mem::replace(self, next));
        }
    }

    fn bind_import(
        &self,
        unit: &str,
        imports: &ExternalNames,
        import: &Import,
        next: &mut Self,
        resolution: Option<&ResolvedCrates>,
    ) -> Result<Option<String>, Vec<LoweringError>> {
        let resolved = |namespace| match resolution {
            Some(resolution) => {
                resolution.path(unit, import.module, &import.path, import.span, namespace)
            }
            None => Ok(None),
        };
        let lookup = |namespace| {
            self.binding(
                unit,
                import.module,
                imports,
                &import.path,
                import.span,
                namespace,
            )
        };
        if let Some(alias) = &import.alias {
            let mut found = false;
            let mut lookup_error = None;
            for namespace in Namespace::ALL {
                match resolved(namespace) {
                    Ok(Some(target)) => {
                        next.bind_explicit(namespace, alias, target, import)?;
                        found = true;
                        continue;
                    }
                    Ok(None) => {}
                    Err(mut errors) => {
                        lookup_error = errors.pop();
                        continue;
                    }
                }
                let binding = match lookup(namespace) {
                    Ok(binding) => binding,
                    Err(PathError::Unresolved(error)) => {
                        lookup_error.get_or_insert(error);
                        continue;
                    }
                    Err(error @ PathError::Ambiguous(_)) => return Err(error.into()),
                };
                let target = &binding.target;
                let exists = match self.local(unit, target) {
                    Some(id) => self.bindings(namespace).declarations.contains_key(id),
                    None => imports.bindings(namespace).values().any(|id| id == target),
                } || (namespace == Namespace::Type
                    && (self.is_module(unit, imports, target) || target.starts_with("$lib::")));
                if !exists {
                    continue;
                }
                if !binding.access.permits_reexport(&import.visibility) {
                    return Err(vec![unsupported_shape(
                        format!("cannot re-export restricted item '{target}'"),
                        import.span,
                    )]);
                }
                found = true;
                next.bind_explicit(namespace, alias, binding.target, import)?;
            }
            if !found
                && !resolution.is_some_and(|ra| ra.imports_macro(unit, import.module, &import.path))
            {
                return Err(vec![lookup_error.unwrap_or_else(|| {
                    unsupported_shape(
                        format!("unknown or private import '{}'", import.path),
                        import.span,
                    )
                })]);
            }
            Ok(None)
        } else {
            if let Some(target) = resolved(Namespace::Type)? {
                // RA also supports enum globs. Only module globs feed the
                // compatibility tables used by the library catalogue.
                return Ok(self.is_module(unit, imports, &target).then_some(target));
            }
            let binding = lookup(Namespace::Type)?;
            let target = &binding.target;
            if !self.is_module(unit, imports, target) && library_children(target).is_none() {
                return Err(vec![unsupported_shape(
                    "glob requires a module",
                    import.span,
                )]);
            }
            Ok(Some(binding.target))
        }
    }

    fn bind_explicit(
        &mut self,
        namespace: Namespace,
        alias: &str,
        target: String,
        import: &Import,
    ) -> Result<(), Vec<LoweringError>> {
        if alias == "_" {
            self.anonymous_uses
                .entry(import.module.into())
                .or_default()
                .insert(target);
            return Ok(());
        }
        let key = qualify(import.module, alias);
        let bindings = self.bindings_mut(namespace);
        if bindings.declarations.contains_key(&key) || bindings.imports.contains_key(&key) {
            return Err(vec![unsupported_shape(
                format!("duplicate import '{alias}'"),
                import.span,
            )]);
        }
        bindings.imports.insert(
            key,
            Binding {
                target,
                access: import.visibility.clone(),
            },
        );
        Ok(())
    }

    fn expand_globs(&mut self, unit: &str, imports: &ExternalNames, globs: &[(&Import, String)]) {
        loop {
            let mut changed = false;
            for (import, source) in globs {
                for namespace in Namespace::ALL {
                    let children = self.children(
                        unit,
                        import.module,
                        imports,
                        source,
                        &import.visibility,
                        namespace,
                    );
                    let bindings = self.bindings_mut(namespace);
                    for (alias, target) in children {
                        let key = qualify(import.module, &alias);
                        if bindings.declarations.contains_key(&key)
                            || bindings.imports.contains_key(&key)
                        {
                            continue;
                        }
                        match bindings.globs.entry(key).or_default().entry(target) {
                            Entry::Vacant(entry) => {
                                entry.insert(import.visibility.clone());
                                changed = true;
                            }
                            Entry::Occupied(mut entry)
                                if entry.get() != &import.visibility
                                    && import.visibility.permits_reexport(entry.get()) =>
                            {
                                entry.insert(import.visibility.clone());
                                changed = true;
                            }
                            Entry::Occupied(_) => {}
                        }
                    }
                }
            }
            if !changed {
                return;
            }
        }
    }
}

enum PathError {
    Unresolved(LoweringError),
    Ambiguous(LoweringError),
}

impl PathError {
    fn ambiguous(path: &str, span: Span) -> Self {
        Self::Ambiguous(unsupported_shape(
            format!("ambiguous glob import '{path}'"),
            span,
        ))
    }
}

impl From<PathError> for Vec<LoweringError> {
    fn from(error: PathError) -> Self {
        match error {
            PathError::Unresolved(error) | PathError::Ambiguous(error) => vec![error],
        }
    }
}

struct ResolvedPath {
    target: String,
    access: Access,
}

struct Import<'a> {
    module: &'a str,
    path: String,
    alias: Option<String>,
    visibility: Access,
    span: Span,
}

pub(super) fn use_leaves(item: &syn::ItemUse, leaves: &mut Vec<(String, Option<String>)>) {
    let start = leaves.len();
    flatten(&item.tree, "", leaves);
    if item.leading_colon.is_some() {
        for (path, _) in &mut leaves[start..] {
            path.insert_str(0, "::");
        }
    }
}

fn flatten(tree: &syn::UseTree, prefix: &str, leaves: &mut Vec<(String, Option<String>)>) {
    let leaf = |name: &syn::Ident| {
        if name == "self" {
            prefix.to_owned()
        } else {
            qualify(prefix, &name.to_string())
        }
    };
    match tree {
        syn::UseTree::Path(path) => {
            flatten(
                &path.tree,
                &qualify(prefix, &path.ident.to_string()),
                leaves,
            );
        }
        syn::UseTree::Name(name) => {
            let path = leaf(&name.ident);
            let alias = short_name(&path).to_owned();
            leaves.push((path, Some(alias)));
        }
        syn::UseTree::Rename(rename) => {
            leaves.push((leaf(&rename.ident), Some(rename.rename.to_string())))
        }
        syn::UseTree::Glob(_) => leaves.push((prefix.into(), None)),
        syn::UseTree::Group(group) => {
            for tree in &group.items {
                flatten(tree, prefix, leaves);
            }
        }
    }
}
