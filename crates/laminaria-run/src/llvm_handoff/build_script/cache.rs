//! Host action receipts address observed inputs. Output trees are independently
//! addressed so reruns that produce the same bytes share one tree.

use super::*;
use std::os::unix::fs::symlink;

#[derive(Serialize, Deserialize)]
pub(super) struct Receipt {
    pub(super) output: Fingerprint,
    #[serde(default)]
    tree: Option<Fingerprint>,
    #[serde(default)]
    pub(super) frontend: Option<Fingerprint>,
    pub(super) directives: Directives,
    pub(super) compiler_inputs: CompilerInputs,
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct CompilerInputs {
    pub(super) files: BTreeMap<PathBuf, Fingerprint>,
    pub(super) paths: BTreeMap<PathBuf, PathBuf>,
    pub(super) absent_modules: BTreeSet<PathBuf>,
}

impl CompilerInputs {
    fn current(&self) -> bool {
        self.same_paths()
            && self
                .files
                .iter()
                .all(|(path, digest)| matches_digest(path, digest))
            && self.absent_modules.iter().all(|path| !path.is_file())
    }

    fn same_paths(&self) -> bool {
        self.paths
            .iter()
            .all(|(path, expected)| path.canonicalize().is_ok_and(|actual| actual == *expected))
    }

    fn observe(&self) -> io::Result<Self> {
        if !self.same_paths() {
            return Err(llvm_invalid(
                "a compiler input resolved to a different file",
            ));
        }
        Ok(Self {
            paths: self.paths.clone(),
            files: self
                .files
                .keys()
                .map(|path| {
                    let mut digest = Sha256::new();
                    io::copy(&mut fs::File::open(path)?, &mut digest)?;
                    Ok((path.clone(), digest.finalize().into()))
                })
                .collect::<io::Result<_>>()?,
            absent_modules: self
                .absent_modules
                .iter()
                .filter(|path| !path.is_file())
                .cloned()
                .collect(),
        })
    }
}

impl Receipt {
    fn tree_address(&self) -> Fingerprint {
        self.tree.unwrap_or(self.output)
    }

    fn load(path: &Path) -> Option<Self> {
        let envelope = serde_json::from_slice::<StateEnvelope>(&fs::read(path).ok()?).ok()?;
        let checksum = Sha256::digest(serde_json::to_vec(&envelope.payload).ok()?);
        if Fingerprint::from(checksum) != envelope.checksum {
            return None;
        }
        serde_json::from_value(envelope.payload).ok()
    }

    fn save(&self, path: &Path) -> io::Result<()> {
        let payload = serde_json::to_value(self)?;
        let envelope = StateEnvelope {
            checksum: Sha256::digest(serde_json::to_vec(&payload)?).into(),
            payload,
        };
        atomic_write(
            path.parent().unwrap(),
            path,
            &serde_json::to_vec(&envelope)?,
            false,
        )
    }
}

pub(super) struct Cache {
    root: PathBuf,
    _claim: fs::File,
}

impl Cache {
    pub(super) fn open(cas: &Path) -> io::Result<Self> {
        fs::create_dir_all(cas)?;
        let root = cas.canonicalize()?.join("build-scripts-v1");
        for subdir in ["actions", "observations", "trees", "views"] {
            fs::create_dir_all(root.join(subdir))?;
        }
        let claim = fs::File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(root.join("lock"))?;
        claim.lock()?;
        Ok(Self {
            root,
            _claim: claim,
        })
    }

    pub(super) fn view(&self, unit: &RustWorkspaceCrate, target: &str) -> io::Result<PathBuf> {
        let mut hash = Sha256::new();
        add_field(&mut hash, unit.manifest.as_os_str().as_encoded_bytes());
        add_field(&mut hash, target.as_bytes());
        add_field(&mut hash, &serde_json::to_vec(&unit.features)?);
        let view = self
            .root
            .join("views")
            .join(format!("{:x}", hash.finalize()));
        fs::create_dir_all(&view)?;
        Ok(view.join("out"))
    }

    pub(super) fn root(&self) -> &Path {
        &self.root
    }

