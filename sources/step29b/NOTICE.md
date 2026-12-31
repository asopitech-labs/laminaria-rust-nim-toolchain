# Step 2.9b source distributions

- rust-src-1.98.1.tar.xz is the unmodified Rust 1.98.1 source component from 2026-09-03 (commit 48a229cea). The archive includes LICENSE-APACHE, LICENSE-MIT and COPYRIGHT, and the notices and licenses shipped with its vendored sources. [Upstream component](https://static.rust-lang.org/dist/2026-09-03/rust-src-1.98.1.tar.xz)
- serde_core-1.0.228.crate is the unmodified crates.io archive for the alopexDB reference closure. Its LICENSE-APACHE and LICENSE-MIT travel in the archive. [Upstream archive](https://static.crates.io/crates/serde_core/serde_core-1.0.228.crate)

Cargo.lock independently pins the rust-analyzer adapter dependencies used to bootstrap LAMINARIA. Those dependencies retain their upstream licenses.
