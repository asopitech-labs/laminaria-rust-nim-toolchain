use super::*;

type Facts = BTreeMap<Fingerprint, Vec<u8>>;

/// All access is under the item CAS lock. Fact packs are immutable and
/// deduplicate individual content addresses across generations. Receipts use
/// a compact, atomically replaced table, with outputs published first.
pub(super) struct Packs<'a> {
    root: &'a Path,
    facts: Facts,
    pending: Facts,
    receipts: BTreeMap<Fingerprint, Fingerprint>,
    changed: bool,
}

impl<'a> Packs<'a> {
    pub(super) fn open(root: &'a Path) -> io::Result<Self> {
        let mut facts = Facts::new();
        for entry in fs::read_dir(root.join("facts"))? {
            let entry = entry?;
            let bytes = fs::read(entry.path())?;
            if hex(&Sha256::digest(&bytes).into()) != entry.file_name().to_string_lossy() {
                // A corrupted pack cannot satisfy a fact. Current inputs
                // recreate any required rows and GC drops the old pack.
                continue;
            }
            decode_facts(&bytes, &mut facts)?;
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
            receipts,
            changed: false,
        })
    }

    pub(super) fn fact(&mut self, kind: &str, payload: &[u8]) -> Fingerprint {
        let mut data = Vec::new();
        framed(&mut data, SCHEMA.as_bytes());
        framed(&mut data, IR_OUTPUT_VERSION);
        framed(&mut data, kind.as_bytes());
        framed(&mut data, payload);
        let digest = Sha256::digest(&data).into();
        if !self.facts.contains_key(&digest) {
            self.pending.entry(digest).or_insert(data);
        }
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
        }
        Ok(())
    }

    pub(super) fn get(&self, key: Fingerprint, executable: bool) -> Option<Fingerprint> {
        self.receipts.get(&key).copied().filter(|digest| {
            let path = blob_path(self.root, digest);
            (!executable || super::super::is_executable(&path)) && matches_digest(&path, digest)
        })
    }

    pub(super) fn put(
        &mut self,
        key: Fingerprint,
        data: &[u8],
        executable: bool,
        metrics: &mut ItemMetrics,
    ) -> io::Result<Fingerprint> {
        let digest = Sha256::digest(data).into();
        if let Some(expected) = self.receipts.get(&key) {
            if &digest != expected {
                return Err(invalid(format!(
                    "action {} produced digest {}, expected {}",
                    hex(&key),
                    hex(&digest),
                    hex(expected)
                )));
            }
        }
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

    pub(super) fn flush_actions(&mut self, metrics: &mut ItemMetrics) -> io::Result<()> {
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

    pub(super) fn evict(&mut self, active: Snapshot, metrics: &mut ItemMetrics) -> io::Result<()> {
        let mut blobs = BTreeSet::from([active.executable]);
        let mut actions = BTreeSet::from([active.link]);
        for symbol in active.symbols.into_values() {
            if symbol.object != [0; 32] {
                blobs.insert(symbol.object);
                actions.insert(symbol.action);
            }
        }
        for artifact in active.artifacts.into_values() {
            blobs.extend([artifact.object, artifact.output]);
            actions.extend([artifact.emit_action, artifact.seal_action]);
            for unit in artifact.units {
                actions.insert(unit.0);
                blobs.insert(unit.1);
            }
        }
        let mut retained = Facts::new();
        let roots = active
            .facts
            .into_iter()
            .map(|FactRow(_, _, digest)| digest)
            .chain(active.typed.into_values().flat_map(|receipt| {
                std::iter::once(receipt.manifest).chain(
                    receipt
                        .items
                        .into_values()
                        .flat_map(|row| [row.body, row.observations, row.evidence]),
                )
            }));
        for digest in roots {
            let fact = self
                .facts
                .remove(&digest)
                .or_else(|| retained.get(&digest).cloned())
                .ok_or_else(|| invalid(format!("missing active fact {}", hex(&digest))))?;
            retained.insert(digest, fact);
        }
        let mut packs = BTreeSet::new();
        if !retained.is_empty() {
            packs.insert(write_facts(self.root, &retained, metrics)?);
        }
        self.changed |= self.receipts.keys().any(|key| !actions.contains(key));
        self.receipts.retain(|key, _| actions.contains(key));
        self.flush_actions(metrics)?;
        remove_except(&self.root.join("facts"), &packs)?;
        remove_except(&self.root.join("blobs"), &blobs.iter().map(hex).collect())
    }
}

fn write_facts(root: &Path, facts: &Facts, metrics: &mut ItemMetrics) -> io::Result<String> {
    let mut data = Vec::new();
    for (digest, bytes) in facts {
        data.extend_from_slice(digest);
        framed(&mut data, bytes);
    }
    let digest = Sha256::digest(&data).into();
    let name = hex(&digest);
    let directory = root.join("facts");
    let path = directory.join(&name);
    if !matches_digest(&path, &digest) {
        atomic_write(root, &path, &data, false)?;
        metrics.fsyncs += 1;
        metrics.facts.record(fs::metadata(&path)?);
        sync_directory(&directory, metrics)?;
    }
    Ok(name)
}

fn decode_facts(mut data: &[u8], facts: &mut Facts) -> io::Result<()> {
    while !data.is_empty() {
        let (header, rest) = data
            .split_at_checked(40)
            .ok_or_else(|| invalid("fact pack header"))?;
        let digest = header[..32].try_into().unwrap();
        let length = u64::from_le_bytes(header[32..].try_into().unwrap()) as usize;
        let (row, rest) = rest
            .split_at_checked(length)
            .ok_or_else(|| invalid("fact pack row"))?;
        if digest != Fingerprint::from(Sha256::digest(row)) {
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