    pub(super) fn evict(cas: &Path, roots: Option<&[ScriptRoot]>) -> io::Result<()> {
        if !cas.join("build-scripts-v1").is_dir() {
            return Ok(());
        }
        let cache = Self::open(cas)?;
        let actions = cache.root.join("actions");
        let trees = cache.root.join("trees");
        let mut live_actions = BTreeSet::new();
        let mut live_trees = BTreeSet::new();
        let views = cache.root.join("views");
        let live_views = roots.map(|roots| {
            roots
                .iter()
                .filter_map(|root| {
                    let view = root.view.parent()?;
                    if view.parent() != Some(views.as_path()) {
                        return None;
                    }
                    if root.action.parent() == Some(actions.as_path()) {
                        live_actions.insert(root.action.clone());
                    }
                    if root.tree.parent() == Some(trees.as_path()) {
                        live_trees.insert(root.tree.clone());
                    }
                    Some(view.to_owned())
                })
                .collect::<BTreeSet<_>>()
        });
        for view in fs::read_dir(&views)? {
            let view = view?;
            if !view.file_type()?.is_dir() {
                continue;
            }
            let view = view.path();
            if live_views
                .as_ref()
                .is_some_and(|active| !active.contains(&view))
            {
                fs::remove_dir_all(view)?;
                continue;
            }
            if let Some(tree) = child_link(&view.join("out"), &trees)? {
                live_trees.insert(tree);
            }
            if let Some(action) = child_link(&view.join("action"), &actions)? {
                if let Some(receipt) = Receipt::load(&action) {
                    live_actions.insert(action);
                    live_trees.insert(cache.tree(&receipt.tree_address()));
                }
            }
        }
        let observations = cache.root.join("observations");
        for entry in fs::read_dir(&observations)? {
            let entry = entry?;
            if entry.file_type()?.is_symlink()
                && !child_link(&entry.path(), &actions)?
                    .is_some_and(|action| live_actions.contains(&action))
            {
                fs::remove_file(entry.path())?;
            }
        }
        for entry in fs::read_dir(&actions)? {
            let entry = entry?;
            if entry.file_type()?.is_file() && !live_actions.contains(&entry.path()) {
                fs::remove_file(entry.path())?;
            }
        }
        for entry in fs::read_dir(&trees)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() && !live_trees.contains(&entry.path()) {
                fs::remove_dir_all(entry.path())?;
            }
        }
        Ok(())
    }

    fn action(
        &self,
        input: &Fingerprint,
        watched: &Fingerprint,
        compiler: &CompilerInputs,
    ) -> io::Result<PathBuf> {
        let mut digest = Sha256::new();
        add_field(&mut digest, input);
        add_field(&mut digest, watched);
        add_field(&mut digest, &serde_json::to_vec(compiler)?);
        Ok(self
            .root
            .join("actions")
            .join(format!("{:x}.json", digest.finalize())))
    }

    fn tree(&self, output: &Fingerprint) -> PathBuf {
        self.root.join("trees").join(hex(output))
    }

