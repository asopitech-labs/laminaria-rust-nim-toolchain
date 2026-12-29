//! Resolve the path-only manifest subset before the source graph is lowered.
//! Deserialize only fields used by binary discovery, path edges, and feature
//! selection. Package metadata (including workspace inheritance) and tables
//! for non-build targets need no resolution to construct this graph.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::Deserialize;

#[derive(Deserialize)]
struct Manifest {
    workspace: Option<Workspace>,
    package: Option<Package>,
    lib: Option<Target>,
    #[serde(default, rename = "bin")]
    bins: Vec<Target>,
    #[serde(default)]
    dependencies: BTreeMap<String, Dependency>,
    #[serde(default)]
    features: BTreeMap<String, Vec<String>>,
}

#[derive(Default, Deserialize)]
struct Workspace {
    #[serde(default)]
    members: Vec<String>,
    #[serde(default)]
    exclude: Vec<String>,
    #[serde(default)]
    dependencies: BTreeMap<String, Dependency>,
}

#[derive(Deserialize)]
struct Package {
    name: String,
    #[serde(default = "enabled")]
    autobins: bool,
    #[serde(default = "enabled")]
    autolib: bool,
}

fn enabled() -> bool {
    true
}

#[derive(Deserialize)]
struct Target {
    name: Option<String>,
    path: Option<PathBuf>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Dependency {
    Detailed(DependencyFields),
    Version(String),
}

#[derive(Deserialize)]
struct DependencyFields {
    path: Option<PathBuf>,
    package: Option<String>,
    #[serde(default)]
    workspace: bool,
    #[serde(default)]
    features: BTreeSet<String>,
    #[serde(rename = "default-features")]
    default_features: Option<bool>,
    #[serde(default)]
    optional: bool,
}

#[derive(Debug, Clone)]
pub struct RustWorkspaceFeatures {
    /// Enable the selected binary package's `default` feature, if defined.
    pub default_features: bool,
    /// Additional features of the selected binary package.
    pub features: BTreeSet<String>,
}

impl Default for RustWorkspaceFeatures {
    fn default() -> Self {
        Self {
            default_features: true,
            features: BTreeSet::new(),
        }
    }
}

struct FeatureEdge {
    path: PathBuf,
    features: BTreeSet<String>,
    default_features: bool,
}

struct FeatureRules {
    local: BTreeMap<String, Vec<String>>,
    edges: BTreeMap<String, FeatureEdge>,
}

pub(super) struct Crate {
    pub name: String,
    pub root: PathBuf,
    pub dependencies: BTreeMap<String, String>,
    pub entry_point: bool,
    pub features: BTreeSet<String>,
    manifest: PathBuf,
}

struct Loader {
    root: PathBuf,
    workspace: Workspace,
    crates: Vec<Crate>,
    libraries: BTreeMap<PathBuf, (String, String)>,
    active: BTreeSet<PathBuf>,
    feature_rules: BTreeMap<PathBuf, FeatureRules>,
}

pub(super) fn load(
    manifest: &Path,
    binary: &str,
    features: &RustWorkspaceFeatures,
) -> io::Result<Vec<Crate>> {
    let path = manifest.canonicalize()?;
    let root = directory(&path).to_owned();
    let mut root_manifest = read(&path)?;
    let workspace = root_manifest.workspace.take().unwrap_or_default();
    let mut paths = BTreeSet::new();
    let mut excluded = BTreeSet::new();
    for exclude in &workspace.exclude {
        expand(&root, Path::new(exclude), &mut excluded)?;
    }
    for member in &workspace.members {
        expand(&root, Path::new(member), &mut paths)?;
    }
    paths.retain(|member| !excluded.contains(member));
    if root_manifest.package.is_some() {
        paths.insert(path.clone());
    }
    let mut selected = None;
    for member in paths {
        let manifest = read(&member)?;
        let Some(package) = manifest.package.as_ref() else {
            return Err(invalid(&member, "workspace member requires [package]"));
        };
        if let Some(source) = binary_source(&member, &manifest, package, binary)? {
            if selected.is_some() {
                return Err(invalid(
                    &path,
                    format!("multiple binaries named '{binary}'"),
                ));
            }
            selected = Some((member, manifest, source));
        }
    }
    let (manifest_path, manifest, source) =
        selected.ok_or_else(|| invalid(&path, format!("binary '{binary}' was not found")))?;
    let mut loader = Loader {
        root,
        workspace,
        crates: Vec::new(),
        libraries: BTreeMap::new(),
        active: BTreeSet::new(),
        feature_rules: BTreeMap::new(),
    };
    let mut dependencies = loader.dependencies(&manifest_path, &manifest)?;
    if let Some((lib_name, lib_source)) = library_source(&manifest_path, &manifest) {
        let (id, alias) = loader.library(&manifest_path, &manifest, lib_name, lib_source)?;
        if dependencies.insert(alias.clone(), id).is_some() {
            return Err(invalid(
                &manifest_path,
                format!("duplicate dependency alias '{alias}'"),
            ));
        }
    }
    let mut name = identifier(binary);
    if loader.crates.iter().any(|unit| unit.name == name) {
        name.push_str("[bin]");
    }
    loader.crates.push(Crate {
        name,
        root: source,
        dependencies,
        entry_point: true,
        features: BTreeSet::new(),
        manifest: manifest_path.clone(),
    });
    loader.activate(&manifest_path, features)?;
    Ok(loader.crates)
}

impl Loader {
    fn library(
        &mut self,
        manifest_path: &Path,
        manifest: &Manifest,
        lib_name: String,
        root: PathBuf,
    ) -> io::Result<(String, String)> {
        if let Some(found) = self.libraries.get(manifest_path) {
            return Ok(found.clone());
        }
        if !self.active.insert(manifest_path.to_owned()) {
            return Err(invalid(manifest_path, "cycle in path dependencies"));
        }
        let name = identifier(&manifest.package.as_ref().unwrap().name);
        let dependencies = self.dependencies(manifest_path, manifest)?;
        self.active.remove(manifest_path);
        if self.crates.iter().any(|unit| unit.name == name) {
            return Err(invalid(
                manifest_path,
                format!("duplicate crate identity '{name}'"),
            ));
        }
        self.crates.push(Crate {
            name: name.clone(),
            root,
            dependencies,
            entry_point: false,
            features: BTreeSet::new(),
            manifest: manifest_path.to_owned(),
        });
        self.libraries
            .insert(manifest_path.into(), (name.clone(), lib_name.clone()));
        Ok((name, lib_name))
    }

