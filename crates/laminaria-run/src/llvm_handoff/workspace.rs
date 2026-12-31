//! Resolve manifests and locked local registry sources before lowering the graph.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use laminaria_ir::rust_frontend::{RustConfiguration, RustDeriveCrate};
use semver::{Version, VersionReq};
use serde::Deserialize;

mod lock;
use lock::{Lock, LockedPackage};

#[derive(Deserialize)]
struct Manifest {
    workspace: Option<Workspace>,
    package: Option<Package>,
    lib: Option<Target>,
    #[serde(default, rename = "bin")]
    bins: Vec<Target>,
    #[serde(default)]
    dependencies: BTreeMap<String, Dependency>,
    #[serde(default, rename = "build-dependencies")]
    build_dependencies: BTreeMap<String, Dependency>,
    #[serde(default, rename = "target")]
    targets: BTreeMap<String, TargetDependencies>,
    #[serde(default)]
    features: BTreeMap<String, Vec<String>>,
}

#[derive(Deserialize)]
struct TargetDependencies {
    #[serde(default)]
    dependencies: BTreeMap<String, Dependency>,
    #[serde(default, rename = "build-dependencies")]
    build_dependencies: BTreeMap<String, Dependency>,
}

#[derive(Default, Deserialize)]
struct Workspace {
    #[serde(default)]
    members: Vec<String>,
    #[serde(default)]
    exclude: Vec<String>,
    #[serde(default)]
    dependencies: BTreeMap<String, Dependency>,
    package: Option<WorkspacePackage>,
}

#[derive(Deserialize)]
struct WorkspacePackage {
    version: Option<String>,
    edition: Option<String>,
}