    pub(super) fn materialize(
        &self,
        input: Fingerprint,
        out_dir: PathBuf,
        watch: impl Fn(&Directives) -> io::Result<Fingerprint>,
        run: impl FnOnce(&Path) -> io::Result<(Directives, Fingerprint, CompilerInputs)>,
    ) -> io::Result<ScriptOutput> {
        let observations = self.root.join("observations");
        let index = observations.join(hex(&input));
        let prior = Receipt::load(&index);
        if let Some((watched, compiler)) = prior.as_ref().and_then(|prior| {
            Some((
                watch(&prior.directives).ok()?,
                prior.compiler_inputs.observe().ok()?,
            ))
        }) {
            let action = self.action(&input, &watched, &compiler)?;
            if let Some(receipt) = Receipt::load(&action) {
                let tree = self.tree(&receipt.tree_address());
                if watch(&receipt.directives)
                    .and_then(|watched| self.action(&input, &watched, &receipt.compiler_inputs))
                    .is_ok_and(|current| current == action)
                    && receipt.compiler_inputs.current()
                    && generated_tree(&tree).ok() == receipt.tree
                    && effect_addresses(&receipt.tree_address(), &receipt.directives).ok()
                        == receipt.frontend.map(|frontend| (frontend, receipt.output))
                {
                    point_view(&index, &action)?;
                    point_view(&out_dir, &tree)?;
                    point_view(&out_dir.with_file_name("action"), &action)?;
                    return Ok(ScriptOutput {
                        root: ScriptRoot {
                            view: out_dir,
                            action,
                            tree,
                        },
                        receipt,
                    });
                }
            }
        }

        let stage = Scratch::new(&self.root)?;
        let staged_out = stage.0.join("out");
        fs::create_dir(&staged_out)?;
        let previous = fs::read_link(&out_dir).ok();
        point_view(&out_dir, &staged_out)?;
        let result: io::Result<ScriptOutput> = (|| {
            let (directives, observed, compiler_inputs) = run(&staged_out)?;
            if !compiler_inputs.current() {
                return Err(llvm_invalid(
                    "compiler inputs changed while building the script",
                ));
            }
            let tree_address = generated_tree(&staged_out)?;
            let (frontend, output) = effect_addresses(&tree_address, &directives)?;
            let receipt = Receipt {
                output,
                tree: Some(tree_address),
                frontend: Some(frontend),
                directives,
                compiler_inputs,
            };
            let action = self.action(&input, &observed, &receipt.compiler_inputs)?;
            let tree = self.tree(&tree_address);
            if generated_tree(&tree).ok() != Some(tree_address) {
                match fs::symlink_metadata(&tree) {
                    Ok(entry) if entry.is_dir() => fs::remove_dir_all(&tree)?,
                    Ok(_) => fs::remove_file(&tree)?,
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error),
                }
                fs::rename(&staged_out, &tree)?;
            }
            point_view(&out_dir, &tree)?;
            receipt.save(&action)?;
            point_view(&index, &action)?;
            point_view(&out_dir.with_file_name("action"), &action)?;
            Ok(ScriptOutput {
                root: ScriptRoot {
                    view: out_dir.clone(),
                    action,
                    tree,
                },
                receipt,
            })
        })();
        if result.is_err() {
            if let Some(path) = previous {
                point_view(&out_dir, &path)?;
            } else {
                fs::remove_file(&out_dir)?;
            }
        }
        result
    }
}

