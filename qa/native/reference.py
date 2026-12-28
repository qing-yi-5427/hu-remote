"""Build v0.3.5 with the same post-Present timestamp hook as native QA.

Use a clean archive to leave the reference and current checkout unmodified.
"""

import shutil
import subprocess
import tarfile
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SHA = "0dfb1360cb3dd5ba250bfcfbf1b7697fd36c419d"


def main():
    root = ROOT / ".work"
    root.mkdir(exist_ok=True)
    dst = root / "reference"
    dst.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="v035-", dir=root) as tmp:
        tmp = Path(tmp)
        tree = tmp / "source"
        archive = tmp / "source.tar"
        subprocess.run(
            ["git", "archive", "--format=tar", "--output", archive, SHA], cwd=ROOT, check=True
        )
        with tarfile.open(archive) as source:
            source.extractall(tree, filter="data")
        src = Path("crates/macdesk-studio/src")
        # Only the timestamp tap and the common telemetry writer differ from
        # the tag. No change to viewer assets, limits, codec or runtime.
        for name in ("hevc_gpu_trace.rs", "present_trace.rs"):
            shutil.copyfile(ROOT / src / name, tree / src / name)
        path = tree / src / "hevc_gpu.rs"
        text = path.read_text(encoding="utf-8")
        marker = "        perf.dxgi_presentation(|| {"
        hook = "        perf.submitted(active.map(|entry| entry.map_or(0, |frame| frame.token)));\n"
        hook += '        #[cfg(feature = "qa")]\n'
        if text.count(marker) != 1 or hook + marker not in (ROOT / src / path.name).read_text(
            encoding="utf8"
        ):
            raise RuntimeError("v0.3.5 and candidate QA hook mismatch")
        path.write_text(text.replace(marker, hook + marker), encoding="utf8", newline="\n")
        target = dst / "target"
        subprocess.run(
            [
                "cargo",
                "build",
                "--release",
                "--locked",
                "-p",
                "ard-desktop",
                "--bin",
                "hu-remote",
                "--features",
                "qa",
                "-j",
                "4",
                "--target-dir",
                target,
            ],
            cwd=tree,
            check=True,
        )
        shutil.copyfile(target / "release/hu-remote.exe", dst / "hu-remote.exe")


if __name__ == "__main__":
    main()
