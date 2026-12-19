"""Package a clean, tagged CastorDB worktree and test the extracted application."""

import hashlib
import platform
import plistlib
import shutil
import subprocess
import sys
import tempfile
import tomllib
from pathlib import Path


def mac_app(folder, binary, version):
    app = folder / "CastorDB.app"
    contents = app / "Contents"
    (contents / "MacOS").mkdir(parents=True)
    shutil.copy2(binary, contents / "MacOS" / "castordb")
    info = {
        "CFBundleExecutable": "castordb",
        "CFBundleIdentifier": "com.github.pcostabuxeda-crypto.castordb",
        "CFBundleName": "CastorDB",
        "CFBundlePackageType": "APPL",
        "CFBundleShortVersionString": version,
        "CFBundleVersion": version,
        "NSHighResolutionCapable": True,
    }
    (contents / "Info.plist").write_bytes(plistlib.dumps(info))
    # Local ad hoc signature only. This is not a notarized Developer ID build.
    subprocess.run(["codesign", "--force", "--sign", "-", app], check=True)
    return Path("CastorDB.app/Contents/MacOS/castordb")


def check_startup(executable):
    command = [executable]
    if sys.platform == "linux":
        command = ["xvfb-run", "-a", *command]
    with subprocess.Popen(command) as process:
        try:
            code = process.wait(timeout=10)
        except subprocess.TimeoutExpired:
            process.terminate()
            return
        raise RuntimeError(f"Application exited during startup with status {code}")


def main(tag, target):
    system = {"win32": "windows", "linux": "linux", "darwin": "macos"}[sys.platform]
    arch = platform.machine().lower().replace("amd64", "x86_64")
    if target != f"{system}-{arch}":
        raise ValueError(f"Expected {target}, running on {system}-{arch}")
    source = Path("source")
    manifest = tomllib.loads((source / "Cargo.toml").read_text(encoding="utf-8"))
    version = manifest["workspace"]["package"]["version"]
    if tag != f"v{version}":
        raise ValueError(f"{tag} does not match Cargo.toml version {version}")

    name = f"castordb-{tag}-{target}"
    binary = source / "target/release" / ("castordb.exe" if system == "windows" else "castordb")
    dist = Path("dist").resolve()
    dist.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory() as temp:
        root = Path(temp)
        folder = root / name
        folder.mkdir()
        shutil.copy2(source / "LICENSE", folder)
        if system == "macos":
            entry = mac_app(folder, binary, version)
            archive = dist / (name + ".zip")
            subprocess.run(["ditto", "-c", "-k", "--keepParent", folder, archive], check=True)
        else:
            entry = Path(binary.name)
            shutil.copy2(binary, folder / entry)
            fmt = "zip" if system == "windows" else "gztar"
            archive = Path(shutil.make_archive(str(dist / name), fmt, root, name))

        unpacked = root / "unpacked"
        if system == "macos":
            # Preserve the executable bit and app bundle metadata.
            subprocess.run(["ditto", "-x", "-k", archive, unpacked], check=True)
            app = unpacked / name / "CastorDB.app"
            subprocess.run(["codesign", "--verify", "--strict", app], check=True)
        else:
            shutil.unpack_archive(archive, unpacked)
        check_startup(unpacked / name / entry)

    with archive.open("rb") as stream:
        checksum = hashlib.file_digest(stream, "sha256").hexdigest()
    line = f"{checksum}  {archive.name}"
    print(line)
    (dist / (archive.name + ".sha256")).write_text(line + "\n", encoding="ascii", newline="\n")


if __name__ == "__main__":
    main(*sys.argv[1:])
