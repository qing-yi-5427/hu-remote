"""Exercise the real Windows update helper against expendable fixture programs."""
import hashlib
import os
from pathlib import Path
import stat
import subprocess
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
HELPER = (ROOT / "crates/ard-desktop/src/update_install.rs").read_text("utf-8").split(
    'const HELPER: &str = r#"', 1)[1].split('"#;', 1)[0]
POWERSHELL = Path(os.environ["SystemRoot"]) / "System32/WindowsPowerShell/v1.0/powershell.exe"
FIXTURE = r"""
fn main() {
    let arg=std::env::args().nth(1);
    if arg.as_deref()==Some("wait") {
        for _ in 0..300 {
            if std::path::Path::new("exit").exists(){ return; }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        std::process::exit(2);
    }
    let result=if arg.as_deref()==Some("--update-failed") {"rollback"} else {"updated"};
    std::fs::write(result,b"").unwrap();
    if cfg!(bad) {std::process::exit(3)}
}
"""


def check(case, original, replacement):
    with tempfile.TemporaryDirectory(prefix="hu-update-test-") as tmp:
        root = Path(tmp)
        app, pending = root / "test-update.exe", root / "candidate.tmp"
        app.write_bytes(original)
        pending.write_bytes(replacement)
        if case == "readonly":
            app.chmod(stat.S_IREAD)
        sha = hashlib.sha256(replacement).hexdigest()
        group = []
        try:
            for _ in range(2 if case == "busy" else 1):
                group.append(subprocess.Popen([app, "wait"], cwd=root,
                                               creationflags=subprocess.CREATE_NO_WINDOW))
            env = dict(os.environ, PERCHDESK_UPDATE_TARGET=str(app),
                       PERCHDESK_UPDATE_PENDING=str(pending),
                       PERCHDESK_UPDATE_SHA256=sha, PERCHDESK_UPDATE_PARENT=str(group[0].pid))
            with subprocess.Popen([POWERSHELL, "-NoProfile", "-NonInteractive", "-Command", HELPER],
                                  env=env, cwd=root, stdout=subprocess.PIPE, text=True,
                                  creationflags=subprocess.CREATE_NO_WINDOW) as helper:
                answer = helper.stdout.readline().strip()
                assert answer == ("busy" if case == "busy" else "ready"), (case, answer)
                if case == "corrupt":
                    pending.write_bytes(b"changed after verification")
                (root / "exit").touch()
                assert helper.wait(timeout=20) == 0
            for _ in range(40):
                if case == "busy" or (root / ("updated" if case == "ok" else "rollback")).exists():
                    break
                time.sleep(.05)
            else:
                raise AssertionError((case, "no restart"))
            assert app.read_bytes() == (replacement if case == "ok" else original)
            assert pending.exists() == (case == "busy")
            assert not list(root.glob("*.bak"))
            print(case, "OK", flush=True)
        finally:
            (root / "exit").touch()
            for process in group:
                process.wait(timeout=20)
            if app.exists():
                app.chmod(stat.S_IWRITE)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="hu-update-build-") as build:
        src = Path(build) / "fixture.rs"
        src.write_text(FIXTURE, encoding="utf-8")
        def compile_fixture(tag):
            out = Path(build) / (tag + ".exe")
            subprocess.run(["rustc", src, "--cfg", tag, "--crate-name", tag, "-o", out],
                           cwd=build, check=True)
            return out.read_bytes()
        old, good, bad = map(compile_fixture, ("original", "new_build", "bad"))
        assert old != good
        for scenario in ("busy", "ok", "corrupt", "readonly", "restart_failure"):
            check(scenario, old, bad if scenario == "restart_failure" else good)