#[derive(Deserialize)]
struct Package {
    name: String,
    version: Option<InheritedString>,
    edition: Option<InheritedString>,
    #[serde(default = "enabled")]
    autobins: bool,
    #[serde(default = "enabled")]
    autolib: bool,
    build: Option<BuildScript>,
    links: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum BuildScript {
    Flag(bool),
    Path(PathBuf),
}

#[derive(Deserialize)]
#[serde(untagged)]
enum InheritedString {
    Explicit(String),
    Inherited { workspace: bool },
}

impl Package {
    fn version<'a>(&'a self, workspace: Option<&'a WorkspacePackage>) -> Option<&'a str> {
        match &self.version {
            Some(InheritedString::Explicit(version)) => Some(version),
            Some(InheritedString::Inherited { workspace: true }) => workspace?.version.as_deref(),
            _ => None,
        }
    }
}

fn enabled() -> bool {
    true
}

#[derive(Deserialize)]
struct Target {
    name: Option<String>,
    path: Option<PathBuf>,
    #[serde(default, rename = "proc-macro", alias = "proc_macro")]
    proc_macro: bool,
}

#[derive(Clone, Deserialize)]
#[serde(untagged)]
enum Dependency {
    Detailed(DependencyFields),
    Version(String),
}

#[derive(Clone, Default, Deserialize)]
struct DependencyFields {
    path: Option<PathBuf>,
    version: Option<String>,
    package: Option<String>,
    git: Option<String>,
    registry: Option<String>,
    #[serde(default)]
    workspace: bool,
    #[serde(default)]
    features: BTreeSet<String>,
    #[serde(rename = "default-features", alias = "default_features")]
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

#[derive(Clone)]
struct DependencyRule {
    base: PathBuf,
    fields: DependencyFields,
}

struct FeatureRules {
    local: BTreeMap<String, Vec<String>>,
    declared: BTreeMap<String, bool>,
    edges: BTreeMap<String, Vec<DependencyRule>>,
    build_edges: BTreeMap<String, Vec<DependencyRule>>,
}

struct ResolvedPackage {
    manifest: Manifest,
    rules: FeatureRules,
    requested: BTreeSet<String>,
    active: BTreeSet<String>,
    dependencies: BTreeMap<String, ResolvedDependency>,
    build_dependencies: BTreeMap<String, ResolvedDependency>,
}

struct ResolvedDependency {
    path: PathBuf,
    alias: String,
    features: BTreeSet<String>,
    default_features: bool,
}

/// One library or binary selected by the workspace resolver.
/// How this target participates in the LAMINARIA graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RustProcMacroBoundary {
    Ordinary,
    Native,
    Unsupported,
}

#[derive(Debug)]
pub struct RustWorkspaceCrate {
    /// Unique identity used for this crate in the compilation graph.
    pub name: String,
    pub target_name: String,
    pub root: PathBuf,
    pub dependencies: BTreeMap<String, String>,
    pub entry_point: bool,
    pub features: BTreeSet<String>,
    pub edition: String,
    pub manifest: PathBuf,
    pub proc_macro: bool,
    pub proc_macro_boundary: RustProcMacroBoundary,
    pub build_script: Option<PathBuf>,
    pub build_dependencies: BTreeMap<String, String>,
    pub links: Option<String>,
    pub package_name: String,
    pub package_version: String,
}

impl RustWorkspaceCrate {
    /// Use the embedded provider for the resolved package name and release.
    pub fn derive_provider(&self) -> Option<RustDeriveCrate> {
        if self.proc_macro_boundary != RustProcMacroBoundary::Native {
            return None;
        }
        RustDeriveCrate::for_package(&self.package_name, &self.package_version)
    }
}

struct Loader {
    root: PathBuf,
    workspace: Workspace,
    lock: Option<Lock>,
    locked_sources: BTreeMap<PathBuf, LockedPackage>,
    path_sources: BTreeSet<PathBuf>,
    source_roots: Vec<PathBuf>,
    packages: BTreeMap<PathBuf, ResolvedPackage>,
    target: String,
}

/// Inspect the active dependency-first graph, including unsupported crate targets.
pub fn inspect_rust_workspace(
    manifest: &Path,
    binary: &str,
    features: &RustWorkspaceFeatures,
    source_roots: &[PathBuf],
) -> io::Result<Vec<RustWorkspaceCrate>> {
    let path = manifest.canonicalize()?;
    let root = directory(&path).to_owned();
    let mut root_manifest = read(&path)?;
    let workspace = root_manifest.workspace.take().unwrap_or_default();
    let paths = workspace_members(&path, &root, &root_manifest, &workspace)?;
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
    let mut loader = Loader::new(
        root,
        workspace,
        source_roots,
        &format!(
            "{}-unknown-{}-gnu",
            std::env::consts::ARCH,
            std::env::consts::OS
        ),
    )?;
    require_source(&manifest_path, &source)?;
    loader.add_root(&manifest_path, manifest, features)?;
    loader.resolve(std::slice::from_ref(&manifest_path))?;
    loader.units(&[manifest_path], Some((identifier(binary), source)))
}

/// Inspect the dependency graph rooted at every workspace member's default
/// features, including build dependencies and excluding development edges.
pub fn inspect_rust_workspace_closure(
    manifest: &Path,
    target: &str,
    source_roots: &[PathBuf],
) -> io::Result<Vec<RustWorkspaceCrate>> {
    let path = manifest.canonicalize()?;
    let root = directory(&path).to_owned();
    let mut manifest = read(&path)?;
    let workspace = manifest.workspace.take().unwrap_or_default();
    let paths = workspace_members(&path, &root, &manifest, &workspace)?
        .into_iter()
        .collect::<Vec<_>>();
    let mut loader = Loader::new(root, workspace, source_roots, target)?;
    for member in &paths {
        loader.add_root(member, read(member)?, &RustWorkspaceFeatures::default())?;
    }
    loader.resolve(&paths)?;
    loader.units(&paths, None)
}

fn workspace_members(
    path: &Path,
    root: &Path,
    manifest: &Manifest,
    workspace: &Workspace,
) -> io::Result<BTreeSet<PathBuf>> {
    let mut paths = BTreeSet::new();
    let mut excluded = BTreeSet::new();
    for exclude in &workspace.exclude {
        expand(root, Path::new(exclude), &mut excluded)?;
    }
    for member in &workspace.members {
        expand(root, Path::new(member), &mut paths)?;
    }
    paths.retain(|member| !excluded.contains(member));
    if manifest.package.is_some() {
        paths.insert(path.to_owned());
    }
    Ok(paths)
}

impl Loader {
    fn new(
        root: PathBuf,
        workspace: Workspace,
        source_roots: &[PathBuf],
        target: &str,
    ) -> io::Result<Self> {
        let lock_path = root.join("Cargo.lock");
        let lock = match fs::metadata(&lock_path) {
            Ok(_) => Some(Lock::read(&lock_path)?),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        Ok(Self {
            root,
            workspace,
            lock,
            locked_sources: BTreeMap::new(),
            path_sources: BTreeSet::new(),
            source_roots: source_roots.to_vec(),
            packages: BTreeMap::new(),
            target: target.into(),
        })
    }

    fn add_root(
        &mut self,
        path: &Path,
        manifest: Manifest,
        features: &RustWorkspaceFeatures,
    ) -> io::Result<()> {
        if manifest.package.is_none() {
            return Err(invalid(path, "workspace member requires [package]"));
        }
        let mut package = self.package(path, manifest)?;
        package.requested.clone_from(&features.features);
        if features.default_features && package.rules.local.contains_key("default") {
            package.requested.insert("default".into());
        }
        self.path_sources.insert(path.to_owned());
        self.packages.insert(path.to_owned(), package);
        Ok(())
    }
    fn package(&self, path: &Path, manifest: Manifest) -> io::Result<ResolvedPackage> {
        let mut rules = FeatureRules {
            local: manifest.features.clone(),
            declared: BTreeMap::new(),
            edges: BTreeMap::new(),
            build_edges: BTreeMap::new(),
        };
        let package = manifest.package.as_ref().unwrap();
        let uses_build_script = package.build_script(path).is_some();
        let mut tables = vec![(true, false, &manifest.dependencies)];
        tables.push((uses_build_script, true, &manifest.build_dependencies));
        for (selector, target) in &manifest.targets {
            let matching = if let Some(predicate) = selector
                .strip_prefix("cfg(")
                .and_then(|rest| rest.strip_suffix(')'))
            {
                RustConfiguration::matches_target_cfg(&self.target, predicate).map_err(|error| {
                    invalid(
                        path,
                        format!("invalid target selector '{selector}': {error}"),
                    )
                })?
            } else {
                selector == &self.target
            };
            tables.push((matching, false, &target.dependencies));
            tables.push((
                matching && uses_build_script,
                true,
                &target.build_dependencies,
            ));
        }
        for (matching, build, dependencies) in tables {
            for (key, dependency) in dependencies {
                let fields = dependency.fields();
                rules
                    .declared
                    .entry(key.clone())
                    .and_modify(|optional| *optional |= fields.optional)
                    .or_insert(fields.optional);
                if matching {
                    let rule = self.dependency_rule(path, key, dependency)?;
                    let edges = if build {
                        &mut rules.build_edges
                    } else {
                        &mut rules.edges
                    };
                    edges.entry(key.clone()).or_default().push(rule);
                }
            }
        }

        let explicit = rules
            .local
            .values()
            .flatten()
            .filter_map(|member| member.strip_prefix("dep:"))
            .collect::<BTreeSet<_>>();
        let implicit = rules
            .declared
            .iter()
            .filter(|(name, optional)| **optional && !explicit.contains(name.as_str()))
            .map(|(name, _)| name.clone())
            .collect::<Vec<_>>();
        for name in implicit {
            rules
                .local
                .entry(name.clone())
                .or_insert_with(|| vec![format!("dep:{name}")]);
        }
        Ok(ResolvedPackage {
            manifest,
            rules,
            requested: BTreeSet::new(),
            active: BTreeSet::new(),
            dependencies: BTreeMap::new(),
            build_dependencies: BTreeMap::new(),
        })
    }

    fn dependency_rule(
        &self,
        path: &Path,
        key: &str,
        dependency: &Dependency,
    ) -> io::Result<DependencyRule> {
        let (base, fields) = match dependency {
            Dependency::Detailed(member) if member.workspace => {
                if member.path.is_some()
                    || member.version.is_some()
                    || member.package.is_some()
                    || member.git.is_some()
                    || member.registry.is_some()
                {
                    return Err(invalid(
                        path,
                        format!("workspace dependency '{key}' overrides its source"),
                    ));
                }
                let inherited = self.workspace.dependencies.get(key).ok_or_else(|| {
                    invalid(path, format!("workspace dependency '{key}' is undeclared"))
                })?;
                let mut fields = inherited.fields();
                if fields.workspace {
                    return Err(invalid(
                        path,
                        format!("recursive workspace dependency '{key}'"),
                    ));
                }
                fields.features.extend(member.features.iter().cloned());
                fields.optional |= member.optional;
                // For an inherited edge, the workspace controls opt-out and the
                // member can opt back in.
                if member.default_features == Some(true) {
                    fields.default_features = Some(true);
                }
                (self.root.clone(), fields)
            }
            _ => (directory(path).to_owned(), dependency.fields()),
        };
        Ok(DependencyRule { base, fields })
    }

    fn resolve(&mut self, roots: &[PathBuf]) -> io::Result<()> {
        // Feature requests only grow. Revisit a package when another active
        // incoming edge adds a request, including edges discovered later.
        let mut pending: BTreeSet<_> = roots.iter().cloned().collect();
        while let Some(path) = pending.pop_first() {
            let package = &self.packages[&path];
            let (active, enabled, forwarded) = package.rules.activate(&path, &package.requested)?;
            let unresolved = [
                (false, &package.rules.edges, &package.dependencies),
                (
                    true,
                    &package.rules.build_edges,
                    &package.build_dependencies,
                ),
            ]
            .into_iter()
            .flat_map(|(build, rules, resolved)| {
                let enabled = &enabled;
                rules.iter().filter_map(move |(key, rules)| {
                    let required = rules.iter().any(|rule| !rule.fields.optional);
                    (!resolved.contains_key(key) && (required || enabled.contains(key)))
                        .then(|| (build, key.clone(), rules.clone()))
                })
            })
            .collect::<Vec<_>>();
            for (build, key, rules) in unresolved {
                let edge = self.resolve_dependency(&path, &key, &rules)?;
                let package = self.packages.get_mut(&path).unwrap();
                let resolved = if build {
                    &mut package.build_dependencies
                } else {
                    &mut package.dependencies
                };
                resolved.insert(key, edge);
            }
            let package = self.packages.get_mut(&path).unwrap();
            package.active = active;
            let requests = package
                .dependencies
                .iter()
                .chain(&package.build_dependencies)
                .map(|(key, edge)| {
                    let mut features = edge.features.clone();
                    features.extend(forwarded.get(key).into_iter().flatten().cloned());
                    (edge.path.clone(), features, edge.default_features)
                })
                .collect::<Vec<_>>();
            for (dependency, mut features, default_features) in requests {
                let first = !self.packages.contains_key(&dependency);
                if first {
                    let package = self.package(&dependency, read(&dependency)?)?;
                    self.packages.insert(dependency.clone(), package);
                }
                let package = self.packages.get_mut(&dependency).unwrap();
                if default_features && package.rules.local.contains_key("default") {
                    features.insert("default".into());
                }
                if first || !features.is_subset(&package.requested) {
                    package.requested.extend(features);
                    pending.insert(dependency);
                }
            }
        }
        Ok(())
    }

    fn resolve_dependency(
        &mut self,
        owner: &Path,
        key: &str,
        rules: &[DependencyRule],
    ) -> io::Result<ResolvedDependency> {
        let mut selected: Option<ResolvedDependency> = None;
        for rule in rules {
            let fields = &rule.fields;
            let expected = fields.package.as_deref().unwrap_or(key);
            if fields.registry.is_some()
                || (fields.git.is_some()
                    && (fields.path.is_some()
                        || RustDeriveCrate::for_package_name(expected).is_none()))
            {
                return Err(invalid(
                    owner,
                    format!(
                        "dependency '{key}' requires a path or a locked default registry package"
                    ),
                ));
            }
            let path = if let Some(path) = &fields.path {
                let path = rule.base.join(path).join("Cargo.toml");
                let path = path.canonicalize().map_err(|error| {
                    invalid(
                        owner,
                        format!("dependency '{key}' cannot read {}: {error}", path.display()),
                    )
                })?;
                if self.locked_sources.contains_key(&path) {
                    return Err(invalid(
                        &path,
                        "crate source is used as both a path and locked dependency",
                    ));
                }
                self.path_sources.insert(path.clone());
                path
            } else {
                let version = match (fields.version.as_deref(), fields.git.as_deref()) {
                    (Some(version), _) => version,
                    (None, Some(_)) => "*",
                    (None, None) => {
                        return Err(invalid(
                            owner,
                            format!("dependency '{key}' requires a path or version"),
                        ))
                    }
                };
                self.locked_dependency(owner, expected, version, fields.git.as_deref())?
            };
            let manifest;
            let dependency = if let Some(package) = self.packages.get(&path) {
                &package.manifest
            } else {
                manifest = read(&path)?;
                &manifest
            };
            if dependency
                .package
                .as_ref()
                .map(|package| package.name.as_str())
                != Some(expected)
            {
                return Err(invalid(
                    &path,
                    format!("dependency '{key}' expects package '{expected}'"),
                ));
            }
            let (lib_name, _) = library_source(&path, dependency).ok_or_else(|| {
                invalid(&path, format!("dependency '{key}' requires a library target with an existing crate source"))
            })?;
            let alias = if key != expected {
                identifier(key)
            } else {
                lib_name
            };
            let default_features = fields.default_features.unwrap_or(true);
            if let Some(edge) = &mut selected {
                if edge.path != path || edge.alias != alias {
                    return Err(invalid(
                        owner,
                        format!("conflicting active sources for dependency '{key}'"),
                    ));
                }
                edge.features.extend(fields.features.iter().cloned());
                edge.default_features |= default_features;
            } else {
                selected = Some(ResolvedDependency {
                    path,
                    alias,
                    features: fields.features.clone(),
                    default_features,
                });
            }
        }
        Ok(selected.expect("active dependencies have at least one rule"))
    }

    fn locked_dependency(
        &mut self,
        manifest_path: &Path,
        name: &str,
        requirement: &str,
        git: Option<&str>,
    ) -> io::Result<PathBuf> {
        let required = VersionReq::parse(requirement).map_err(|error| {
            invalid(
                manifest_path,
                format!("invalid version requirement for '{name}': {error}"),
            )
        })?;
        if self.lock.is_none() {
            self.lock = Some(Lock::read(&self.root.join("Cargo.lock"))?);
        }
        let lock = self.lock.as_ref().unwrap();
        let package = self.packages[manifest_path]
            .manifest
            .package
            .as_ref()
            .unwrap();
        let owner = lock.owner(
            manifest_path,
            &package.name,
            package.version(self.workspace.package.as_ref()),
            self.locked_sources.get(manifest_path),
        )?;
        let locked = lock.dependency(owner, name, &required, git)?.clone();
        let identity = locked.identity();
        let mut matches = BTreeSet::new();
        for root in &self.source_roots {
            let versioned = root
                .join(format!("{name}-{}", locked.version))
                .join("Cargo.toml");
            let unversioned = root.join(name).join("Cargo.toml");
            for (path, must_match) in [(versioned, true), (unversioned, false)] {
                if !path.is_file() {
                    continue;
                }
                let candidate = read(&path)?;
                let matching = candidate.package.as_ref().is_some_and(|package| {
                    package.name == name && package.version(None) == Some(locked.version.as_str())
                });
                if matching {
                    matches.insert(path.canonicalize()?);
                } else if must_match {
                    return Err(invalid(
                        &path,
                        format!("manifest does not match locked package '{identity}'"),
                    ));
                }
            }
        }
        let mut matches = matches.into_iter();
        let path = matches.next().ok_or_else(|| {
            invalid(
                manifest_path,
                format!("missing local crate source for locked package '{identity}'"),
            )
        })?;
        if matches.next().is_some() {
            return Err(invalid(
                manifest_path,
                format!("duplicate local crate sources for '{identity}'"),
            ));
        }
        if self.path_sources.contains(&path) {
            return Err(invalid(
                &path,
                "crate source is used as both a path and locked dependency",
            ));
        }
        locked.verify_checksum(directory(&path))?;
        if self
            .locked_sources
            .insert(path.clone(), locked.clone())
            .is_some_and(|old| old != locked)
        {
            return Err(invalid(
                &path,
                format!("conflicting locked package identities for '{identity}'"),
            ));
        }
        Ok(path)
    }

    fn units(
        self,
        roots: &[PathBuf],
        binary: Option<(String, PathBuf)>,
    ) -> io::Result<Vec<RustWorkspaceCrate>> {
        let mut order = Vec::new();
        let mut visited = BTreeSet::new();
        for root in roots {
            self.order(root, &mut BTreeSet::new(), &mut visited, &mut order)?;
        }
        let mut units = Vec::new();
        let mut identities = BTreeSet::new();
        for path in order {
            let package = &self.packages[path];
            let mut dependencies = self.aliases(path, &package.dependencies)?;
            let build_dependencies = self.aliases(path, &package.build_dependencies)?;
            if let Some((target_name, lib_source)) = library_source(path, &package.manifest) {
                let name = self.identity(path);
                if !identities.insert(name.clone()) {
                    return Err(invalid(path, format!("duplicate crate identity '{name}'")));
                }
                require_source(path, &lib_source)?;
                units.push(self.unit(
                    path,
                    (name.clone(), target_name.clone(), lib_source, false),
                    dependencies.clone(),
                    build_dependencies.clone(),
                ));
                if binary.is_some() && path == roots[0] {
                    insert_alias(path, &mut dependencies, &target_name, name)?;
                }
            }
            if let Some((binary, source)) = binary.as_ref().filter(|_| path == roots[0]) {
                let mut name = binary.clone();
                if identities.contains(&name) {
                    name.push_str("[bin]");
                }
                units.push(self.unit(
                    path,
                    (name, binary.clone(), source.clone(), true),
                    dependencies,
                    build_dependencies,
                ));
            } else if library_source(path, &package.manifest).is_none()
                && roots.iter().any(|root| root == path)
            {
                // A bin-only member still owns a build script and dependency edges.
                let name = self.identity(path);
                units.push(self.unit(
                    path,
                    (name.clone(), name, path.to_owned(), false),
                    dependencies,
                    build_dependencies,
                ));
            }
        }
        Ok(units)
    }

    fn aliases(
        &self,
        path: &Path,
        edges: &BTreeMap<String, ResolvedDependency>,
    ) -> io::Result<BTreeMap<String, String>> {
        let mut aliases = BTreeMap::new();
        for edge in edges.values() {
            insert_alias(path, &mut aliases, &edge.alias, self.identity(&edge.path))?;
        }
        Ok(aliases)
    }

    fn identity(&self, path: &Path) -> String {
        self.locked_sources.get(path).map_or_else(
            || identifier(&self.packages[path].manifest.package.as_ref().unwrap().name),
            LockedPackage::identity,
        )
    }

    fn order<'a>(
        &'a self,
        path: &'a Path,
        active: &mut BTreeSet<&'a Path>,
        visited: &mut BTreeSet<&'a Path>,
        order: &mut Vec<&'a Path>,
    ) -> io::Result<()> {
        if visited.contains(path) {
            return Ok(());
        }
        if !active.insert(path) {
            return Err(invalid(
                path,
                "cycle in path dependencies or locked registry dependencies",
            ));
        }
        let package = &self.packages[path];
        for edge in package
            .dependencies
            .values()
            .chain(package.build_dependencies.values())
        {
            self.order(&edge.path, active, visited, order)?;
        }
        active.remove(path);
        visited.insert(path);
        order.push(path);
        Ok(())
    }
}

impl Dependency {
    fn fields(&self) -> DependencyFields {
        match self {
            Self::Detailed(fields) => fields.clone(),
            Self::Version(version) => DependencyFields {
                version: Some(version.clone()),
                ..DependencyFields::default()
            },
        }
    }
}

type ActiveFeatures = (
    BTreeSet<String>,
    BTreeSet<String>,
    BTreeMap<String, BTreeSet<String>>,
);

impl FeatureRules {
    fn activate(&self, path: &Path, requested: &BTreeSet<String>) -> io::Result<ActiveFeatures> {
        let mut pending = requested.clone();
        let mut active = BTreeSet::new();
        let mut enabled = BTreeSet::new();
        let mut forwarded = BTreeMap::<String, BTreeSet<String>>::new();
        while let Some(name) = pending.pop_first() {
            if !active.insert(name.clone()) {
                continue;
            }
            let members = self
                .local
                .get(&name)
                .ok_or_else(|| invalid(path, format!("unknown feature '{name}'")))?;
            for member in members {
                if let Some(dependency) = member.strip_prefix("dep:") {
                    if self.declared.get(dependency) != Some(&true) {
                        return Err(invalid(
                            path,
                            format!("feature '{name}' requires optional dependency '{dependency}'"),
                        ));
                    }
                    if self.edges.contains_key(dependency)
                        || self.build_edges.contains_key(dependency)
                    {
                        enabled.insert(dependency.into());
                    }
                } else if let Some((dependency, feature)) = member.split_once('/') {
                    let optional = dependency.strip_suffix('?');
                    let dependency = optional.unwrap_or(dependency);
                    let declared = self.declared.get(dependency).ok_or_else(|| {
                        invalid(
                            path,
                            format!(
                                "feature '{name}' refers to undeclared dependency '{dependency}'"
                            ),
                        )
                    })?;
                    if optional.is_some() && !declared {
                        return Err(invalid(
                            path,
                            format!("weak feature '{member}' requires an optional dependency"),
                        ));
                    }
                    if self.edges.contains_key(dependency)
                        || self.build_edges.contains_key(dependency)
                    {
                        if optional.is_none() {
                            enabled.insert(dependency.into());
                            if *declared && self.local.contains_key(dependency) {
                                pending.insert(dependency.into());
                            }
                        }
                        forwarded
                            .entry(dependency.into())
                            .or_default()
                            .insert(feature.into());
                    }
                } else if !active.contains(member) {
                    pending.insert(member.clone());
                }
            }
        }
        Ok((active, enabled, forwarded))
    }
}

impl Loader {
    fn unit(
        &self,
        manifest: &Path,
        (name, target_name, root, entry_point): (String, String, PathBuf, bool),
        dependencies: BTreeMap<String, String>,
        build_dependencies: BTreeMap<String, String>,
    ) -> RustWorkspaceCrate {
        let resolved = &self.packages[manifest];
        let package = resolved.manifest.package.as_ref().unwrap();
        let proc_macro = !entry_point
            && resolved
                .manifest
                .lib
                .as_ref()
                .is_some_and(|lib| lib.proc_macro);
        let package_version = package
            .version(self.workspace.package.as_ref())
            .unwrap_or("0.0.0")
            .to_owned();
        let proc_macro_boundary = if !proc_macro {
            RustProcMacroBoundary::Ordinary
        } else if RustDeriveCrate::for_package(&package.name, &package_version).is_some() {
            RustProcMacroBoundary::Native
        } else {
            RustProcMacroBoundary::Unsupported
        };
        RustWorkspaceCrate {
            name,
            target_name,
            root,
            dependencies,
            entry_point,
            features: resolved.active.clone(),
            edition: match &package.edition {
                Some(InheritedString::Explicit(edition)) => Some(edition.as_str()),
                Some(InheritedString::Inherited { workspace: true }) => self
                    .workspace
                    .package
                    .as_ref()
                    .and_then(|workspace| workspace.edition.as_deref()),
                _ => None,
            }
            .unwrap_or("2015")
            .to_owned(),
            manifest: manifest.into(),
            proc_macro,
            proc_macro_boundary,
            build_script: package.build_script(manifest),
            build_dependencies,
            links: package.links.clone(),
            package_name: package.name.clone(),
            package_version,
        }
    }
}

impl Package {
    fn build_script(&self, manifest: &Path) -> Option<PathBuf> {
        let base = directory(manifest);
        let default = base.join("build.rs");
        match &self.build {
            Some(BuildScript::Path(path)) => Some(base.join(path)),
            Some(BuildScript::Flag(true)) => Some(default),
            Some(BuildScript::Flag(false)) => None,
            None => default.is_file().then_some(default),
        }
    }
}

fn insert_alias(
    manifest: &Path,
    dependencies: &mut BTreeMap<String, String>,
    alias: &str,
    identity: String,
) -> io::Result<()> {
    if dependencies.insert(alias.into(), identity).is_some() {
        return Err(invalid(
            manifest,
            format!("duplicate dependency alias '{alias}'"),
        ));
    }
    Ok(())
}

fn require_source(manifest: &Path, source: &Path) -> io::Result<()> {
    if source.is_file() {
        Ok(())
    } else {
        Err(invalid(
            manifest,
            format!("missing crate source {}", source.display()),
        ))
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