    fn dependencies(
        &mut self,
        manifest_path: &Path,
        manifest: &Manifest,
    ) -> io::Result<BTreeMap<String, String>> {
        let mut dependencies = BTreeMap::new();
        let mut edges = BTreeMap::new();
        for (key, dependency) in &manifest.dependencies {
            let (dependency, base, inherited_from_member) = match dependency {
                Dependency::Detailed(fields) if fields.workspace => {
                    if fields.path.is_some() || fields.package.is_some() {
                        return Err(invalid(
                            manifest_path,
                            format!("workspace dependency '{key}' overrides path or package"),
                        ));
                    }
                    let inherited = self.workspace.dependencies.get(key).ok_or_else(|| {
                        invalid(
                            manifest_path,
                            format!("workspace dependency '{key}' is undeclared"),
                        )
                    })?;
                    (inherited, self.root.as_path(), Some(fields))
                }
                _ => (dependency, directory(manifest_path), None),
            };
            let (dependency_path, expected, edge) = match dependency {
                Dependency::Detailed(fields) if !fields.workspace => {
                    let path = fields.path.as_ref().ok_or_else(|| {
                        invalid(manifest_path, format!("dependency '{key}' requires a path"))
                    })?;
                    if fields.optional
                        || inherited_from_member.is_some_and(|member| member.optional)
                    {
                        return Err(invalid(manifest_path, format!(
                            "optional path dependency '{key}' is outside the supported feature subset"
                        )));
                    }
                    let dependency_path = base.join(path).join("Cargo.toml").canonicalize()?;
                    let mut features = fields.features.clone();
                    let mut default_features = fields.default_features.unwrap_or(true);
                    if let Some(member) = inherited_from_member {
                        features.extend(member.features.iter().cloned());
                        // Inherited dependency features add to the workspace's
                        // settings. A member cannot turn workspace defaults off.
                        default_features |= member.default_features == Some(true);
                    }
                    let edge = FeatureEdge {
                        path: dependency_path.clone(),
                        features,
                        default_features,
                    };
                    (
                        dependency_path,
                        fields.package.as_deref().unwrap_or(key),
                        edge,
                    )
                }
                Dependency::Version(version) => {
                    return Err(invalid(
                        manifest_path,
                        format!("dependency '{key}' ({version}) requires a path"),
                    ));
                }
                _ => {
                    return Err(invalid(
                        manifest_path,
                        format!("recursive workspace dependency '{key}'"),
                    ))
                }
            };
            edges.insert(key.clone(), edge);
            let dependency = read(&dependency_path)?;
            if dependency
                .package
                .as_ref()
                .map(|package| package.name.as_str())
                != Some(expected)
            {
                return Err(invalid(
                    &dependency_path,
                    format!("dependency '{key}' expects package '{expected}'"),
                ));
            }
            let (lib_name, root) =
                library_source(&dependency_path, &dependency).ok_or_else(|| {
                    invalid(
                        &dependency_path,
                        format!("dependency '{key}' requires a library target"),
                    )
                })?;
            let renamed = key != expected;
            let (id, lib_name) = self.library(&dependency_path, &dependency, lib_name, root)?;
            let alias = if renamed { identifier(key) } else { lib_name };
            if dependencies.insert(alias.clone(), id).is_some() {
                return Err(invalid(
                    manifest_path,
                    format!("duplicate dependency alias '{alias}'"),
                ));
            }
        }
        self.feature_rules.insert(
            manifest_path.to_owned(),
            FeatureRules {
                local: manifest.features.clone(),
                edges,
            },
        );
        Ok(dependencies)
    }

