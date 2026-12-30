use std::io;
use std::path::PathBuf;
use std::sync::Arc;

use super::preprocess::Preprocessor;
use super::*;

pub(super) struct SourceTree {
    pub root: PathBuf,
    pub files: Vec<SourceModule>,
    pub source_files: BTreeMap<PathBuf, [u8; 32]>,
    pub scopes: Option<Arc<ModuleScopes>>,
    pub entry_point: bool,
}

pub(super) struct SourceModule {
    pub name: String,
    pub path: PathBuf,
    pub file: syn::File,
}

#[derive(Clone, Default)]
pub(super) struct ExternalNames {
    pub exports: BTreeMap<String, String>,
    pub exported_modules: BTreeSet<String>,
}

#[derive(Clone, Default)]
pub(super) struct ModuleScopes {
    access: BTreeMap<String, Access>,
    modules: BTreeSet<String>,
    uses: BTreeMap<String, Binding>,
    pub dependencies: BTreeMap<String, String>,
}

#[derive(Clone)]
pub(super) enum Access {
    Public,
    Within(String),
}

#[derive(Clone)]
struct Binding {
    target: String,
    access: Access,
}

const LIBRARY_MODULES: &[(&str, &[&str])] = &[
    ("collections", &["BTreeMap", "HashMap", "HashSet"]),
    ("cell", &["Cell", "UnsafeCell", "RefCell", "Ref", "RefMut"]),
    (
        "sync",
        &[
            "Arc",
            "Mutex",
            "RwLock",
            "MutexGuard",
            "RwLockReadGuard",
            "RwLockWriteGuard",
        ],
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
    ("mem", &["swap", "replace"]),
    ("convert", &["From", "Into"]),
    ("path", &["Path", "PathBuf"]),
    ("env", &["var", "var_os", "VarError"]),
    (
        "ffi",
        &[
            "OsString",
            "OsStr",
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
    ("ptr", &["null", "null_mut", "copy_nonoverlapping"]),
    ("slice", &["from_raw_parts", "from_raw_parts_mut"]),
    ("process", &["exit"]),
    ("fs", &["File", "read", "write", "remove_file"]),
    ("io", &["Error", "ErrorKind", "Result", "Read", "Write"]),
    ("io::Write", &["write_all", "write_fmt"]),
    ("hash", &["Hash"]),
    ("marker", &["Copy"]),
    ("clone", &["Clone"]),
    ("vec", &["Vec"]),
    ("string", &["String"]),
    ("boxed", &["Box"]),
];
const LIBRARY: &str = "$lib";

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
    let root = uses
        .get(head)
        .map(String::as_str)
        .or_else(|| library_root(head).then_some(LIBRARY))?;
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

pub(super) fn only_library_import(item: &syn::ItemUse, uses: &BTreeMap<String, String>) -> bool {
    let mut leaves = Vec::new();
    use_leaves(item, &mut leaves);
    !leaves.is_empty()
        && leaves
            .iter()
            .all(|(path, _)| flat_library_path(uses, path).is_some())
}

pub(super) fn qualify(module: &str, item: &str) -> String {
    if item.is_empty() {
        module.into()
    } else {
        owned_name(module, item)
    }
}

impl SourceTree {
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
            scopes: None,
            entry_point: true,
        })
    }

    pub fn read(
        path: &Path,
        dependencies: &[(&str, &str)],
        entry_point: bool,
        preprocess: &mut Preprocessor,
    ) -> Result<Self, Vec<LoweringError>> {
        let scopes = ModuleScopes {
            dependencies: dependencies
                .iter()
                .map(|(alias, id)| ((*alias).into(), (*id).into()))
                .collect(),
            ..ModuleScopes::default()
        };
        let mut reader = ModuleReader {
            files: Vec::new(),
            source_files: BTreeMap::new(),
            scopes,
            ancestors: BTreeSet::new(),
        };
        reader.read(String::new(), path, source_directory(path), preprocess)?;
        preprocess.take_errors()?;
        Ok(Self {
            root: path.to_owned(),
            files: reader.files,
            source_files: reader.source_files,
            scopes: Some(Arc::new(reader.scopes)),
            entry_point,
        })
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
    scopes: ModuleScopes,
    ancestors: BTreeSet<PathBuf>,
}

impl ModuleReader {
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
        if !self.ancestors.insert(canonical.clone()) {
            return Err(module_error(
                path,
                "recursive module file".into(),
                Span::call_site(),
            ));
        }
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
        )?;
        self.ancestors.remove(&canonical);
        Ok(())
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
            return Err(errors);
        }
        for raw in std::mem::take(&mut file.items) {
            let items = preprocess.item(raw);
            preprocess.take_errors()?;
            for (item, origin) in items {
                let declaration = match &item {
                    Item::Mod(item) => Some((&item.ident, &item.vis)),
                    Item::Fn(item) => Some((&item.sig.ident, &item.vis)),
                    Item::Struct(item) => Some((&item.ident, &item.vis)),
                    Item::Enum(item) => Some((&item.ident, &item.vis)),
                    Item::Trait(item) => Some((&item.ident, &item.vis)),
                    Item::Const(item) => Some((&item.ident, &item.vis)),
                    Item::Static(item) => Some((&item.ident, &item.vis)),
                    Item::Type(item) => Some((&item.ident, &item.vis)),
                    _ => None,
                };
                if let Some((ident, visibility)) = declaration {
                    let id = qualify(&name, &ident.to_string());
                    if self
                        .scopes
                        .access
                        .insert(id.clone(), access(visibility, &name)?)
                        .is_some()
                    {
                        return Err(vec![unsupported_shape(
                            format!("duplicate declaration '{id}'"),
                            ident.span(),
                        )]);
                    }
                }
                if let Item::ForeignMod(item) = &item {
                    for member in &item.items {
                        if let syn::ForeignItem::Fn(function) = member {
                            let ident = &function.sig.ident;
                            let id = qualify(&name, &ident.to_string());
                            if self
                                .scopes
                                .access
                                .insert(id.clone(), access(&function.vis, &name)?)
                                .is_some()
                            {
                                return Err(vec![unsupported_shape(
                                    format!("duplicate declaration '{id}'"),
                                    ident.span(),
                                )]);
                            }
                        }
                    }
                }
                let Item::Mod(mut item) = item else {
                    if origin == path {
                        file.items.push(item);
                    } else {
                        self.files.push(SourceModule {
                            name: name.clone(),
                            path: origin,
                            file: syn::File {
                                shebang: None,
                                attrs: Vec::new(),
                                items: vec![item],
                            },
                        });
                    }
                    continue;
                };
                let (module_directory, attribute_directory) = if origin == path {
                    (directory, attribute_directory)
                } else {
                    let included_directory = source_directory(&origin);
                    (included_directory, included_directory)
                };
                let custom_path = module_path(&mut item, &origin)?
                    .map(|relative| attribute_directory.join(relative));
                reject_unsupported_attrs(&item.attrs, &mut errors);
                if !errors.is_empty() {
                    return Err(errors);
                }
                let child = item.ident.to_string();
                let module = qualify(&name, &child);
                self.scopes.modules.insert(module.clone());
                let child_directory =
                    module_directory.join(child.strip_prefix("r#").unwrap_or(&child));
                let macro_use = item
                    .attrs
                    .iter()
                    .any(|attr| attr.path().is_ident("macro_use"));
                let scope = preprocess.enter_module(macro_use);
                let from_include = origin != path;
                if from_include && !self.ancestors.insert(origin.clone()) {
                    return Err(module_error(
                        &origin,
                        "recursive include!".into(),
                        item.span(),
                    ));
                }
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
                    )?;
                } else if let Some(custom_path) = custom_path {
                    self.read(
                        module,
                        &custom_path,
                        source_directory(&custom_path),
                        preprocess,
                    )?;
                } else {
                    let sibling = child_directory.with_extension("rs");
                    let nested = child_directory.join("mod.rs");
                    let child_path = match (file_exists(&sibling)?, file_exists(&nested)?) {
                        (true, false) => sibling,
                        (false, true) => nested,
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
                    self.read(module, &child_path, &child_directory, preprocess)?;
                }
                if from_include {
                    self.ancestors.remove(&origin);
                }
                preprocess.leave_module(scope);
                preprocess.set_source_path(path);
            }
        }
        self.files.push(SourceModule {
            name,
            path: path.to_owned(),
            file,
        });
        Ok(())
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

