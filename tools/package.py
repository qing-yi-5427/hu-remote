"""Build the Windows portable release, with optional offline archives."""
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
OUT = ROOT / "dist"
APP = OUT / "互-便携版"
TARGET = "x86_64-pc-windows-msvc"
EXECUTABLE = "hu-remote.exe"


def run(*args, output=False):
    return subprocess.run(args, cwd=ROOT, check=True, stdout=subprocess.PIPE if output else None).stdout


def archive(destination, entries):
    with zipfile.ZipFile(destination, "w", zipfile.ZIP_DEFLATED, compresslevel=6) as z:
        for path, member in sorted(entries, key=lambda e: str(e[1])):
            z.write(path, str(member).replace("\\", "/"))


def files(root):
    excluded={"__pycache__","target",".git","node_modules"}
    return (p for p in root.rglob("*") if p.is_file() and not excluded.intersection(p.relative_to(root).parts)
            and not p.name.endswith(".pyc"))


def source_entries():
    for name in ["Cargo.toml", "Cargo.lock", ".cargo/config.toml", "README.md", ".gitignore", "update.json"]:
        yield ROOT / name, name
    for directory in ["crates", "vendor"]:
        for path in files(ROOT / directory):
            yield path, path.relative_to(ROOT)
    for name in ["tools/package.py", "tools/generate_license_catalog.py",
                 "qa/native_loopback.py", "qa/keep_awake_ssh_loopback.py", "qa/update_loopback.py"]:
        yield ROOT / name, name


def licenses(metadata):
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
    with zipfile.ZipFile(APP/"ThirdParty.zip","w",zipfile.ZIP_DEFLATED) as z:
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
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--archives", action="store_true", help="Also generate offline binary and source ZIPs")
    args = parser.parse_args()
    info=run("rustc","-vV",output=True).decode()
    if f"host: {TARGET}" not in info:
        raise SystemExit("This release script requires the Windows x64 MSVC host toolchain.")
    run("cargo","build","-p","ard-desktop","--release","--locked")
    metadata=json.loads(run("cargo","metadata","--locked","--format-version","1","--filter-platform",TARGET,output=True))
    OUT.mkdir(parents=True,exist_ok=True)
    public_executable = OUT / EXECUTABLE
    # Keep the current portable installation intact on copy failure.
    source_exe = Path(metadata["target_directory"]) / "release" / EXECUTABLE
    with tempfile.TemporaryDirectory(dir=OUT, prefix=".pack-") as staging:
        candidate = Path(staging) / EXECUTABLE
        shutil.copy2(source_exe, candidate)
        if hashlib.sha256(source_exe.read_bytes()).digest() != hashlib.sha256(candidate.read_bytes()).digest():
            raise OSError("Staged executable differs from the build")
        os.replace(candidate, public_executable)
    version = next(pkg["version"] for pkg in metadata["packages"] if pkg["name"] == "ard-desktop")
    update = {"version": version, "size": public_executable.stat().st_size,
              "sha256": hashlib.sha256(public_executable.read_bytes()).hexdigest()}
    (OUT / "update.json").write_text(json.dumps(update, indent=2) + "\n", encoding="utf-8")
    if not args.archives:
        checksum = f"{update['sha256']}  {EXECUTABLE}\n"
        (OUT / "SHA256SUMS.txt").write_text(checksum, encoding="utf-8")
        print(checksum, end="")
        return
    APP.mkdir(parents=True,exist_ok=True)
    executable = APP / EXECUTABLE
    shutil.copy2(public_executable, executable)
    included = [executable]
    readme = APP / "README.md"
    shutil.copy2(ROOT / "README.md", readme)
    included.append(readme)
    licenses(metadata);included.append(APP/"ThirdParty.zip")
    binary=OUT/"互-Windows-x64.zip"
    archive(binary,[(p,p.relative_to(APP)) for p in included])

    source=OUT/"互-源码.zip"
    archive(source,source_entries())
    sums="".join(f"{hashlib.sha256(p.read_bytes()).hexdigest()}  {p.name}\n" for p in (public_executable,binary,source))
    (OUT/"SHA256SUMS.txt").write_text(sums,encoding="utf-8")
    print(sums,end="")


if __name__=="__main__":
    main()