    fn activate(&mut self, root: &Path, features: &RustWorkspaceFeatures) -> io::Result<()> {
        let mut requested = BTreeMap::from([(root.to_owned(), features.features.clone())]);
        if features.default_features && self.feature_rules[root].local.contains_key("default") {
            requested.get_mut(root).unwrap().insert("default".into());
        }
        let mut resolved = BTreeMap::new();
        // Libraries were emitted dependency-first. Visiting the reverse order
        // merges every incoming feature request before closing a package.
        for unit in self.crates.iter().rev() {
            let path = &unit.manifest;
            if resolved.contains_key(path) {
                continue;
            }
            let rules = &self.feature_rules[path];
            let mut pending = requested.remove(path).unwrap_or_default();
            let mut active = BTreeSet::new();
            for edge in rules.edges.values() {
                let requests = requested.entry(edge.path.clone()).or_default();
                requests.extend(edge.features.iter().cloned());
                if edge.default_features
                    && self.feature_rules[&edge.path].local.contains_key("default")
                {
                    requests.insert("default".into());
                }
            }
            while let Some(name) = pending.pop_first() {
                if !active.insert(name.clone()) {
                    continue;
                }
                let members = rules
                    .local
                    .get(&name)
                    .ok_or_else(|| invalid(path, format!("unknown feature '{name}'")))?;
                for member in members {
                    if let Some((dependency, feature)) = member.split_once('/') {
                        let edge = rules.edges.get(dependency).ok_or_else(|| {
                            invalid(
                                path,
                                format!(
                            "feature '{name}' refers to undeclared dependency '{dependency}'"
                        ),
                            )
                        })?;
                        requested
                            .entry(edge.path.clone())
                            .or_default()
                            .insert(feature.into());
                    } else if !active.contains(member) {
                        pending.insert(member.clone());
                    }
                }
            }
            resolved.insert(path.clone(), active);
        }
        for unit in &mut self.crates {
            unit.features.clone_from(&resolved[&unit.manifest]);
        }
        Ok(())
    }
}

fn directory(path: &Path) -> &Path {
    path.parent().unwrap_or_else(|| Path::new("."))
}

fn identifier(name: &str) -> String {
    name.replace('-', "_")
}

fn invalid(path: &Path, detail: impl std::fmt::Display) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("{}: {detail}", path.display()),
    )
}

