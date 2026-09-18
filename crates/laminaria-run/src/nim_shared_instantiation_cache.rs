//! Issue #84: type design for the `NimBuildInvocation`-spanning shared
//! cache store proposed in issue #83's mitigation 4. This module defines
//! *types and pure functions only* -- the cache key shape, the physical
//! layout, and the invalidation predicate -- per issue #84's own
//! non-goal ("実装着手そのもの...次のフェーズで別issueとして実装する").
//! Nothing here is wired into `nim_wrapper.rs`, `store.rs`, or any build
//! path.
//!
//! # Scope: this issue is subordinate to issue #67
//!
//! issue #84's own body was corrected after opening: the cache this
//! module designs is exactly the kind of "state that outlives a single
//! build invocation" issue #67 is investigating the feasibility of (see
//! issue #84's own comment
//! <https://github.com/asopitech-labs/laminaria-rust-nim-toolchain/issues/84#issuecomment-5724711373>).
//! Per that correction, this module stays at the design/key-shape level
//! and does not claim adoption is warranted -- whether the cache is ever
//! actually built is contingent on issue #67's own state-retention
//! feasibility conclusion, not decided here. The type definitions below
//! exist so a future adoption decision has a concrete shape to adopt
//! (or to reject), not as evidence that adoption is already justified.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Concern #1's key: `NimInstantiationKey`'s own 3-tuple identity
/// (declaration id, type arguments, const-generic values -- issue #76's
/// own confirmed shape, with call-site information *deliberately
/// excluded*: issue #76's investigation found `nim c` itself mixes an
/// unrelated 4th element, "which module first referenced this
/// instantiation," into its own internal identity, which is exactly the
/// Cgu-shaped instability issue #71 A9 already ruled out on the Rust
/// side). This module does not redefine that 3-tuple itself (out of this
/// issue's scope -- it is a Nim-frontend/semantic-analysis concept, not a
/// cache-storage concept); it only assumes a stable, comparable
/// serialization of it exists by the time a `GeneratedCModule` needs a
/// cache key.
pub type NimInstantiationKeyDigest = String;

/// Concern #1: the cache key for one cached `GeneratedCModule`, extending
/// `NimInstantiationKey`'s 3-tuple with the two axes issue #84's own body
/// names as necessary beyond it: target parameters (ABI/CPU) and a
/// content hash of the actual Nim source involved. Structurally this
/// mirrors `reuse::ArtifactIdentityKey` (`source_digest_sha256` +
/// `toolchain_digest_sha256` + `target_identity`), reused as a *pattern*,
/// not as a shared type. `ArtifactIdentityKey` identifies one entire
/// `Run` (a whole `cargo`/`nim` invocation's worth of source roots); this
/// key identifies one `GeneratedCModule` (one `NimInstantiationKey`'s
/// worth of generated C) -- a strictly finer grain, matching this
/// crate's own existing precedent of NOT collapsing genuinely different
/// abstraction levels into one type (`laminaria-ir`'s `InstantiationKey`
/// vs. `laminaria-run`'s own Run-level identity key are kept separate for
/// the identical reason). Reusing `ArtifactIdentityKey` directly would
/// force it to carry two unrelated concepts (per-Run identity and
/// per-`GeneratedCModule` identity) under one name.
///
/// **Content-addressed**: two `GeneratedCModuleCacheKey` values compare
/// equal (and therefore hash-collide into the same cache slot) exactly
/// when their `Ord`/`Hash`/`Eq` fields agree -- there is no "invalidation
/// timestamp" field to go stale; a cache entry is either the right
/// content-addressed answer to `look_up`'s key or it is not stored at
/// all under that key.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct GeneratedCModuleCacheKey {
    /// `NimInstantiationKey`'s own 3-tuple, serialized and hashed by the
    /// caller (this module does not import a Nim-frontend crate to avoid
    /// a dependency this issue's own scope does not require).
    pub instantiation_key_digest: NimInstantiationKeyDigest,
    /// SHA-256 of the actual Nim source content the instantiation was
    /// compiled from -- reuses `reuse::hash_source_roots`'s own content-
    /// not-mtime discipline (issue #7's own reasoning: a `touch`-only
    /// edit must not appear as a cache miss). Distinct from
    /// `instantiation_key_digest` because two different source revisions
    /// can produce the SAME `NimInstantiationKey` 3-tuple (same
    /// declaration id/type args/const-generics) while genuinely differing
    /// in generated-C content -- a source-content change to a generic
    /// declaration's *body* does not change the identity of instances
    /// that used to call it, but does change what a fresh instantiation
    /// would generate.
    pub source_digest_sha256: String,
    /// ABI/target triple.
    pub target_triple: String,
    /// Target CPU/ABI detail beyond the triple (e.g. Nim's own `--cpu`/
    /// `--os`/`--mm` selections that affect generated-C shape) -- kept as
    /// a single opaque string rather than a further-structured type,
    /// matching this module's own minimal-scope discipline (a future
    /// implementation can refine this if a real need to distinguish
    /// sub-fields arises; issue #84's own non-goal rules out speculative
    /// structure here).
    pub target_parameter_digest: String,
    /// The resolved Nim compiler's own executable digest (mirrors
    /// `reuse::ArtifactIdentityKey::toolchain_digest_sha256`'s exact
    /// reasoning: a version STRING is not enough, issue #7's own
    /// multi-version safety rule requires the exact resolved binary's
    /// identity). `None` is a valid key component but -- per concern #3
    /// below -- forces a cache MISS, matching `reuse::decide_reuse`'s own
    /// "unknown must fail closed" rule.
    pub nim_compiler_digest_sha256: Option<String>,
}

