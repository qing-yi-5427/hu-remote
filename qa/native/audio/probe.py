"""Build and run the silent Media Foundation capability check."""
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "tools"))
from build_native_audio import compiler

if __name__ == "__main__":
    env = compiler()
    with tempfile.TemporaryDirectory() as tmp:
        subprocess.run([
            "cl.exe", "/nologo", "/std:c++17", "/EHsc", "/O2",
            Path(__file__).with_suffix(".cpp").resolve(), "mfplat.lib",
            "mfuuid.lib", "wmcodecdspuuid.lib", "ole32.lib"
        ], cwd=tmp, env=env, executable=Path(env["VCTOOLSINSTALLDIR"]) / "bin/Hostx64/x64/cl.exe",
           check=True)
        subprocess.run([Path(tmp) / "probe.exe"], cwd=tmp, env=env, check=True)
