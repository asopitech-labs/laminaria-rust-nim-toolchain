use super::*;
use std::borrow::Cow;
use std::os::unix::fs::PermissionsExt;

type Facts = BTreeMap<Fingerprint, Vec<u8>>;
const OBJECT_PACK: &str = "objects-";
const FACT_ROWS: &str = "rows-";
const PACKED: &[u8] = b"LAMINARIA-DEFLATE\0";
const MAX_PACK_COUNT: usize = 8;
const MAX_UNROOTED_BLOB_ALLOCATION: u64 = 512 * 1024;

#[derive(Debug)]
pub(super) struct PackedObjects {
    scratch: Scratch,
    _lease: File,
}

/// All access is under the item CAS lock. Fact packs are immutable and
/// deduplicate individual content addresses across generations. Receipts use
/// a compact, atomically replaced table, with outputs published first.
pub(super) struct Packs<'a> {
    root: &'a Path,
    facts: Facts,
    pending: Facts,
    objects: Facts,
    pending_objects: Facts,
    workspace: Option<Arc<PackedObjects>>,
    fact_packs: usize,
    object_packs: usize,
    receipts: BTreeMap<Fingerprint, Fingerprint>,
    changed: bool,
}

impl<'a> Packs<'a> {
    pub(super) fn open(root: &'a Path) -> io::Result<Self> {
        let mut facts = Facts::new();
        let mut fact_packs = 0;
        for entry in fs::read_dir(root.join("facts"))? {
            let entry = entry?;
            let bytes = fs::read(entry.path())?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let rows_only = name.strip_prefix(FACT_ROWS);
            if hex(&Sha256::digest(&bytes).into()) != rows_only.unwrap_or(&name) {
                // A corrupted pack cannot satisfy a fact. Current inputs
                // recreate any required rows and GC drops the old pack.
                continue;
            }
            decode_facts(&unpack(&bytes)?, &mut facts, rows_only.is_none())?;
            fact_packs += 1;
        }
        let mut objects = Facts::new();
        let mut object_packs = 0;
        for entry in fs::read_dir(root.join("blobs"))? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(digest) = name
                .to_str()
                .and_then(|name| name.strip_prefix(OBJECT_PACK))
            else {
                continue;
            };
            let bytes = fs::read(entry.path())?;
            if hex(&Sha256::digest(&bytes).into()) == digest {
                decode_facts(&unpack(&bytes)?, &mut objects, true)?;
                object_packs += 1;
            }
        }
        let mut receipts = BTreeMap::new();
        match fs::read(root.join("actions.pack")) {
            Ok(data) => {
                let (rows, remainder) = data.as_chunks::<64>();
                if !remainder.is_empty() {
                    return Err(invalid("incomplete packed action receipt"));
                }
                for row in rows {
                    let key = row[..32].try_into().unwrap();
                    let value = row[32..].try_into().unwrap();
                    if receipts.insert(key, value).is_some() {
                        return Err(invalid("duplicate packed action receipt"));
                    }
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        Ok(Self {
            root,
            facts,
            pending: Facts::new(),
            objects,
            pending_objects: Facts::new(),
            workspace: None,
            fact_packs,
            object_packs,
            receipts,
            changed: false,
        })
    }

    pub(super) fn needs_compaction(&self, active: &Snapshot) -> io::Result<bool> {
        if self.fact_packs >= MAX_PACK_COUNT || self.object_packs >= MAX_PACK_COUNT {
            return Ok(true);
        }
        let (live, _) = active_objects(active);
        let live: BTreeSet<_> = live.iter().map(hex).collect();
        let mut unrooted = 0;
        for entry in fs::read_dir(self.root.join("blobs"))? {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if !name.starts_with(OBJECT_PACK) && !live.contains(name.as_ref()) {
                unrooted += entry.metadata()?.blocks() * 512;
                if unrooted >= MAX_UNROOTED_BLOB_ALLOCATION {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    pub(super) fn batches_objects(&self) -> bool {
        self.workspace.is_some()
    }

    pub(super) fn pack_objects(&mut self, scratch: &Path) -> io::Result<Arc<PackedObjects>> {
        let cas = self.root.canonicalize()?;
        let namespace = hex(&Sha256::digest(cas.as_os_str().as_encoded_bytes()).into());
        let root = scratch.join(format!("typed-objects-{namespace}"));
        fs::create_dir_all(&root)?;
        // Creation and recovery are serialized by the CAS lock; the lease
        // keeps returned object paths readable after the lock is released.
        for entry in fs::read_dir(&root)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir()
                || !entry.file_name().to_string_lossy().starts_with("action-")
            {
                continue;
            }
            let dir = entry.path();
            match File::options().write(true).open(dir.join("lease")) {
                Ok(lease) => match lease.try_lock() {
                    Ok(()) => (),
                    Err(fs::TryLockError::WouldBlock) => continue,
                    Err(fs::TryLockError::Error(error)) => return Err(error),
                },
                Err(error) if error.kind() == io::ErrorKind::NotFound => (),
                Err(error) => return Err(error),
            }
            if let Err(error) = fs::remove_dir_all(dir) {
                if error.kind() != io::ErrorKind::NotFound {
                    return Err(error);
                }
            }
        }
        let scratch = Scratch::new(&root)?;
        let lease = File::create_new(scratch.0.join("lease"))?;
        lease.lock()?;
        let workspace = Arc::new(PackedObjects {
            scratch,
            _lease: lease,
        });
        self.workspace = Some(workspace.clone());
        Ok(workspace)
    }

    fn object_bytes(&self, digest: &Fingerprint) -> Option<&[u8]> {
        self.pending_objects
            .get(digest)
            .or_else(|| self.objects.get(digest))
            .map(Vec::as_slice)
    }

    pub(super) fn object_location(&self, digest: &Fingerprint) -> PathBuf {
        match &self.workspace {
            Some(workspace) if self.object_bytes(digest).is_some() => {
                workspace.scratch.0.join(hex(digest))
            }
            _ => blob_path(self.root, digest),
        }
    }

    pub(super) fn materialize_object(
        &self,
        digest: &Fingerprint,
        metrics: &mut ItemMetrics,
    ) -> io::Result<PathBuf> {
        let path = self.object_location(digest);
        if let (Some(_), Some(bytes)) = (&self.workspace, self.object_bytes(digest)) {
            if !path.try_exists()? {
                fs::write(&path, bytes)?;
                metrics.transient.record(fs::metadata(&path)?);
            }
        }
        Ok(path)
    }

    pub(super) fn object_scratch(&self) -> &Path {
        &self
            .workspace
            .as_ref()
            .expect("typed object workspace")
            .scratch
            .0
    }

    pub(super) fn fact_address(kind: &str, payload: &[u8]) -> Fingerprint {
        address(IR_OUTPUT_VERSION, &[kind.as_bytes(), payload])
    }

    pub(super) fn fact(&mut self, kind: &str, payload: &[u8]) -> Fingerprint {
        let digest = Self::fact_address(kind, payload);
        if self.facts.contains_key(&digest) || self.pending.contains_key(&digest) {
            return digest;
        }
        let mut data = Vec::new();
        framed(&mut data, SCHEMA.as_bytes());
        framed(&mut data, IR_OUTPUT_VERSION);
        framed(&mut data, kind.as_bytes());
        framed(&mut data, payload);
        self.pending.insert(digest, data);
        digest
    }

    pub(super) fn payload(&self, digest: &Fingerprint, kind: &str) -> Option<&[u8]> {
        let mut bytes = self.facts.get(digest)?.as_slice();
        for expected in [SCHEMA.as_bytes(), IR_OUTPUT_VERSION, kind.as_bytes()] {
            let (length, rest) = bytes.split_at_checked(8)?;
            let length = usize::try_from(u64::from_le_bytes(length.try_into().ok()?)).ok()?;
            let (field, rest) = rest.split_at_checked(length)?;
            if field != expected {
                return None;
            }
            bytes = rest;
        }
        let (length, rest) = bytes.split_at_checked(8)?;
        (u64::from_le_bytes(length.try_into().ok()?) == rest.len() as u64).then_some(rest)
    }

    pub(super) fn flush_facts(&mut self, metrics: &mut ItemMetrics) -> io::Result<()> {
        if !self.pending.is_empty() {
            write_facts(self.root, &self.pending, metrics)?;
            self.facts.append(&mut self.pending);
            self.fact_packs += 1;
        }
        Ok(())
    }

    pub(super) fn get(&self, key: Fingerprint, executable: bool) -> Option<Fingerprint> {
        self.receipts.get(&key).copied().filter(|digest| {
            if !executable && self.workspace.is_some() && self.object_bytes(digest).is_some() {
                return true;
            }
            let path = blob_path(self.root, digest);
            (!executable || super::super::is_executable(&path)) && matches_digest(&path, digest)
        })
    }

    pub(super) fn put_object(
        &mut self,
        key: Fingerprint,
        bytes: &[u8],
        metrics: &mut ItemMetrics,
    ) -> io::Result<Fingerprint> {
        if self.workspace.is_none() {
            return self.put(key, bytes, false, metrics);
        }
        let digest = Sha256::digest(bytes).into();
        self.verify_receipt(key, digest)?;
        if self.object_bytes(&digest).is_none()
            && !matches_digest(&blob_path(self.root, &digest), &digest)
        {
            self.pending_objects.insert(digest, bytes.to_vec());
            self.changed = true;
        }
        self.changed |= self.receipts.insert(key, digest).is_none();
        Ok(digest)
    }

    pub(super) fn put(
        &mut self,
        key: Fingerprint,
        data: &[u8],
        executable: bool,
        metrics: &mut ItemMetrics,
    ) -> io::Result<Fingerprint> {
        let digest = Sha256::digest(data).into();
        self.verify_receipt(key, digest)?;
        let path = blob_path(self.root, &digest);
        if !matches_digest(&path, &digest) || (executable && !super::super::is_executable(&path)) {
            publish(self.root, &path, data, &digest, executable)?;
            metrics.fsyncs += 1;
            self.changed = true;
            let files = if executable {
                &mut metrics.executable
            } else {
                &mut metrics.objects
            };
            files.record(fs::metadata(&path)?);
        }
        if !matches_digest(&path, &digest) {
            return Err(invalid(format!("unverified CAS output {}", hex(&digest))));
        }
        self.changed |= self.receipts.insert(key, digest).is_none();
        Ok(digest)
    }

    pub(super) fn put_staged(
        &mut self,
        key: Fingerprint,
        staged: &Path,
        executable: bool,
        metrics: &mut ItemMetrics,
    ) -> io::Result<Fingerprint> {
        // The linker or archiver has exited. Keep only a read descriptor
        // here so another child can execute the inode as soon as it is named.
        let mut file = File::open(staged)?;
        let mut hash = Sha256::new();
        io::copy(&mut file, &mut hash)?;
        let digest = hash.finalize().into();
        self.verify_receipt(key, digest)?;
        let path = blob_path(self.root, &digest);
        if !matches_digest(&path, &digest) || (executable && !super::super::is_executable(&path)) {
            let mode = if executable {
                0o755
            } else {
                file.metadata()?.permissions().mode() & 0o666
            };
            file.set_permissions(fs::Permissions::from_mode(mode))?;
            file.sync_all()?;
            metrics.fsyncs += 1;
            fs::rename(staged, &path)?;
            self.changed = true;
            let files = if executable {
                &mut metrics.executable
            } else {
                &mut metrics.objects
            };
            files.record(file.metadata()?);
        } else {
            metrics.transient.record(file.metadata()?);
        }
        self.changed |= self.receipts.insert(key, digest).is_none();
        Ok(digest)
    }

    fn verify_receipt(&self, key: Fingerprint, digest: Fingerprint) -> io::Result<()> {
        if let Some(expected) = self
            .receipts
            .get(&key)
            .filter(|expected| **expected != digest)
        {
            return Err(invalid(format!(
                "action {} produced digest {}, expected {}",
                hex(&key),
                hex(&digest),
                hex(expected)
            )));
        }
        Ok(())
    }

    pub(super) fn flush_actions(&mut self, metrics: &mut ItemMetrics) -> io::Result<()> {
        if !self.pending_objects.is_empty() {
            write_pack(
                self.root,
                "blobs",
                OBJECT_PACK,
                &self.pending_objects,
                metrics,
                |m| &mut m.objects,
            )?;
            self.objects.append(&mut self.pending_objects);
            self.object_packs += 1;
        }
        if self.changed {
            sync_directory(&self.root.join("blobs"), metrics)?;
            let mut data = Vec::with_capacity(64 * self.receipts.len());
            for (key, digest) in &self.receipts {
                data.extend_from_slice(key);
                data.extend_from_slice(digest);
            }
            atomic_write(self.root, &self.root.join("actions.pack"), &data, false)?;
            metrics.fsyncs += 1;
            metrics
                .index
                .record(fs::metadata(self.root.join("actions.pack"))?);
            sync_directory(self.root, metrics)?;
            self.changed = false;
        }
        Ok(())
    }

    pub(super) fn evict(&mut self, active: &Snapshot, metrics: &mut ItemMetrics) -> io::Result<()> {
        let (blobs, actions) = active_objects(active);
        let live_facts = active_facts(active).collect::<BTreeSet<_>>();
        // Missing facts are cache misses for their owning scope. Retain the
        // surviving rows even when an unrequested scope cannot be restored.
        let retained = self
            .facts
            .iter()
            .filter(|(digest, _)| live_facts.contains(*digest))
            .map(|(digest, value)| (*digest, value.clone()))
            .collect::<Facts>();
        let mut packs = BTreeSet::new();
        if !retained.is_empty() {
            packs.insert(write_facts(self.root, &retained, metrics)?);
        }
        self.changed |= self.receipts.keys().any(|key| !actions.contains(key));
        self.receipts.retain(|key, _| actions.contains(key));
        self.flush_actions(metrics)?;
        remove_except(&self.root.join("facts"), &packs)?;
        self.facts = retained;
        self.fact_packs = packs.len();
        self.objects.retain(|digest, _| blobs.contains(digest));
        let mut keep = blobs.iter().map(hex).collect::<BTreeSet<_>>();
        self.object_packs = usize::from(!self.objects.is_empty());
        if !self.objects.is_empty() {
            keep.insert(write_pack(
                self.root,
                "blobs",
                OBJECT_PACK,
                &self.objects,
                metrics,
                |m| &mut m.objects,
            )?);
        }
        remove_except(&self.root.join("blobs"), &keep)
    }
}

fn active_objects(active: &Snapshot) -> (BTreeSet<Fingerprint>, BTreeSet<Fingerprint>) {
    let mut blobs = BTreeSet::from([active.executable]);
    let mut actions = BTreeSet::from([active.link]);
    for symbol in active.symbols.values() {
        if symbol.object != [0; 32] {
            blobs.insert(symbol.object);
            actions.insert(symbol.action);
        }
    }
    for artifact in active.artifacts.values() {
        blobs.extend([artifact.object, artifact.output]);
        actions.extend([artifact.emit_action, artifact.seal_action]);
        for unit in &artifact.units {
            actions.insert(unit.0);
            blobs.insert(unit.1);
        }
    }
    (blobs, actions)
}

fn active_facts(active: &Snapshot) -> impl Iterator<Item = Fingerprint> + '_ {
    active
        .facts
        .iter()
        .map(|FactRow(_, _, digest)| *digest)
        .chain(active.typed.values().flat_map(|receipt| {
            std::iter::once(receipt.manifest)
                .chain(receipt.object_partition.iter().map(|address| address.0))
                .chain(receipt.test_coverage.iter().map(|address| address.0))
                .chain(
                    receipt
                        .items
                        .values()
                        .flat_map(|row| [row.body, row.observations, row.evidence]),
                )
        }))
}

fn write_facts(root: &Path, facts: &Facts, metrics: &mut ItemMetrics) -> io::Result<String> {
    let mut data = Vec::new();
    for row in facts.values() {
        framed(&mut data, row);
    }
    write_packed_bytes(root, "facts", FACT_ROWS, &data, metrics, |m| &mut m.facts)
}

fn write_pack(
    root: &Path,
    directory: &str,
    prefix: &str,
    facts: &Facts,
    metrics: &mut ItemMetrics,
    files: fn(&mut ItemMetrics) -> &mut GeneratedFiles,
) -> io::Result<String> {
    let mut data = Vec::new();
    for (digest, bytes) in facts {
        data.extend_from_slice(digest);
        framed(&mut data, bytes);
    }
    write_packed_bytes(root, directory, prefix, &data, metrics, files)
}

fn write_packed_bytes(
    root: &Path,
    directory: &str,
    prefix: &str,
    data: &[u8],
    metrics: &mut ItemMetrics,
    files: fn(&mut ItemMetrics) -> &mut GeneratedFiles,
) -> io::Result<String> {
    let data = compact(data);
    let digest = Sha256::digest(&data).into();
    let name = format!("{prefix}{}", hex(&digest));
    let directory = root.join(directory);
    let path = directory.join(&name);
    if !matches_digest(&path, &digest) {
        atomic_write(root, &path, &data, false)?;
        metrics.fsyncs += 1;
        files(metrics).record(fs::metadata(&path)?);
        sync_directory(&directory, metrics)?;
    }
    Ok(name)
}

pub(super) fn compact(data: &[u8]) -> Cow<'_, [u8]> {
    if data.len() >= 4096 {
        let compressed = miniz_oxide::deflate::compress_to_vec_zlib(data, 6);
        if compressed.len() + PACKED.len() + 8 < data.len() {
            let mut encoded = PACKED.to_vec();
            encoded.extend_from_slice(&(data.len() as u64).to_le_bytes());
            encoded.extend_from_slice(&compressed);
            return Cow::Owned(encoded);
        }
    }
    Cow::Borrowed(data)
}

pub(super) fn unpack(data: &[u8]) -> io::Result<Cow<'_, [u8]>> {
    let Some(compressed) = data.strip_prefix(PACKED) else {
        return Ok(Cow::Borrowed(data));
    };
    let (length, compressed) = compressed
        .split_at_checked(8)
        .ok_or_else(|| invalid("packed length is missing"))?;
    let length = usize::try_from(u64::from_le_bytes(length.try_into().unwrap()))
        .map_err(|_| invalid("packed length exceeds address space"))?;
    let decoded = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(compressed, length)
        .map_err(|_| invalid("corrupt compressed pack"))?;
    if decoded.len() != length {
        return Err(invalid("packed length disagrees with decoded size"));
    }
    Ok(Cow::Owned(decoded))
}

pub(super) fn remove_stages(root: &Path) -> io::Result<()> {
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(".stage-") {
            let kind = entry.file_type()?;
            if kind.is_file() {
                fs::remove_file(entry.path())?;
            } else if name.starts_with(".stage-native-") && kind.is_dir() {
                fs::remove_dir_all(entry.path())?;
            }
        }
    }
    Ok(())
}

fn decode_facts(mut data: &[u8], facts: &mut Facts, includes_digest: bool) -> io::Result<()> {
    while !data.is_empty() {
        let (stored, rest) = data
            .split_at_checked(if includes_digest { 32 } else { 0 })
            .ok_or_else(|| invalid("fact pack header"))?;
        let (length, rest) = rest
            .split_at_checked(8)
            .ok_or_else(|| invalid("fact pack length"))?;
        let length = usize::try_from(u64::from_le_bytes(length.try_into().unwrap()))
            .map_err(|_| invalid("fact pack row exceeds address space"))?;
        let (row, rest) = rest
            .split_at_checked(length)
            .ok_or_else(|| invalid("fact pack row"))?;
        let digest = Fingerprint::from(Sha256::digest(row));
        if includes_digest && stored != digest {
            return Err(invalid("fact pack row digest"));
        }
        facts.entry(digest).or_insert_with(|| row.to_vec());
        data = rest;
    }
    Ok(())
}

fn remove_except(directory: &Path, keep: &BTreeSet<String>) -> io::Result<()> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        if entry.file_type()?.is_file()
            && !keep.contains(entry.file_name().to_string_lossy().as_ref())
        {
            fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

pub(super) fn sync_directory(dir: &Path, metrics: &mut ItemMetrics) -> io::Result<()> {
    File::open(dir)?.sync_all()?;
    metrics.fsyncs += 1;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_fact_packs_from_both_formats() {
        let scratch = Scratch::new(&std::env::temp_dir()).unwrap();
        for directory in ["facts", "blobs"] {
            fs::create_dir(scratch.0.join(directory)).unwrap();
        }
        let old = b"existing body".to_vec();
        let new = b"edited body".to_vec();
        let old_id = Sha256::digest(&old).into();
        let new_id = Sha256::digest(&new).into();
        let mut metrics = ItemMetrics::default();

        write_pack(
            &scratch.0,
            "facts",
            "",
            &[(old_id, old.clone())].into(),
            &mut metrics,
            |m| &mut m.facts,
        )
        .unwrap();
        write_facts(
            &scratch.0,
            &[(old_id, old.clone()), (new_id, new.clone())].into(),
            &mut metrics,
        )
        .unwrap();

        let packs = Packs::open(&scratch.0).unwrap();
        assert_eq!(packs.fact_packs, 2);
        assert_eq!(packs.facts, [(old_id, old), (new_id, new)].into());
    }
}