/// Computes the SHA-256 digest of a `GeneratedCModule`'s source file
/// content, for use as `GeneratedCModuleCacheKey::source_digest_sha256`.
/// Content-based (not mtime-based), mirroring
/// `reuse::hash_source_roots`'s own reasoning -- kept as a single-file
/// hash here (not `reuse::hash_source_roots`'s multi-file directory walk)
/// because a `GeneratedCModule`'s cache identity is scoped to exactly the
/// one Nim source unit an instantiation was compiled from, not an entire
/// source tree.
pub fn hash_generated_c_module_source(nim_source: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(nim_source);
    format!("{:x}", hasher.finalize())
}

/// Concern #2: where the shared cache lives on disk. A closed enum (not a
/// raw `PathBuf` a caller constructs ad hoc) so "which scope did this
/// entry come from" is a checkable fact rather than something a reader
/// has to infer from a path string -- matching this crate's own
/// `Diagnostic`/`InvalidationReason` discipline of naming decisions as
/// closed, matchable values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheScope {
    /// User-scoped (`~/.cache/laminaria`-equivalent): shared across every
    /// project on the machine. Chosen as the DEFAULT below because the
    /// cached content (standard-library-derived `GeneratedCModule`s,
    /// issue #76's own measured case) is not project-specific -- two
    /// unrelated projects on the same machine, both using Nim's standard
    /// library, produce byte-identical `GeneratedCModule`s (issue #76's
    /// own confirmed finding), so scoping the cache per-project would
    /// forfeit exactly the cross-project sharing this issue's own
    /// motivation (issue #83 mitigation 4) targets.
    UserScoped,
    /// Project-local (inside the repository/workspace being built).
    /// Exists as an explicit alternative for a caller that wants the
    /// cache to travel with a checked-out project (e.g. a CI runner with
    /// no persistent home directory across jobs) -- not the default, but
    /// a real, supported scope, not a hypothetical this module leaves
    /// unaddressed.
    ProjectLocal,
}

