use std::io;
use std::path::PathBuf;
use std::sync::Arc;

use super::preprocess::Preprocessor;
use super::*;

pub(super) struct SourceTree {
    pub root: PathBuf,
    pub files: Vec<SourceModule>,
    pub scopes: Option<Arc<ModuleScopes>>,
    pub entry_point: bool,
}

pub(super) struct SourceModule {
    pub name: String,
    pub path: PathBuf,
    pub file: syn::File,
}

#[derive(Default)]
pub(super) struct ModuleScopes {
    access: BTreeMap<String, Access>,
    pub dependencies: BTreeMap<String, String>,
}

enum Access {
    Public,
    Within(String),
}

pub(super) fn qualify(module: &str, item: &str) -> String {
    owned_name(module, item)
}

impl SourceTree {
    pub fn flat(
        path: &Path,
        mut file: syn::File,
        preprocess: &mut Preprocessor,
    ) -> Result<Self, Vec<LoweringError>> {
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
        let mut scopes = ModuleScopes {
            dependencies: dependencies
                .iter()
                .map(|(alias, id)| ((*alias).into(), (*id).into()))
                .collect(),
            ..ModuleScopes::default()
        };
        let mut files = Vec::new();
        read_module(
            String::new(),
            path,
            path.parent().unwrap_or_else(|| Path::new(".")),
            read_file(path)?,
            &mut files,
            &mut scopes,
            preprocess,
        )?;
        preprocess.take_errors()?;
        Ok(Self {
            root: path.to_owned(),
            files,
            scopes: Some(Arc::new(scopes)),
            entry_point,
        })
    }
}

fn read_file(path: &Path) -> Result<syn::File, Vec<LoweringError>> {
    let source = std::fs::read_to_string(path)
        .map_err(|error| module_error(path, error.to_string(), Span::call_site()))?;
    syn::parse_file(&source).map_err(|error| module_error(path, error.to_string(), error.span()))
}

fn module_error(path: &Path, detail: String, span: Span) -> Vec<LoweringError> {
    vec![LoweringError::ParseError {
        detail: format!("{}: {detail}", path.display()),
        span: to_provenance(path, span).span,
    }]
}

fn read_module(
    name: String,
    path: &Path,
    directory: &Path,
    mut file: syn::File,
    files: &mut Vec<SourceModule>,
    scopes: &mut ModuleScopes,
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
    let mut children = BTreeSet::new();
    for raw in std::mem::take(&mut file.items) {
        let items = preprocess.item(raw);
        preprocess.take_errors()?;
        for item in items {
            let declaration = match &item {
                Item::Mod(item) => Some((&item.ident, &item.vis)),
                Item::Fn(item) => Some((&item.sig.ident, &item.vis)),
                Item::Struct(item) => Some((&item.ident, &item.vis)),
                Item::Enum(item) => Some((&item.ident, &item.vis)),
                Item::Trait(item) => Some((&item.ident, &item.vis)),
                _ => None,
            };
            if let Some((ident, visibility)) = declaration {
                let id = qualify(&name, &ident.to_string());
                scopes.access.insert(id, access(visibility, &name)?);
            }
            let Item::Mod(item) = item else {
                file.items.push(item);
                continue;
            };
            reject_unsupported_attrs(&item.attrs, &mut errors);
            if !errors.is_empty() {
                return Err(errors);
            }
            let child = item.ident.to_string();
            if !children.insert(child.clone()) {
                return Err(vec![unsupported_shape(
                    format!("duplicate module '{child}'"),
                    item.span(),
                )]);
            }
            let module = qualify(&name, &child);
            let child_directory = directory.join(child.strip_prefix("r#").unwrap_or(&child));
            let scope = preprocess.save_scope();
            if let Some((_, items)) = item.content {
                read_module(
                    module,
                    path,
                    &child_directory,
                    syn::File {
                        shebang: None,
                        attrs: item.attrs,
                        items,
                    },
                    files,
                    scopes,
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
                            path,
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
                            path,
                            format!(
                                "missing module '{module}' at {} or {}",
                                sibling.display(),
                                nested.display()
                            ),
                            item.span(),
                        ));
                    }
                };
                read_module(
                    module,
                    &child_path,
                    &child_directory,
                    read_file(&child_path)?,
                    files,
                    scopes,
                    preprocess,
                )?;
            }
            preprocess.restore_scope(scope);
        }
    }
    files.push(SourceModule {
        name,
        path: path.to_owned(),
        file,
    });
    Ok(())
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

fn parent(path: &str) -> &str {
    path.rsplit_once("::").map_or("", |(parent, _)| parent)
}

