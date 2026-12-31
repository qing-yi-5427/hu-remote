"""Build the legacy Windows comparison client, with optional offline archives."""
from __future__ import annotations
import argparse
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import zipfile
import os
import tempfile

ROOT = Path(__file__).resolve().parents[1]
OUT = ROOT / "dist" / "platforms" / "windows-x64"
TARGET = "x86_64-pc-windows-msvc"
EXECUTABLE = "hu-remote.exe"


def run(*args, output=False):
    return subprocess.run(args, cwd=ROOT, check=True, stdout=subprocess.PIPE if output else None).stdout


def licenses(metadata, app):
    texts = {}
    listing = []
    for pkg in sorted(metadata["packages"], key=lambda p:(p["name"],p["version"])):
        if not pkg["source"]:
            continue
        folder = Path(pkg["manifest_path"]).parent
        candidates = {p for p in folder.iterdir() if p.is_file() and p.name.upper().startswith(("LICENSE","LICENCE","COPYING","NOTICE","UNLICENSE"))}
        if pkg.get("license_file"):
            candidates.add(folder / pkg["license_file"])
        if pkg["name"]=="openh264-sys2":
            candidates.update((folder / "upstream").glob("LICENSE*"))
        refs=[]
        for p in sorted(candidates):
            if not p.is_file():
                continue
            data=p.read_bytes()
            digest=hashlib.sha256(data).hexdigest()[:16]
            name="text/"+digest+".txt"
            texts[name]=data
            refs.append(name)
        listing.append({"crate":pkg["name"],"version":pkg["version"],"license":pkg["license"],"repository":pkg["repository"],"notices":refs})
    with zipfile.ZipFile(app/"ThirdParty.zip","w",zipfile.ZIP_DEFLATED) as z:
        z.writestr("crates.json",json.dumps(listing,ensure_ascii=False,indent=2))
        z.write(ROOT/"vendor/viewer/licenses/catalog.json", "licenses/catalog.json")
        z.write(ROOT/"vendor/viewer/ard/hp/h264.js", "vendor/viewer/ard/hp/h264.js")
        z.writestr("viewer-origins.txt", (
            "Advanced viewer: noVNC-ARD by peetinc, with local changes.\n"
            "https://github.com/peetinc/noVNC-ARD/tree/d699293635083c9e0c30c8f9480993865653772a\n"
            "The H.264 RTP fragmentation and Apple parameter-set routines in "
            "vendor/viewer/ard/hp/h264.js are adapted from Mirra 0.21's disclosed "
            "HpVideoAssembler.kt (MPL-2.0). The corresponding JavaScript is included here.\n"
            "https://mirra.qust.me/en/licenses/\n"
            "https://mirra.qust.me/licenses/HpVideoAssembler.kt\n"
            "File and clipboard transfer code in vendor/viewer/ard/mirra-transfer.js "
            "credits the MIT-licensed OpenScreens / rootshell-vnc interoperability reference.\n"
            "https://github.com/burakgon/OpenScreens/tree/main/Vendor/rootshell-vnc\n"))
        z.write(ROOT/"vendor/viewer/ard/mirra-transfer.js", "vendor/viewer/ard/mirra-transfer.js")
        for name,data in texts.items():
            z.writestr(name,data)
        for p in [ROOT/"vendor/viewer/LICENSE",ROOT/"vendor/viewer/noVNC/LICENSE.txt",ROOT/"vendor/viewer/noVNC/AUTHORS",*(ROOT/"vendor/viewer/noVNC/docs").glob("LICENSE*"),*(ROOT/"vendor/viewer/noVNC/vendor").rglob("LICENSE*"),*(ROOT/"vendor/viewer/ard/hp/vendor/libav/sources").glob("*.tar.xz"),ROOT/"vendor/viewer/tools/build-libav.sh"]:
            if p.is_file():
                z.write(p,p.relative_to(ROOT))


def main():
    from native_build import check_paths, release_environment
    from package_native import archive, source_entries, source_paths

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--archives", action="store_true", help="Also generate offline binary and source ZIPs")
    parser.add_argument("--output-dir", type=Path, default=OUT,
                        help="Windows output directory (default: dist/platforms/windows-x64)")
    args = parser.parse_args()
    paths = source_paths() if args.archives else []
    out = args.output_dir.resolve()
    app = out / "互-便携版"
    info=run("rustc","-vV",output=True).decode()
    if f"host: {TARGET}" not in info:
        raise SystemExit("This release script requires the Windows x64 MSVC host toolchain.")
    subprocess.run(["cargo","build","-p","ard-desktop","--features","legacy","--release","--locked"],
                   cwd=ROOT, env=release_environment(ROOT), check=True)
    metadata=json.loads(run("cargo","metadata","--features","ard-desktop/legacy","--locked","--format-version","1","--filter-platform",TARGET,output=True))
    out.mkdir(parents=True,exist_ok=True)
    public_executable = out / EXECUTABLE
    # Keep the current portable installation intact on copy failure.
    source_exe = Path(metadata["target_directory"]) / "release" / EXECUTABLE
    check_paths(source_exe)
    with tempfile.TemporaryDirectory(dir=out, prefix=".pack-") as staging:
        candidate = Path(staging) / EXECUTABLE
        shutil.copy2(source_exe, candidate)
        if hashlib.sha256(source_exe.read_bytes()).digest() != hashlib.sha256(candidate.read_bytes()).digest():
            raise OSError("Staged executable differs from the build")
        os.replace(candidate, public_executable)
    version = next(pkg["version"] for pkg in metadata["packages"] if pkg["name"] == "ard-desktop")
    update = {"version": version, "size": public_executable.stat().st_size,
              "sha256": hashlib.sha256(public_executable.read_bytes()).hexdigest()}
    (out / "update.json").write_text(json.dumps(update, indent=2) + "\n", encoding="utf-8")
    if not args.archives:
        checksum = f"{update['sha256']}  {EXECUTABLE}\n"
        (out / "SHA256SUMS.txt").write_text(checksum, encoding="utf-8")
        print(checksum, end="")
        return
    app.mkdir(parents=True,exist_ok=True)
    executable = app / EXECUTABLE
    shutil.copy2(public_executable, executable)
    included = [executable]
    readme = app / "README.md"
    shutil.copy2(ROOT / "WINDOWS.md", readme)
    included.append(readme)
    licenses(metadata,app);included.append(app/"ThirdParty.zip")
    binary=out/"互-Windows-x64.zip"
    source=out/"互-源码.zip"
    entries = source_entries(paths)
    entries["update.json"] = out / "update.json"
    with tempfile.TemporaryDirectory(dir=out, prefix=".archives-") as staging:
        folder = Path(staging)
        archive(folder / binary.name, {p.relative_to(app).as_posix(): p for p in included})
        archive(folder / source.name, entries)
        for package in (binary, source):
            os.replace(folder / package.name, package)
    sums="".join(f"{hashlib.sha256(p.read_bytes()).hexdigest()}  {p.name}\n" for p in (public_executable,binary,source))
    (out/"SHA256SUMS.txt").write_text(sums,encoding="utf-8")
    print(sums,end="")


if __name__=="__main__":
    main()