/// Concern #2: resolves `scope` to the actual root directory the cache
/// lives under. Deliberately does NOT create the directory (a pure path
/// function, matching `store::run_dir`'s own separation of "compute the
/// path" from "write to it") -- callers combine this with
/// `std::fs::create_dir_all` when they actually write, same as
/// `store::write_run` does for `runs_root`.
///
/// `laminaria_home` is the caller-supplied equivalent of `$HOME` (or a
/// `LAMINARIA_HOME`-style override) rather than this function reading an
/// environment variable itself -- keeps this a pure, testable function,
/// matching `reuse.rs`'s and `store.rs`'s own existing pattern of taking
/// every external input as an explicit parameter instead of reading
/// process-global state internally.
pub fn cache_root(scope: CacheScope, laminaria_home: &Path, project_root: &Path) -> PathBuf {
    match scope {
        CacheScope::UserScoped => laminaria_home.join("nim-instantiation-cache"),
        CacheScope::ProjectLocal => project_root.join(".laminaria-cache/nim-instantiation-cache"),
    }
}

/// Concern #2: the on-disk path for one cache entry, content-addressed by
/// splitting the key's digest into a 2-character shard prefix (matching
/// this project's own `reuse::short_digest`-adjacent practice of never
/// putting an unbounded number of files flat in one directory --
/// standard content-addressed-store sharding, the same technique Git's
/// own loose-object store and `sccache` use, cited in issue #67's own
/// prior-art research thread) plus the rest of the digest as the
/// filename. The full `GeneratedCModuleCacheKey` is serialized
/// (JSON, matching this crate's existing `store.rs`/`reuse.rs`
/// convention of JSON for structured on-disk records) alongside the
/// cached `.c` content itself as a sidecar `.key.json` file, so a cache
/// entry is self-describing (a reader can verify which key produced it
/// without re-deriving the digest) -- mirrors `store.rs`'s own
/// `run.json`-alongside-raw-evidence layout.
pub fn cache_entry_paths(root: &Path, key: &GeneratedCModuleCacheKey) -> CacheEntryPaths {
    let digest = content_address_digest(key);
    let shard = &digest[..2.min(digest.len())];
    let rest = &digest[2.min(digest.len())..];
    let entry_dir = root.join(shard);
    CacheEntryPaths {
        generated_c_path: entry_dir.join(format!("{rest}.c")),
        key_metadata_path: entry_dir.join(format!("{rest}.key.json")),
    }
}

/// The two files one cache entry consists of -- named fields (not a
/// tuple) so a caller cannot accidentally swap which path is which.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheEntryPaths {
    pub generated_c_path: PathBuf,
    pub key_metadata_path: PathBuf,
}

/// Combines every field of `GeneratedCModuleCacheKey` into one content
/// address (a single hex digest), independent of `Ord`/`Hash`'s own
/// derived field order -- kept as its own function (not
/// `#[derive(Hash)]`-based) because a on-disk path must be a stable,
/// portable digest string, not whatever `std::hash::Hash`'s
/// implementation-defined byte layout happens to produce (that trait
/// explicitly makes no cross-run/cross-version stability guarantee,
/// unlike a real hash function applied to a canonical byte
/// serialization).
fn content_address_digest(key: &GeneratedCModuleCacheKey) -> String {
    let mut hasher = Sha256::new();
    hasher.update(key.instantiation_key_digest.as_bytes());
    hasher.update(b"\0");
    hasher.update(key.source_digest_sha256.as_bytes());
    hasher.update(b"\0");
    hasher.update(key.target_triple.as_bytes());
    hasher.update(b"\0");
    hasher.update(key.target_parameter_digest.as_bytes());
    hasher.update(b"\0");
    hasher.update(
        key.nim_compiler_digest_sha256
            .as_deref()
            .unwrap_or("unresolved")
            .as_bytes(),
    );
    format!("{:x}", hasher.finalize())
}