fn child_link(path: &Path, parent: &Path) -> io::Result<Option<PathBuf>> {
    match fs::read_link(path) {
        Ok(target) => Ok((target.parent() == Some(parent)).then_some(target)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn point_view(view: &Path, target: &Path) -> io::Result<()> {
    if fs::read_link(view).is_ok_and(|current| current == target) {
        return Ok(());
    }
    let scratch = Scratch::new(view.parent().unwrap())?;
    let staged = scratch.0.join("view");
    symlink(target, &staged)?;
    fs::rename(staged, view)
}

fn effect_addresses(
    tree: &Fingerprint,
    directives: &Directives,
) -> io::Result<(Fingerprint, Fingerprint)> {
    let mut digest = Sha256::new();
    add_field(&mut digest, tree);
    for bytes in [
        serde_json::to_vec(&directives.cfg)?,
        serde_json::to_vec(&directives.check_cfg)?,
        serde_json::to_vec(&directives.env)?,
    ] {
        add_field(&mut digest, &bytes);
    }
    let frontend = digest.clone().finalize().into();
    add_field(&mut digest, &serde_json::to_vec(&directives.link)?);
    add_field(&mut digest, &serde_json::to_vec(&directives.metadata)?);
    Ok((frontend, digest.finalize().into()))
}

fn generated_tree(path: &Path) -> io::Result<Fingerprint> {
    let mut digest = Sha256::new();
    hash_path(path, path, true, &mut digest, &mut BTreeSet::new(), &|_| {
        false
    })?;
    Ok(digest.finalize().into())
}

pub(super) fn observe_execution(
    watch: impl Fn(&Directives) -> io::Result<Fingerprint>,
    execute: impl FnOnce() -> io::Result<Directives>,
) -> io::Result<(Directives, Fingerprint)> {
    // Include paths a successful execution could newly declare, even the
    // package-root directories omitted from default cache lookup.
    let package = Directives {
        paths: BTreeSet::from([PathBuf::from(".")]),
        ..Directives::default()
    };
    let before = watch(&package)?;
    let directives = execute()?;
    let observed = watch(&directives)?;
    if watch(&package)? != before {
        return Err(llvm_invalid(
            "package inputs changed while executing the build script",
        ));
    }
    Ok((directives, observed))
}

pub(super) fn watch(
    directives: &Directives,
    manifest_dir: &Path,
    environment: &BTreeMap<OsString, OsString>,
    exclude: &dyn Fn(&Path) -> bool,
) -> io::Result<Fingerprint> {
    let mut digest = Sha256::new();
    if directives.paths.is_empty() && directives.variables.is_empty() {
        hash_path(
            manifest_dir,
            manifest_dir,
            false,
            &mut digest,
            &mut BTreeSet::new(),
            &|path| {
                exclude(path)
                    || path.parent() == Some(manifest_dir)
                        && ["target", ".git"]
                            .iter()
                            .any(|name| path.file_name() == Some(OsStr::new(name)))
            },
        )?;
    } else {
        for path in &directives.paths {
            let watched = manifest_dir.join(path);
            if !watched.starts_with(manifest_dir)
                || watched
                    .strip_prefix(manifest_dir)
                    .unwrap()
                    .components()
                    .any(|component| component == std::path::Component::ParentDir)
            {
                return Err(llvm_invalid(format!(
                    "build script watch is outside its package: {}",
                    watched.display()
                )));
            }
            hash_path(
                &watched,
                manifest_dir,
                false,
                &mut digest,
                &mut BTreeSet::new(),
                exclude,
            )?;
        }
    }
    for key in &directives.variables {
        add_field(&mut digest, key.as_bytes());
        match environment.get(OsStr::new(key)) {
            Some(value) => {
                add_field(&mut digest, b"set");
                add_field(&mut digest, value.as_encoded_bytes());
            }
            None => add_field(&mut digest, b"unset"),
        }
    }
    Ok(digest.finalize().into())
}

fn hash_path(
    path: &Path,
    root: &Path,
    generated: bool,
    digest: &mut Sha256,
    parents: &mut BTreeSet<PathBuf>,
    exclude: &dyn Fn(&Path) -> bool,
) -> io::Result<()> {
    if exclude(path) {
        return Ok(());
    }
    let name = if generated {
        path.strip_prefix(root).unwrap()
    } else {
        path
    };
    add_field(digest, name.as_os_str().as_encoded_bytes());
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) && !generated =>
        {
            add_field(digest, b"missing");
            return Ok(());
        }
        Err(error) => return Err(error),
    };
    if !generated && metadata.is_symlink() {
        add_field(digest, b"symlink");
        add_field(digest, fs::read_link(path)?.as_os_str().as_encoded_bytes());
    }
    let canonical = if generated {
        path.to_owned()
    } else {
        match path.canonicalize() {
            Ok(path) if path.starts_with(root) => path,
            Ok(_) => {
                add_field(digest, b"outside package");
                return Ok(());
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound && metadata.is_symlink() => {
                add_field(digest, b"dangling symlink");
                return Ok(());
            }
            Err(error) => return Err(error),
        }
    };
    if exclude(&canonical) {
        return Ok(());
    }
    if !generated && metadata.is_symlink() {
        return hash_path(&canonical, root, generated, digest, parents, exclude);
    }
    if metadata.is_dir() {
        add_field(digest, b"directory");
        if !parents.insert(canonical.clone()) {
            add_field(digest, b"ancestor");
            return Ok(());
        }
        let mut children = fs::read_dir(path)?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<io::Result<Vec<_>>>()?;
        children.sort();
        for child in children {
            hash_path(&child, root, generated, digest, parents, exclude)?;
        }
        parents.remove(&canonical);
        add_field(digest, b"end directory");
    } else if metadata.is_file() {
        add_field(digest, b"file");
        let mut contents = Sha256::new();
        io::copy(&mut fs::File::open(path)?, &mut contents)?;
        add_field(digest, &contents.finalize());
    } else {
        return Err(llvm_invalid(format!(
            "unsupported build script file {}",
            path.display()
        )));
    }
    Ok(())
}

fn hex(digest: &Fingerprint) -> String {
    use std::fmt::Write as _;
    let mut result = String::with_capacity(64);
    for byte in digest {
        write!(&mut result, "{byte:02x}").unwrap();
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn step28a_watch_rejects_edits_during_discovery_and_tracks_nested_inputs() {
        let scratch = Scratch::new(&std::env::temp_dir()).unwrap();
        let package = &scratch.0;
        let environment = BTreeMap::new();
        let watched =
            |directives: &Directives| watch(directives, package, &environment, &|_| false);
        let input = package.join("templates/target/input");
        fs::create_dir_all(input.parent().unwrap()).unwrap();
        fs::write(&input, "before").unwrap();
        let default_before = watched(&Directives::default()).unwrap();
        fs::write(&input, "after").unwrap();
        assert_ne!(watched(&Directives::default()).unwrap(), default_before);

        let head = package.join(".git/HEAD");
        fs::create_dir_all(head.parent().unwrap()).unwrap();
        fs::write(&head, "before").unwrap();
        let error = observe_execution(watched, || {
            fs::write(&head, "after")?;
            Ok(Directives {
                paths: BTreeSet::from([".git/HEAD".into()]),
                ..Directives::default()
            })
        })
        .err()
        .expect("changed package cannot publish");
        assert!(error.to_string().contains("package inputs changed"));
    }

    #[test]
    fn step28a_watched_versions_reuse_actions_and_share_equal_output() {
        let scratch = Scratch::new(&std::env::temp_dir()).unwrap();
        let cache = Cache::open(&scratch.0.join("cas")).unwrap();
        let package = scratch.0.join("package");
        fs::create_dir(&package).unwrap();
        let path = package.join("input");
        let view = cache.root.join("views/out");
        let environment = BTreeMap::new();
        let watched =
            |directives: &Directives| watch(directives, &package, &environment, &|_| false);
        let run = |stage: &Path| {
            fs::write(stage.join("generated.rs"), b"const VALUE: i32 = 42;")?;
            let directives = Directives {
                paths: BTreeSet::from(["input".into()]),
                ..Directives::default()
            };
            let digest = watched(&directives)?;
            Ok((directives, digest, CompilerInputs::default()))
        };
        let key = [42; 32];
        fs::write(&path, "A").unwrap();
        let first = cache.materialize(key, view.clone(), watched, run).unwrap();
        fs::write(&path, "B").unwrap();
        let mut executed = false;
        let second = cache
            .materialize(key, view.clone(), watched, |stage| {
                executed = true;
                run(stage)
            })
            .unwrap();
        assert!(executed);
        assert_eq!(first.receipt.output, second.receipt.output);
        assert_eq!(fs::read_dir(cache.root.join("trees")).unwrap().count(), 1);
        fs::write(&path, "A").unwrap();
        let third = cache
            .materialize(key, view, watched, |_| {
                panic!("historical action with verified output should be a hit")
            })
            .unwrap();
        assert_eq!(first.receipt.output, third.receipt.output);
    }
    #[test]
    fn step28b_gc_preserves_all_current_views_and_prunes_history() {
        let scratch = Scratch::new(&std::env::temp_dir()).unwrap();
        let cas = scratch.0.join("cas");
        let cache = Cache::open(&cas).unwrap();
        let first = cache.root.join("views/first/out");
        let second = cache.root.join("views/second/out");
        let removed = cache.root.join("views/removed/out");
        fs::create_dir(first.parent().unwrap()).unwrap();
        fs::create_dir(second.parent().unwrap()).unwrap();
        fs::create_dir(removed.parent().unwrap()).unwrap();
        let save = |key, view: &Path, bytes: &[u8]| {
            cache
                .materialize(
                    [key; 32],
                    view.to_owned(),
                    |_| Ok([0; 32]),
                    |stage| {
                        fs::write(stage.join("file"), bytes)?;
                        Ok((Directives::default(), [0; 32], CompilerInputs::default()))
                    },
                )
                .unwrap()
                .root
        };
        let retired = save(1, &first, b"retired");
        let current_first = save(2, &first, b"retained");
        let current_second = save(3, &second, b"retained");
        let unreachable = save(4, &removed, b"package removed");
        let shared = current_first.tree.clone();
        assert_eq!(current_second.tree, shared);
        drop(cache);

        Cache::evict(&cas, Some(&[current_first, current_second])).unwrap();
        assert!(!retired.tree.exists());
        assert!(!unreachable.tree.exists());
        assert!(!removed.parent().unwrap().exists());
        assert_eq!(fs::read(first.join("file")).unwrap(), b"retained");
        assert_eq!(fs::read(second.join("file")).unwrap(), b"retained");
        let cache = Cache::open(&cas).unwrap();
        assert_eq!(fs::read_dir(cache.root.join("actions")).unwrap().count(), 2);
        assert_eq!(
            fs::read_dir(cache.root.join("observations"))
                .unwrap()
                .count(),
            2
        );
        assert_eq!(fs::read_dir(cache.root.join("trees")).unwrap().count(), 1);
        for (key, view) in [(2, first), (3, second)] {
            let hit = cache
                .materialize(
                    [key; 32],
                    view,
                    |_| Ok([0; 32]),
                    |_| panic!("GC removed a current action"),
                )
                .unwrap();
            assert_eq!(hit.root.tree, shared);
        }
    }
}
