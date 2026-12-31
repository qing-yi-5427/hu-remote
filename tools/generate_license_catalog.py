"""Generate the offline Windows x64 license catalog from the locked build."""

import argparse
from collections import defaultdict
from hashlib import sha256
import json
from pathlib import Path
import subprocess
import tarfile
from urllib.parse import urlsplit


ROOT = Path(__file__).resolve().parents[1]
VIEWER = ROOT / "vendor" / "viewer"
LICENSES = VIEWER / "licenses"
TARGET = "x86_64-pc-windows-msvc"
RAW = "https://raw.githubusercontent.com/"
NOVNC = "8e1ebdffba02e651c399dacef841f8941f6ad6e4"
ARD = "d699293635083c9e0c30c8f9480993865653772a"
OPENSCREENS = "0be57b6ffe564cfa2d00c1050141e99267449d67"
WEBVIEW2 = "https://www.nuget.org/packages/Microsoft.Web.WebView2/1.0.3800.47/License"
WEBVIEW2_PACKAGE = ("https://api.nuget.org/v3-flatcontainer/microsoft.web.webview2/1.0.3800.47/"
                    "microsoft.web.webview2.1.0.3800.47.nupkg")
BSD2 = RAW + "spdx/license-list-data/v3.26.0/text/BSD-2-Clause.txt"
LICENSE_NAMES = ("LICENSE", "LICENCE", "COPYING", "NOTICE", "UNLICENSE", "PATENTS", "COPYRIGHT")


def read(path):
    return path.read_text(encoding="utf-8-sig")


def normalize(text):
    return text.replace("\r\n", "\n")


def record(name, version, license, source, notice, text):
    assert text.strip(), name
    return dict(name=name, version=version, license=license, source=source, notice=notice, text=normalize(text))


def windows_crates():
    result = subprocess.check_output(
        ["cargo", "metadata", "--features", "ard-desktop/legacy", "--locked", "--offline", "--format-version", "1", "--filter-platform", TARGET], cwd=ROOT,
    )
    metadata = json.loads(result)
    packages = {item["id"]: item for item in metadata["packages"]}
    resolve = {item["id"]: item for item in metadata["resolve"]["nodes"]}
    pending = list(metadata["workspace_members"])
    visited = set()
    while pending:
        package = pending.pop()
        if package in visited:
            continue
        visited.add(package)
        pending.extend(item["pkg"] for item in resolve[package]["deps"]
                       if any(kind["kind"] in (None, "build") for kind in item["dep_kinds"]))
    return sorted((packages[p] for p in visited if packages[p]["source"]), key=lambda p: (p["name"], p["version"]))


def crate_files(crate, upstream):
    folder = Path(crate["manifest_path"]).parent
    files = {file for file in folder.iterdir() if file.is_file()
             and file.name.upper().startswith(LICENSE_NAMES) and file.suffix != ".spdx"}
    if crate.get("license_file"):
        files.add(folder / crate["license_file"])
    if files:
        return [(file.name, read(file)) for file in sorted(files) if file.is_file()]
    if crate["name"] in {"openh264", "openh264-sys2"}:
        # The pinned wrapper README explicitly applies BSD-2-Clause to Ralf Biedert's Rust code.
        return [("BSD-2-Clause (the Rust wrapper's stated license)", upstream[BSD2]["text"])]

    vcs = json.loads(read(folder / ".cargo_vcs_info.json"))["git"]["sha1"]
    repository = urlsplit(crate["repository"])
    owner, project, *_ = repository.path.strip("/").split("/")
    prefix = f"{RAW}{owner}/{project}/{vcs}/"
    files = [(url.removeprefix(prefix), entry["text"]) for url, entry in upstream.items() if url.startswith(prefix)]
    if crate["license"] == "Apache-2.0":
        files = [entry for entry in files if entry[0] != "LICENSE-MIT"]
    if not files:
        raise ValueError(f"Missing original license materials for {crate['name']} {crate['version']} ({vcs})")
    return sorted(files)


