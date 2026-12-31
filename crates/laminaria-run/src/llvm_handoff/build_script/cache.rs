//! Host action receipts address observed inputs. Output trees are independently
//! addressed so reruns that produce the same bytes share one tree.

use super::*;
use std::os::unix::fs::symlink;

#[derive(Serialize, Deserialize)]
pub(super) struct Receipt {
    pub(super) output: Fingerprint,
    pub(super) directives: Directives,
}

impl Receipt {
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

    fn action(&self, input: &Fingerprint, watched: &Fingerprint) -> PathBuf {
        let mut digest = Sha256::new();
        add_field(&mut digest, input);
        add_field(&mut digest, watched);
        self.root
            .join("actions")
            .join(format!("{:x}.json", digest.finalize()))
    }

    fn tree(&self, output: &Fingerprint) -> PathBuf {
        self.root.join("trees").join(hex(output))
    }

    pub(super) fn materialize(
        &self,
        input: Fingerprint,
        out_dir: PathBuf,
        watch: impl Fn(&Directives) -> io::Result<Fingerprint>,
        run: impl FnOnce(&Path) -> io::Result<(Directives, Fingerprint)>,
    ) -> io::Result<ScriptOutput> {
        let observations = self.root.join("observations");
        let index = observations.join(hex(&input));
        let prior = Receipt::load(&index);
        if let Some(watched) = prior
            .as_ref()
            .and_then(|prior| watch(&prior.directives).ok())
        {
            let action = self.action(&input, &watched);
            if let Some(receipt) = Receipt::load(&action) {
                let tree = self.tree(&receipt.output);
                if watch(&receipt.directives)
                    .is_ok_and(|watched| self.action(&input, &watched) == action)
                    && generated_input(&tree, &receipt.directives).ok() == Some(receipt.output)
                {
                    point_view(&out_dir, &tree)?;
                    return Ok(ScriptOutput { out_dir, receipt });
                }
            }
        }

        let stage = Scratch::new(&self.root)?;
        let staged_out = stage.0.join("out");
        fs::create_dir(&staged_out)?;
        let previous = fs::read_link(&out_dir).ok();
        point_view(&out_dir, &staged_out)?;
        let result: io::Result<Receipt> = (|| {
            let (directives, observed) = run(&staged_out)?;
            let output = generated_input(&staged_out, &directives)?;
            let receipt = Receipt { output, directives };
            let action = self.action(&input, &observed);
            let tree = self.tree(&receipt.output);
            if generated_input(&tree, &receipt.directives).ok() != Some(receipt.output) {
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
            Ok(receipt)
        })();
        if result.is_err() {
            if let Some(path) = previous {
                point_view(&out_dir, &path)?;
            } else {
                fs::remove_file(&out_dir)?;
            }
        }
        Ok(ScriptOutput {
            out_dir,
            receipt: result?,
        })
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

fn generated_input(path: &Path, directives: &Directives) -> io::Result<Fingerprint> {
    let mut digest = Sha256::new();
    for bytes in [
        serde_json::to_vec(&directives.cfg)?,
        serde_json::to_vec(&directives.check_cfg)?,
        serde_json::to_vec(&directives.env)?,
        serde_json::to_vec(&directives.link)?,
    ] {
        add_field(&mut digest, &bytes);
    }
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
            Ok((directives, digest))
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
}