/// Concern #2 (exclusion control): the same idempotent-registration
/// principle issue #82 confirmed for A11/`LinkSymbol` and N6 --
/// "同一の(識別子, リンケージ)への登録操作は冪等であり、複数の...出力が
/// 並列に到達しても...挿入は一意なキーの下で1回のみ確定する" -- applies
/// here directly: this cache's key IS content-addressed, so two
/// concurrent `NimBuildInvocation`s racing to write the SAME key are
/// racing to write byte-identical content (by construction -- the key
/// includes the source digest, so two different contents cannot share a
/// key). This makes a full mutex/lock-file unnecessary for CORRECTNESS
/// (a "last write wins" race between two writers of identical bytes is
/// harmless) -- the standard content-addressed-store technique (Git's
/// loose objects, `sccache`, Nix store paths) of writing to a temp file
/// in the same directory then atomically renaming into place, which this
/// closed enum documents as the two viable strategies rather than
/// picking one prematurely (issue #84's own non-goal rules out
/// implementation, only the strategy CHOICE is a design decision worth
/// recording now).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConcurrentWriteStrategy {
    /// Write to `<entry_dir>/.tmp-<random>` then `rename()` into the
    /// final path -- POSIX `rename()` is atomic within the same
    /// filesystem, so a concurrent reader either sees the old absent
    /// state or the fully-written new file, never a partial write. The
    /// content-addressing property above means a second writer racing to
    /// produce the SAME key is writing the same bytes, so an overwrite
    /// (rather than a "first writer wins" lock) is a safe, sufficient
    /// resolution.
    AtomicRenameOverwrite,
    /// A lock file per shard directory (not per entry), held only for the
    /// duration of the rename -- a more conservative alternative if a
    /// future implementation finds atomic rename alone insufficient on a
    /// specific filesystem (e.g. network filesystems where POSIX rename
    /// atomicity is not guaranteed, per `NimBuildInvocation`'s own
    /// single-host assumption named in issue #84's own body -- this
    /// alternative exists mainly for portability defense-in-depth, not
    /// because the single-host case is believed to need it).
    ShardDirectoryLockFile,
}

/// Concern #3: invalidation is a direct, structural consequence of
/// content-addressing, not a separate mechanism to design: a
/// `GeneratedCModuleCacheKey` with different `source_digest_sha256`,
/// `target_parameter_digest`, or `nim_compiler_digest_sha256` IS a
/// different cache slot -- there is nothing to "invalidate" in the sense
/// of marking an existing entry stale, because a changed input simply
/// looks up a different (initially-absent) key. This function exists to
/// make that structural fact into a checkable, closed-enum answer
/// (matching this module's own `CacheScope`/`ConcurrentWriteStrategy`
/// discipline) for a caller that wants to explain WHY a lookup missed --
/// the direct analogue of `reuse::decide_reuse`'s own "every hit/miss can
/// be explained from identity differences" rule, applied to this cache's
/// finer key.
pub fn explain_miss(
    previous: &GeneratedCModuleCacheKey,
    candidate: &GeneratedCModuleCacheKey,
) -> Vec<CacheMissReason> {
    let mut reasons = Vec::new();
    if previous.instantiation_key_digest != candidate.instantiation_key_digest {
        reasons.push(CacheMissReason::InstantiationKeyChanged);
    }
    if previous.source_digest_sha256 != candidate.source_digest_sha256 {
        reasons.push(CacheMissReason::SourceContentChanged);
    }
    if previous.target_triple != candidate.target_triple
        || previous.target_parameter_digest != candidate.target_parameter_digest
    {
        reasons.push(CacheMissReason::TargetParametersChanged);
    }
    if previous.nim_compiler_digest_sha256 != candidate.nim_compiler_digest_sha256
        || previous.nim_compiler_digest_sha256.is_none()
    {
        // "unresolved -> fail closed" mirrors reuse::decide_reuse's exact
        // rule for toolchain_digest_sha256: an unresolved compiler digest
        // is treated as a difference even if both sides happen to be
        // None, since "unknown" must never be silently treated as "safe
        // to reuse."
        reasons.push(CacheMissReason::NimCompilerChanged);
    }
    reasons
}