fn within(module: &str, ancestor: &str) -> bool {
    ancestor.is_empty()
        || module == ancestor
        || module
            .strip_prefix(ancestor)
            .is_some_and(|suffix| suffix.starts_with("::"))
}

fn access(visibility: &syn::Visibility, module: &str) -> Result<Access, Vec<LoweringError>> {
    match visibility {
        syn::Visibility::Public(_) => Ok(Access::Public),
        syn::Visibility::Inherited => Ok(Access::Within(module.into())),
        syn::Visibility::Restricted(restriction) if restriction.path.is_ident("crate") => {
            Ok(Access::Within(String::new()))
        }
        syn::Visibility::Restricted(restriction) if restriction.path.is_ident("self") => {
            Ok(Access::Within(module.into()))
        }
        syn::Visibility::Restricted(restriction)
            if restriction.path.is_ident("super") && !module.is_empty() =>
        {
            Ok(Access::Within(parent(module).into()))
        }
        _ => Err(vec![unsupported(
            "restricted visibility",
            visibility.span(),
        )]),
    }
}

impl ModuleScopes {
    pub fn importable(&self, unit: &str, id: &str) -> bool {
        id == unit
            || id
                .split_once("::")
                .is_some_and(|(owner, item)| owner == unit && self.access.contains_key(item))
            || self
                .dependencies
                .values()
                .any(|dependency| dependency == id)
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

    /// Resolve the lexical prefix before the frontend selects a value/type
    /// namespace, or splits off an associated item or enum variant.
    pub fn path(
        &self,
        unit: &str,
        module: &str,
        aliases: &BTreeMap<String, String>,
        path: &str,
        span: Span,
    ) -> Result<String, Vec<LoweringError>> {
        let (head, tail) = split(path);
        let local = match head {
            "crate" => tail.into(),
            "self" if !tail.is_empty() => qualify(module, tail),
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
                if rest.is_empty() {
                    scope.into()
                } else {
                    qualify(scope, rest)
                }
            }
            _ => {
                if let Some(id) = aliases.get(head) {
                    let resolved = if tail.is_empty() {
                        id.clone()
                    } else {
                        qualify(id, tail)
                    };
                    if let Some((owner, local)) = resolved.split_once("::") {
                        if owner == unit {
                            return self.local_path(unit, module, local, span);
                        }
                    }
                    return Ok(resolved);
                }
                if self.access.contains_key(&qualify(module, head)) {
                    qualify(module, path)
                } else if let Some(id) = self.dependencies.get(head) {
                    return Ok(if tail.is_empty() {
                        id.clone()
                    } else {
                        qualify(id, tail)
                    });
                } else {
                    return Err(vec![unsupported_shape(
                        format!("unknown name '{path}' in module '{module}'"),
                        span,
                    )]);
                }
            }
        };
        self.local_path(unit, module, &local, span)
    }

    fn local_path(
        &self,
        unit: &str,
        module: &str,
        local: &str,
        span: Span,
    ) -> Result<String, Vec<LoweringError>> {
        let mut prefix = local;
        while !prefix.is_empty() {
            if let Some(Access::Within(ancestor)) = self.access.get(prefix) {
                if !within(module, ancestor) {
                    return Err(vec![unsupported_shape(
                        format!("private item '{prefix}'"),
                        span,
                    )]);
                }
            }
            prefix = parent(prefix);
        }
        Ok(if local.is_empty() {
            unit.into()
        } else {
            qualify(unit, local)
        })
    }
}

pub(super) fn simple_import(item: &syn::ItemUse) -> Result<(String, String), Vec<LoweringError>> {
    if item.leading_colon.is_some() || !matches!(item.vis, syn::Visibility::Inherited) {
        return Err(vec![unsupported(
            "absolute import or re-export",
            item.span(),
        )]);
    }
    let mut segments = Vec::new();
    let mut tree = &item.tree;
    while let syn::UseTree::Path(path) = tree {
        segments.push(path.ident.to_string());
        tree = &path.tree;
    }
    let (name, rename) = match tree {
        syn::UseTree::Name(name) => (&name.ident, None),
        syn::UseTree::Rename(name) => (&name.ident, Some(&name.rename)),
        _ => return Err(vec![unsupported("glob or grouped import", item.span())]),
    };
    let name = name.to_string();
    let alias = rename.map(ToString::to_string).unwrap_or_else(|| {
        if name == "self" {
            segments.last().cloned().unwrap_or_default()
        } else {
            name.clone()
        }
    });
    if name != "self" {
        segments.push(name);
    }
    Ok((segments.join("::"), alias))
}