def cargo_entries(crates, upstream):
    groups = defaultdict(set)
    for crate in crates:
        name, version = crate["name"], crate["version"]
        files = crate_files(crate, upstream)
        if not files:
            raise ValueError(f"No license files for {name} {version}")
        for filename, text in files:
            if not text.strip():
                raise ValueError(f"Empty license file {filename} for {name} {version}")
            groups[normalize(text)].add((name, version, crate["license"] or crate["license_file"], filename))

    entries = []
    for text, matches in groups.items():
        ordered = sorted(matches)
        crates = sorted({(name, version) for name, version, _, _ in matches})
        expression = " | ".join(sorted({declared for _, _, declared, _ in matches}))
        names = list(dict.fromkeys(name for name, _ in crates))
        title = ", ".join(names[:3])
        if len(names) > 3:
            title += f" and {len(names) - 3} other Rust crates"
        sources = "\n".join(f"https://crates.io/crates/{name}/{version}" for name, version in crates)
        versions = crates[0][1] if len(crates) == 1 else ", ".join(f"{name} {version}" for name, version in crates)
        notes = ["Cargo.lock Windows x64 build dependency notices. Each line gives the package's declared license and the copied notice file."]
        notes.extend(f"{name} {version} · {declared} · {filename}" for name, version, declared, filename in ordered)
        if any(name in {"openh264", "openh264-sys2"} for name, _ in crates):
            notes.append("Ralf Biedert is credited for the BSD-2-Clause Rust wrapper in the upstream README. The Cisco library notice appears separately.")
        entries.append(record(title, versions, expression, sources, "\n".join(notes), text))
    return sorted(entries, key=lambda item: (item["name"].casefold(), item["version"], item["license"], item["text"]))


def comment(text):
    header = text.split("*/", 1)[0].splitlines()[1:]
    return "\n".join(line.removeprefix(" *").removeprefix(" ") for line in header).strip("\n") + "\n"