impl ModuleScopes {
    pub fn exported(&self, unit: &str, imports: &ExternalNames) -> ExternalNames {
        let mut public = ExternalNames::default();
        let mut pending = BTreeSet::from([unit.to_owned()]);
        while let Some(module) = pending.pop_first() {
            if !public.exported_modules.insert(module.clone()) {
                continue;
            }
            for (alias, target) in self.children(unit, &module, imports, &module, &Access::Public) {
                if self.is_module(unit, imports, &target) {
                    pending.insert(target.clone());
                }
                public.exports.insert(qualify(&module, &alias), target);
            }
        }
        public
    }

    pub fn aliases<'a>(&'a self, module: &'a str) -> impl Iterator<Item = &'a String> + 'a {
        self.uses
            .iter()
            .filter(move |(path, _)| parent(path) == module)
            .map(|(_, binding)| &binding.target)
    }

    pub fn public(&self, mut module: &str) -> bool {
        while !module.is_empty() {
            if !matches!(self.access.get(module), Some(Access::Public)) {
                return false;
            }
            module = parent(module);
        }
        true
    }

    fn local<'a>(&self, unit: &str, target: &'a str) -> Option<&'a str> {
        if target == unit {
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
    ) -> Result<String, Vec<LoweringError>> {
        self.binding(unit, module, imports, path, span)
            .map(|binding| binding.target)
    }

    fn binding(
        &self,
        unit: &str,
        module: &str,
        imports: &ExternalNames,
        path: &str,
        span: Span,
    ) -> Result<Binding, Vec<LoweringError>> {
        if path.starts_with("::") {
            return flat_library_path(&BTreeMap::new(), path)
                .map(|target| Binding {
                    target,
                    access: Access::Public,
                })
                .ok_or_else(|| {
                    vec![unsupported(
                        "absolute import outside the owned libraries",
                        span,
                    )]
                });
        }
        let (head, tail) = split(path);
        let (root, rest) = match head {
            "crate" => (unit.to_owned(), tail),
            "self" => (qualify(unit, module), tail),
            "super" => {
                let mut scope = module;
                let mut rest = path;
                while let ("super", tail) = split(rest) {
                    if scope.is_empty() {
                        return Err(vec![unsupported_shape("super above crate root", span)]);
                    }
                    scope = parent(scope);
                    rest = tail;
                }
                (qualify(unit, scope), rest)
            }
            _ if self.access.contains_key(&qualify(module, head))
                || self.uses.contains_key(&qualify(module, head)) =>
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
                    return Err(vec![unsupported_shape(
                        format!("unknown name '{path}' in module '{module}'"),
                        span,
                    )])
                }
            },
        };
        let mut target = root;
        let mut visibility = self
            .local(unit, &target)
            .and_then(|path| self.access.get(path))
            .cloned()
            .unwrap_or(Access::Public);
        for segment in rest.split("::").filter(|segment| !segment.is_empty()) {
            let next = qualify(&target, segment);
            if target == LIBRARY || target.starts_with("$lib::") {
                if let Some(resolved) = library_path(&target, segment) {
                    target = resolved;
                    continue;
                }
            } else if let Some(local) = self.local(unit, &target) {
                if !self.modules.contains(local) && !local.is_empty() {
                    target = next;
                    continue;
                }
                let key = qualify(local, segment);
                if let Some(binding) = self.uses.get(&key) {
                    if binding.access.allows(module) {
                        target.clone_from(&binding.target);
                        visibility = binding.access.clone();
                        continue;
                    }
                } else if let Some(access) = self.access.get(&key) {
                    if access.allows(module) {
                        target = next;
                        visibility = access.clone();
                        continue;
                    }
                }
            } else if let Some(export) = imports.exports.get(&next) {
                target.clone_from(export);
                visibility = Access::Public;
                continue;
            } else if imports.exports.values().any(|id| id == &target)
                && !imports.exported_modules.contains(&target)
            {
                // Associated items and enum variants are resolved by the
                // type/value lookup after resolving their named receiver.
                target = next;
                continue;
            }
            return Err(vec![unsupported_shape(
                format!("unknown or private item '{path}'"),
                span,
            )]);
        }
        Ok(Binding {
            target,
            access: visibility,
        })
    }

    pub fn is_module(&self, unit: &str, imports: &ExternalNames, target: &str) -> bool {
        if target == LIBRARY
            || LIBRARY_MODULES
                .iter()
                .any(|(name, _)| !name.contains("::") && qualify(LIBRARY, name) == target)
        {
            true
        } else if let Some(local) = self.local(unit, target) {
            local.is_empty() || self.modules.contains(local)
        } else {
            self.dependencies.values().any(|dep| dep == target)
                || imports.exported_modules.contains(target)
        }
    }

    fn children(
        &self,
        unit: &str,
        module: &str,
        imports: &ExternalNames,
        target: &str,
        visibility: &Access,
    ) -> Vec<(String, String)> {
        let permits =
            |access: &Access| access.allows(module) && access.permits_reexport(visibility);
        if let Some(children) = library_children(target) {
            children
                .into_iter()
                .map(|(name, id)| (name.into(), id))
                .collect()
        } else if let Some(local) = self.local(unit, target) {
            self.access
                .iter()
                .filter(|(path, access)| parent(path) == local && permits(access))
                .map(|(path, _)| (short_name(path).into(), qualify(unit, path)))
                .chain(
                    self.uses
                        .iter()
                        .filter(|(path, binding)| parent(path) == local && permits(&binding.access))
                        .map(|(path, binding)| (short_name(path).into(), binding.target.clone())),
                )
                .collect()
        } else {
            imports
                .exports
                .iter()
                .filter(|(path, _)| parent(path) == target)
                .map(|(path, id)| (short_name(path).into(), id.clone()))
                .collect()
        }
    }

    pub fn add_uses(
        &mut self,
        unit: &str,
        imports: &ExternalNames,
        items: Vec<(&str, &syn::ItemUse)>,
    ) -> Result<(), Vec<LoweringError>> {
        let mut pending = Vec::new();
        for (module, item) in items {
            let mut errors = Vec::new();
            reject_unsupported_attrs(&item.attrs, &mut errors);
            if !errors.is_empty() {
                return Err(errors);
            }
            let visibility = access(&item.vis, module)?;
            let mut leaves = Vec::new();
            use_leaves(item, &mut leaves);
            pending.extend(leaves.into_iter().map(|(path, alias)| Import {
                module,
                path,
                alias,
                visibility: visibility.clone(),
                span: item.span(),
            }));
        }

        // A use can name another use, including names introduced by a
        // glob. Revisit globs as their source modules acquire bindings.
        loop {
            let mut changed = false;
            let mut first_error = None;
            let mut remaining = Vec::new();
            for import in pending {
                let binding =
                    match self.binding(unit, import.module, imports, &import.path, import.span) {
                        Ok(binding) => binding,
                        Err(error) => {
                            first_error.get_or_insert(error);
                            remaining.push(import);
                            continue;
                        }
                    };
                let target = &binding.target;
                let module = self.is_module(unit, imports, target);
                if let Some(alias) = &import.alias {
                    let exists = module
                        || target.starts_with("$lib::")
                        || self.local(unit, target).map_or_else(
                            || imports.exports.values().any(|id| id == target),
                            |id| self.access.contains_key(id),
                        );
                    if !exists {
                        return Err(vec![unsupported_shape(
                            format!("unknown or private import '{}'", import.path),
                            import.span,
                        )]);
                    }
                    if !binding.access.permits_reexport(&import.visibility) {
                        return Err(vec![unsupported_shape(
                            format!("cannot re-export restricted item '{target}'"),
                            import.span,
                        )]);
                    }
                    changed |= self.bind(alias, binding.target, &import, false)?;
                } else {
                    if !module && target != "$lib::cmp::Ordering" {
                        return Err(vec![unsupported_shape(
                            "glob requires a module",
                            import.span,
                        )]);
                    }
                    for (alias, target) in
                        self.children(unit, import.module, imports, target, &import.visibility)
                    {
                        changed |= self.bind(&alias, target, &import, true)?;
                    }
                    remaining.push(import);
                }
            }
            if !changed {
                return first_error.map_or(Ok(()), Err);
            }
            pending = remaining;
        }
    }

    fn bind(
        &mut self,
        alias: &str,
        target: String,
        import: &Import,
        glob: bool,
    ) -> Result<bool, Vec<LoweringError>> {
        let key = qualify(import.module, alias);
        if glob
            && self
                .uses
                .get(&key)
                .is_some_and(|binding| binding.target == target)
        {
            return Ok(false);
        }
        if self.access.contains_key(&key) || self.uses.contains_key(&key) {
            return Err(vec![unsupported_shape(
                format!("ambiguous or duplicate import '{alias}'"),
                import.span,
            )]);
        }
        self.uses.insert(
            key,
            Binding {
                target,
                access: import.visibility.clone(),
            },
        );
        Ok(true)
    }
}

struct Import<'a> {
    module: &'a str,
    path: String,
    alias: Option<String>,
    visibility: Access,
    span: Span,
}

fn use_leaves(item: &syn::ItemUse, leaves: &mut Vec<(String, Option<String>)>) {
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