fn read(path: &Path) -> io::Result<Manifest> {
    toml::from_str(&fs::read_to_string(path)?).map_err(|error| invalid(path, error))
}

fn library_source(path: &Path, manifest: &Manifest) -> Option<(String, PathBuf)> {
    let package = manifest.package.as_ref()?;
    let default = directory(path).join("src/lib.rs");
    match &manifest.lib {
        Some(target) => Some((
            identifier(target.name.as_deref().unwrap_or(&package.name)),
            target
                .path
                .as_ref()
                .map_or(default, |source| directory(path).join(source)),
        )),
        None if package.autolib && default.is_file() => Some((identifier(&package.name), default)),
        None => None,
    }
}

fn binary_source(
    path: &Path,
    manifest: &Manifest,
    package: &Package,
    name: &str,
) -> io::Result<Option<PathBuf>> {
    let directory = directory(path);
    let main = directory.join("src/main.rs");
    let candidates = [
        directory.join("src/bin").join(format!("{name}.rs")),
        directory.join("src/bin").join(name).join("main.rs"),
    ];
    let mut declared = manifest
        .bins
        .iter()
        .filter(|target| target.name.as_deref().unwrap_or(&package.name) == name);
    if let Some(target) = declared.next() {
        if declared.next().is_some() {
            return Err(invalid(
                path,
                format!("multiple binary targets named '{name}'"),
            ));
        }
        if let Some(source) = &target.path {
            return Ok(Some(directory.join(source)));
        }
        if name == package.name && main.is_file() {
            return Ok(Some(main));
        }
        return Ok(Some(
            candidates
                .into_iter()
                .find(|source| source.is_file())
                .unwrap_or(main),
        ));
    }
    if !package.autobins {
        return Ok(None);
    }
    if name == package.name && main.is_file() {
        return Ok(Some(main));
    }
    Ok(candidates.into_iter().find(|source| source.is_file()))
}

// Expand literal and single-component '*' member patterns. Resolve equivalent
// manifest paths once, including paths shared by two edges of the graph.
fn expand(base: &Path, pattern: &Path, into: &mut BTreeSet<PathBuf>) -> io::Result<()> {
    let mut components = pattern.components();
    let Some(head) = components.next() else {
        let path = base.join("Cargo.toml");
        into.insert(path.canonicalize()?);
        return Ok(());
    };
    let component = head.as_os_str().to_string_lossy();
    let rest = components.as_path();
    if component.contains('*') {
        for entry in fs::read_dir(base)? {
            let entry = entry?;
            if is_match(&component, &entry.file_name().to_string_lossy())
                && entry.path().is_dir()
                && (!rest.as_os_str().is_empty() || entry.path().join("Cargo.toml").is_file())
            {
                expand(&entry.path(), rest, into)?;
            }
        }
        Ok(())
    } else {
        expand(&base.join(head), rest, into)
    }
}

fn is_match(pattern: &str, name: &str) -> bool {
    let mut parts = pattern.split('*');
    let prefix = parts.next().unwrap();
    let suffix = parts.next_back().unwrap();
    let Some(mut middle) = name
        .strip_prefix(prefix)
        .and_then(|name| name.strip_suffix(suffix))
    else {
        return false;
    };
    for part in parts {
        let Some((_, after)) = middle.split_once(part) else {
            return false;
        };
        middle = after;
    }
    true
}