def bundled_entries(crates, upstream):
    def text(url):
        return upstream[url]["text"]

    novnc = f"https://github.com/novnc/noVNC/tree/{NOVNC}"
    ard = f"https://github.com/peetinc/noVNC-ARD/tree/{ARD}"
    docs = VIEWER / "noVNC" / "docs"
    mpl = read(VIEWER / "LICENSE")
    ard_core = "Use the source archive distributed alongside the matching Windows release for the browser code and patches."
    openscreens = f"https://github.com/burakgon/OpenScreens/tree/{OPENSCREENS}"
    openscreens_text = f"{RAW}burakgon/OpenScreens/{OPENSCREENS}"
    lucide = "https://github.com/lucide-icons/lucide/blob/0.575.0/LICENSE"
    libav = VIEWER / "ard/hp/vendor/libav"
    ijg = "https://github.com/libjpeg-turbo/ijg/blob/bf8b31c1dcec2eac7583b86b3a4695d8efc5a7de/README"
    ijg_text = text(f"{RAW}libjpeg-turbo/ijg/bf8b31c1dcec2eac7583b86b3a4695d8efc5a7de/README")
    with tarfile.open(libav / "sources/ffmpeg-9.0.tar.xz", "r:xz") as archive:
        lgpl = archive.extractfile("ffmpeg-9.0/COPYING.LGPLv2.1").read().decode("utf-8")
    with tarfile.open(libav / "sources/libav.js.tar.xz", "r:xz") as archive:
        members = ("src/frontend.in.js", "src/b-avcodec.c", "src/bindings.c", "src/pre.js", "src/post.in.js")
        wrapper_notices = dict.fromkeys(comment(archive.extractfile(member).read().decode("utf-8")) for member in members)
    emscripten_notice = comment(read(libav / "libav-6.10.9.0-ard-aac.wasm.mjs")).split("emscripten and musl:\n", 1)[1]
    codec_sources = ("Matching FFmpeg and libav.js source archives and the AAC-only build recipe are in ThirdParty.zip "
                     "and the full release source archive. The recipe records the Emscripten version, configuration and compiler flags.")
    folders = {crate["name"]: Path(crate["manifest_path"]).parent for crate in crates}
    fonts = folders["epaint_default_fonts"] / "fonts"
    font_version = next(crate["version"] for crate in crates if crate["name"] == "epaint_default_fonts")
    font_source = f"https://crates.io/crates/epaint_default_fonts/{font_version}"
    openh264 = folders["openh264-sys2"] / "upstream"
    openh264_source, openh264_revision = read(openh264 / "VERSION").splitlines()[:2]

    return [
        record("libssh2", "bundled in libssh2-sys 0.3.4", "BSD-3-Clause",
               "https://crates.io/crates/libssh2-sys/0.3.4", "SSH transport for the optional display wake assertion.",
               read(folders["libssh2-sys"] / "libssh2/COPYING")),
        record("zlib", "bundled in libz-sys 1.1.33", "Zlib",
               "https://crates.io/crates/libz-sys/1.1.33", "Compression library linked by libssh2.",
               read(folders["libz-sys"] / "src/zlib/LICENSE")),
        record("noVNC-ARD", f"1.1.2+1.6.0 ({ARD})", "MPL-2.0", ard,
               "Browser Apple Screen Sharing and high-performance protocol extensions. " + ard_core, mpl),
        record("noVNC", f"1.6.0 ({NOVNC})", "MPL-2.0", novnc,
               "Copyright (C) 2022 the noVNC authors. The upstream inventory and authors are reproduced below.\n\n"
               + read(VIEWER / "noVNC/LICENSE.txt") + "\n" + read(VIEWER / "noVNC/AUTHORS"),
               read(docs / "LICENSE.MPL-2.0")),
        record("noVNC HTML and CSS", "1.6.0", "BSD-2-Clause", novnc,
               "Copyright (C) 2022 the noVNC authors. License identified in noVNC/LICENSE.txt for HTML and app/styles CSS.",
               read(docs / "LICENSE.BSD-2-Clause")),
        record("noVNC artwork", "1.6.0", "CC-BY-SA-3.0", novnc + "\nhttps://creativecommons.org/licenses/by-sa/3.0/",
               "Artwork from the noVNC authors in noVNC/app/images. Credit and license follow the noVNC inventory.",
               text("https://creativecommons.org/licenses/by-sa/3.0/legalcode.txt")),
        record("Orbitron", "001.001 (noVNC 1.6.0 bundled Bold font)", "OFL-1.1", novnc,
               "Copyright 2009 Matt McInerney. Orbitron700.ttf and Orbitron700.woff as supplied by noVNC.",
               read(docs / "LICENSE.OFL-1.1")),
        record("noVNC DES", "noVNC 1.6.0 bundled port", "BSD-style source notices", novnc,
               "Port through Flashlight VNC, with copyrights retained verbatim from the bundled source header.",
               comment(read(VIEWER / "noVNC/core/crypto/des.js"))),
        record("pako", f"noVNC 1.6.0 vendored snapshot ({NOVNC})", "MIT",
               f"https://github.com/novnc/noVNC/tree/{NOVNC}/vendor/pako",
               "Copyright (C) 2014–2016 Vitaly Puzrin. The vendored snapshot does not carry a separate pako version number.",
               read(VIEWER / "noVNC/vendor/pako/LICENSE")),
        record("Lucide icons", "0.575.0 license and noVNC-ARD bundled icons", "ISC AND MIT", lucide,
               "Lucide Contributors and Cole Bemis. Used for selected noVNC-ARD status and control icons.",
               text(RAW + "lucide-icons/lucide/0.575.0/LICENSE")),
        record("Mirra H.264 RTP adaptation", "Mirra Beta 0.21", "MPL-2.0",
               "https://mirra.qust.me/en/licenses/\nhttps://mirra.qust.me/licenses/HpVideoAssembler.kt",
               "ard/hp/h264.js adapts H.264 RTP packetization and Apple parameter-set handling from the publicly released "
               "HpVideoAssembler.kt. Mirra credits noVNC-ARD via an iPad Swift implementation. " + ard_core, mpl),
        record("OpenScreens", f"reference at {OPENSCREENS}", "MIT", openscreens,
               "Copyright (c) 2026 Burak Goncu. Apple clipboard and file transfer interoperability reference credited in ard/mirra-transfer.js.",
               text(openscreens_text + "/LICENSE")),
        record("rootshell-vnc", f"OpenScreens bundled reference at {OPENSCREENS}", "MIT",
               openscreens + "/Vendor/rootshell-vnc\nhttps://github.com/kitknox/rootshell-vnc",
               "Copyright (c) 2026 Rootshell LLC, Kit Knox. Apple clipboard and file transfer interoperability reference.",
               text(openscreens_text + "/Vendor/rootshell-vnc/LICENSE")),
        record("Independent JPEG Group IDCT", "Integer IDCT port in noVNC-ARD", "IJG", ijg,
               "This software is based in part on the work of the Independent JPEG Group. "
               "The bundled arithmetical port identifies jpeg_idct_islow. Its original IJG revision is unspecified.", ijg_text),
        record("libav.js", "6.10.9 (6.10.9.0 ard-aac)", "0BSD (wrapper source notices)",
               "https://www.npmjs.com/package/libav.js/v/6.10.9", codec_sources,
               "\n".join(wrapper_notices)),
        record("Emscripten and musl", "Emscripten 6.0.9 (from libav.js 6.10.9.0 ard-aac)", "MIT",
               "https://github.com/emscripten-core/emscripten/tree/4e4223852a0835923411059a3929907d7df1232e\n"
               "https://musl.libc.org/", "Runtime notices from the generated WebAssembly loader. " + codec_sources,
               emscripten_notice),
        record("FFmpeg AAC / AAC-ELD decoder", "9.0", "LGPL-2.1-or-later", "https://ffmpeg.org/releases/ffmpeg-9.0.tar.xz",
               "FFmpeg, Copyright (c) Fabrice Bellard and contributors. The distributed AAC-only decoder is compiled to WebAssembly. "
               + codec_sources, lgpl),
        record("Cisco OpenH264", f"{openh264_revision} (openh264-sys2 0.9.10 bundled source)", "BSD-2-Clause",
               f"{openh264_source}/tree/{openh264_revision}",
               "Copyright (c) 2013 Cisco Systems. The native H.264 fallback uses the bundled OpenH264 sources built with openh264-sys2.",
               read(openh264 / "LICENSE")),
        record("Microsoft Edge WebView2 SDK loader", "1.0.3800.47", "BSD-3-Clause", WEBVIEW2,
               "Copyright Microsoft Corporation. This text accompanies the SDK loader shipped by webview2-com-sys. "
               "Microsoft Edge WebView2 Runtime is supplied separately by the operating environment.", text(WEBVIEW2_PACKAGE)),
        record("Hack font", f"3.003 (epaint_default_fonts {font_version})", "MIT AND Bitstream-Vera",
               font_source, "Copyright 2018 Source Foundry Authors. Font-specific copyrights and terms are below.",
               read(fonts / "Hack-Regular.txt")),
        record("Noto Emoji font", f"1.05 uh (epaint_default_fonts {font_version})", "OFL-1.1", font_source,
               "Copyright 2013 Google Inc. NotoEmoji-Regular.ttf included with epaint_default_fonts.", read(fonts / "OFL.txt")),
        record("Emoji Icon Font", f"1.1 (epaint_default_fonts {font_version})", "MIT", font_source,
               "Copyright (c) 2014 John Slegers. emoji-icon-font.ttf included with epaint_default_fonts.",
               read(fonts / "emoji-icon-font-mit-license.txt")),
        record("Ubuntu Light font", f"0.83 (epaint_default_fonts {font_version})", "Ubuntu-font-1.0", font_source,
               "Copyright 2011 Canonical Ltd. Ubuntu-Light.ttf included with epaint_default_fonts.", read(fonts / "UFL.txt")),
    ]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true", help="Fail if the checked-in catalog differs from the locked inputs")
    args = parser.parse_args()
    upstream = json.loads(read(LICENSES / "upstream-texts.json"))
    for source, copy in upstream.items():
        if sha256(copy["text"].encode("utf-8")).hexdigest() != copy["sha256"]:
            parser.exit(1, f"Original license text checksum mismatch for {source}.\n")
    crates = windows_crates()
    entries = bundled_entries(crates, upstream) + cargo_entries(crates, upstream)
    generated = json.dumps(entries, ensure_ascii=False, indent=2) + "\n"
    catalog = LICENSES / "catalog.json"
    if args.check:
        if read(catalog) != generated:
            parser.exit(1, "Windows x64 license catalog is out of date.\n")
    else:
        catalog.write_text(generated, encoding="utf-8", newline="\n")
    print(f"{len(entries)} entries cover {len(crates)} locked Windows x64 third-party crate versions.")


if __name__ == "__main__":
    main()
