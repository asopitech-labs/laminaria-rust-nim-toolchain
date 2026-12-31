"""Assemble a read-only registry view with lock-verified archive fallbacks."""
import hashlib
from pathlib import Path, PurePosixPath
import shutil
import tarfile
import tomllib

root = Path("/probe/inputs")
alopex = Path("/alopex")
lock = (alopex / "Cargo.lock").read_text()
packages = tomllib.loads(lock)["package"]
registry = root / "registry"
registry.mkdir(parents=True)
shutil.copyfile("/candidates", root / "old-candidates")

for source in Path("/registry").iterdir():
    if source.name != "libc-0.2.186" and (source / "Cargo.toml").is_file():
        (registry / source.name).symlink_to(source, target_is_directory=True)

archives = sorted(Path("/").glob("archives-*"))
for package in packages:
    if "checksum" not in package:
        continue
    name = f"{package['name']}-{package['version']}"
    if (registry / name).exists():
        continue
    path = Path("/libc.crate") if name == "libc-0.2.186" else next(
        (directory / f"{name}.crate" for directory in archives if (directory / f"{name}.crate").is_file()),
        None,
    )
    if path is None:
        continue
    if hashlib.sha256(path.read_bytes()).hexdigest() != package["checksum"]:
        raise SystemExit(f"{name} archive differs from the alopexDB lock checksum")
    with tarfile.open(path) as archive:
        for member in archive.getmembers():
            entry = PurePosixPath(member.name)
            if (not entry.parts or entry.parts[0] != name or ".." in entry.parts
                    or not (member.isfile() or member.isdir())):
                raise SystemExit(f"Unexpected archive member: {member.name}")
        archive.extractall(registry)

# Retain the standalone core comparison with its own default feature request.
core = root / "core-closure"
core.mkdir()
(core / "app.rs").write_text("fn main() {}\n")
workspace = (alopex / "Cargo.toml").read_text()
workspace = workspace.split("[workspace.package]", 1)[1].split("\n[profile.", 1)[0]
(core / "Cargo.toml").write_text(
    '[package]\nname = "step-probe"\nversion = "0.0.0"\n'
    '[[bin]]\nname = "step-probe"\npath = "app.rs"\n'
    '[dependencies]\nalopex-core = { path = "/alopex/crates/alopex-core" }\n'
    '[workspace]\n[workspace.package]' + workspace
)
(core / "Cargo.lock").write_text(
    lock + '\n[[package]]\nname = "step-probe"\nversion = "0.0.0"\ndependencies = ["alopex-core"]\n'
)