/// Closed set of reasons `explain_miss` can report -- see
/// `crates::invalidation` (issue #87's `A6InvalidationReason`/
/// `A9InvalidationReason`) for the same "closed enum naming why a cache
/// missed" discipline applied one layer up the Rust-side pipeline; this
/// is the Nim-side, `GeneratedCModule`-scoped analogue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheMissReason {
    InstantiationKeyChanged,
    SourceContentChanged,
    TargetParametersChanged,
    NimCompilerChanged,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_key(source: &str) -> GeneratedCModuleCacheKey {
        GeneratedCModuleCacheKey {
            instantiation_key_digest: "decl-id|[]|[]".to_string(),
            source_digest_sha256: hash_generated_c_module_source(source.as_bytes()),
            target_triple: "x86_64-unknown-linux-gnu".to_string(),
            target_parameter_digest: "cpu=amd64,mm=orc".to_string(),
            nim_compiler_digest_sha256: Some("nimcompilerdigest".to_string()),
        }
    }

    #[test]
    fn identical_source_content_produces_the_same_cache_key() {
        let a = sample_key("proc foo() = discard");
        let b = sample_key("proc foo() = discard");
        assert_eq!(
            a, b,
            "identical inputs must produce identical, content-addressed keys"
        );
    }

    #[test]
    fn a_source_content_change_produces_a_different_key_and_a_source_content_changed_reason() {
        let before = sample_key("proc foo() = discard");
        let after = sample_key("proc foo() = echo 1");
        assert_ne!(before, after);
        assert_eq!(
            explain_miss(&before, &after),
            vec![CacheMissReason::SourceContentChanged]
        );
    }

    #[test]
    fn an_unresolved_nim_compiler_digest_fails_closed() {
        let mut before = sample_key("proc foo() = discard");
        let after = before.clone();
        before.nim_compiler_digest_sha256 = None;
        // Both sides None would also fail closed -- test the more subtle
        // case (one resolved, one not) since that is the actual scenario
        // reuse::decide_reuse's own doc comment warns about ("unknown
        // must fail closed").
        assert_eq!(
            explain_miss(&before, &after),
            vec![CacheMissReason::NimCompilerChanged]
        );
    }

    #[test]
    fn no_difference_produces_no_miss_reasons() {
        let key = sample_key("proc foo() = discard");
        assert!(explain_miss(&key, &key).is_empty());
    }

    #[test]
    fn cache_entry_paths_shard_by_the_first_two_digest_characters() {
        let key = sample_key("proc foo() = discard");
        let root = Path::new("/cache-root");
        let paths = cache_entry_paths(root, &key);

        let digest = content_address_digest(&key);
        let expected_shard = &digest[..2];
        assert!(paths
            .generated_c_path
            .starts_with(root.join(expected_shard)));
        assert!(paths
            .key_metadata_path
            .starts_with(root.join(expected_shard)));
        assert_ne!(paths.generated_c_path, paths.key_metadata_path);
    }

    #[test]
    fn user_scoped_and_project_local_roots_are_distinct_and_do_not_collide_with_run_store() {
        let home = Path::new("/home/user/.laminaria");
        let project = Path::new("/workspace/my-project");

        let user_root = cache_root(CacheScope::UserScoped, home, project);
        let project_root = cache_root(CacheScope::ProjectLocal, home, project);

        assert_ne!(user_root, project_root);
        // Neither root is named "runs" nor lives under a project's own
        // build output directory in a way that could collide with
        // store::run_dir's `<runs_root>/<run_id>/` layout -- this is a
        // structural assertion on THIS module's own chosen naming, not a
        // read of store.rs's actual configured runs_root (which is a
        // caller-supplied path this module has no access to and must not
        // assume a specific value for).
        assert!(!user_root.ends_with("runs"));
        assert!(!project_root.ends_with("runs"));
    }
}
