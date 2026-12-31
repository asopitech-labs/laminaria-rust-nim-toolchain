use super::*;

#[derive(Deserialize)]
pub(super) struct Lock {
    package: Vec<LockedPackage>,
    #[serde(skip)]
    path: PathBuf,
}

#[derive(Clone, Deserialize, PartialEq, Eq)]
pub(super) struct LockedPackage {
    name: String,
    pub(super) version: String,
    source: Option<String>,
    checksum: Option<String>,
    #[serde(default)]
    dependencies: Vec<String>,
}

impl LockedPackage {
    pub(super) fn identity(&self) -> String {
        let release = format!("{}@{}", self.name, self.version);
        match self
            .source
            .as_deref()
            .filter(|source| source.starts_with("git+"))
        {
            Some(source) => {
                use sha2::{Digest, Sha256};
                format!("{release}#{:x}", Sha256::digest(source.as_bytes()))
            }
            None => release,
        }
    }

    pub(super) fn verify_checksum(&self, directory: &Path) -> io::Result<()> {
        let path = directory.join(".cargo-checksum.json");
        let content = match fs::read(&path) {
            Ok(content) => content,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        };
        #[derive(Deserialize)]
        struct LocalChecksum {
            package: Option<String>,
        }
        let local: LocalChecksum =
            serde_json::from_slice(&content).map_err(|error| invalid(&path, error))?;
        if let Some(package) = local.package {
            if self.checksum.as_deref() != Some(package.as_str()) {
                return Err(invalid(
                    &path,
                    format!(
                        "package checksum mismatch with Cargo.lock for '{}'",
                        self.identity()
                    ),
                ));
            }
        }
        Ok(())
    }
}

impl Lock {
    pub(super) fn read(path: &Path) -> io::Result<Self> {
        let input = fs::read_to_string(path)
            .map_err(|error| invalid(path, format!("cannot read Cargo.lock: {error}")))?;
        let mut lock: Self = toml::from_str(&input).map_err(|error| invalid(path, error))?;
        lock.path = path.into();
        let mut identities = BTreeSet::new();
        for package in &lock.package {
            if package.name.is_empty()
                || !package
                    .name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c))
                || Version::parse(&package.version).is_err()
                || !identities.insert((&package.name, &package.version, &package.source))
            {
                return Err(invalid(
                    path,
                    format!(
                        "invalid or duplicate locked package '{}'",
                        package.identity()
                    ),
                ));
            }
            let unique: BTreeSet<_> = package.dependencies.iter().collect();
            if package.checksum.as_ref().is_some_and(|checksum| {
                checksum.len() != 64
                    || !checksum
                        .bytes()
                        .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
            }) {
                return Err(invalid(
                    path,
                    format!(
                        "invalid SHA-256 checksum for '{}': expected 64 lowercase hex characters",
                        package.identity()
                    ),
                ));
            }
            if unique.len() != package.dependencies.len() {
                return Err(invalid(
                    path,
                    format!("duplicate Cargo.lock edge from '{}'", package.identity()),
                ));
            }
        }
        Ok(lock)
    }

    pub(super) fn owner<'a>(
        &'a self,
        manifest: &Path,
        name: &str,
        version: Option<&str>,
        registry: Option<&'a LockedPackage>,
    ) -> io::Result<&'a LockedPackage> {
        if let Some(package) = registry {
            return Ok(package);
        }
        let mut found = self.package.iter().filter(|package| {
            package.name == name
                && package.source.is_none()
                && version.is_none_or(|version| package.version == version)
        });
        let unique = found.next().filter(|_| found.next().is_none());
        unique.ok_or_else(|| {
            invalid(
                manifest,
                format!("Cargo.lock does not identify a unique package '{name}'"),
            )
        })
    }

    pub(super) fn dependency(
        &self,
        owner: &LockedPackage,
        name: &str,
        requirement: &VersionReq,
        git: Option<&str>,
    ) -> io::Result<&LockedPackage> {
        let source_kind = if git.is_some() { "git" } else { "registry" };
        let error = || {
            invalid(&self.path, format!(
                "Cargo.lock does not identify a unique {source_kind} dependency '{name}' matching '{requirement}' for '{}'",
                owner.identity()
            ))
        };
        let mut selected = None;
        for edge in &owner.dependencies {
            let mut parts = edge.split(' ');
            if parts.next() != Some(name) {
                continue;
            }
            let version = parts.next();
            let source = match parts.next() {
                Some(source) => Some(
                    source
                        .strip_prefix('(')
                        .and_then(|s| s.strip_suffix(')'))
                        .ok_or_else(error)?,
                ),
                None => None,
            };
            if parts.next().is_some() {
                return Err(error());
            }
            let mut candidates = self.package.iter().filter(|p| {
                p.name == name
                    && version.is_none_or(|v| v == p.version)
                    && source.is_none_or(|s| Some(s) == p.source.as_deref())
            });
            let package = candidates
                .next()
                .filter(|_| candidates.next().is_none())
                .ok_or_else(error)?;
            let matching_source = match (git, package.source.as_deref()) {
                (None, Some(source)) => {
                    source.starts_with("registry+") || source.starts_with("sparse+")
                }
                (Some(url), Some(source)) => source
                    .strip_prefix("git+")
                    .and_then(|source| source.rsplit_once('#'))
                    .is_some_and(|(repository, revision)| {
                        repository.split('?').next() == Some(url)
                            && revision.len() == 40
                            && revision.bytes().all(|byte| byte.is_ascii_hexdigit())
                    }),
                _ => false,
            };
            if matching_source
                && requirement.matches(&Version::parse(&package.version).map_err(|_| error())?)
                && selected.replace(package).is_some()
            {
                return Err(error());
            }
        }
        selected.ok_or_else(error)
    }
}
