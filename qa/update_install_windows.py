"""Exercise the production installer with disposable Windows executable fixtures."""

import argparse
from contextlib import contextmanager, nullcontext
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile
import time

import win32con
import win32file


ROOT = Path(__file__).resolve().parents[1]
CREATE_NO_WINDOW = 0x08000000
MANIFEST = '''[package]
name = "update-fixture"
version = "0.0.0"
edition = "2024"

[dependencies]
tempfile = "=3.27.0"
'''

FIXTURE = r'''
mod update_install;

use std::{env, fs, io::Write, process, thread, time::Duration};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let current = env::current_exe()?;
    let bytes = fs::read(&current)?;
    let action = env::args().nth(1);
    let here = current.parent().unwrap();
    match action.as_deref() {
        Some("peer") => {
            fs::write(here.join("peer-ready"), b"1")?;
            while !here.join("peer-close").exists() { thread::sleep(Duration::from_millis(40)); }
        }
        Some("install" | "outside") => {
            let mut next = bytes.clone();
            *next.last_mut().unwrap() = b'N';
            let directory = if action.as_deref() == Some("outside") { here.parent().unwrap() } else { here };
            let mut file = tempfile::Builder::new().suffix(".part").tempfile_in(directory)?;
            file.write_all(&next)?;
            file.as_file().sync_all()?;
            let expected = env::var("UPDATE_FIXTURE_SHA256")?;
            match update_install::install(file.into_temp_path(), &expected) {
                Ok(()) => {
                    fs::write(here.join("prepared"), b"1")?;
                    for _ in 0..250 {
                        if here.join("release-parent").exists() { break; }
                        thread::sleep(Duration::from_millis(40));
                    }
                    assert_eq!(fs::read(&current)?, bytes);
                }
                Err(error) => {
                    fs::write(here.join("installer-error"), error)?;
                    process::exit(7);
                }
            }
        }
        _ => {
            let version = *bytes.last().unwrap();
            if version == b'N' && env::var_os("UPDATE_FIXTURE_CRASH_NEW").is_some() {
                fs::write(here.join("new-started"), b"1")?;
                process::exit(9);
            }
            fs::write(here.join("restarted"), [version])?;
            fs::write(here.join("restart-working-dir"), env::current_dir()?.to_string_lossy().as_bytes())?;
            fs::write(here.join("restart-arg"), action.unwrap_or_default())?;
        }
    }
    Ok(())
}
'''


def wait_until(check, timeout=7):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        if check():
            return
        time.sleep(.04)
    raise AssertionError('The isolated installer did not reach the expected state')


def fixture_binary(folder):
    source = folder / 'src'
    source.mkdir()
    (folder / 'Cargo.toml').write_text(MANIFEST, encoding='utf-8')
    (source / 'main.rs').write_text(FIXTURE, encoding='utf-8')
    installer = ROOT / 'crates/ard-desktop/src/update_install.rs'
    (source / installer.name).write_bytes(installer.read_bytes())
    destination = folder / 'target'
    subprocess.run(['cargo', 'build', '--offline', '--quiet', '--target-dir', str(destination)],
                   cwd=folder, check=True, timeout=60)
    return (destination / 'debug/update-fixture.exe').read_bytes()


def verify_cleanup(folder):
    wait_until(lambda: not any(path.suffix in ('.part', '.bak') for path in folder.iterdir()))


@contextmanager
def hold_target(target):
    # Allow the old executable to be started, while blocking replace/delete.
    guard = win32file.CreateFile(str(target), win32con.GENERIC_READ,
                                win32con.FILE_SHARE_READ | win32con.FILE_SHARE_WRITE,
                                None, win32con.OPEN_EXISTING, 0, None)
    try:
        yield
    finally:
        guard.Close()


def run_case(folder, bytes_, scenario):
    folder.mkdir()
    target = folder / "互 更新 [QA]' 测试.exe"
    target.write_bytes(bytes_ + b'O')
    env = {**os.environ, 'UPDATE_FIXTURE_SHA256': hashlib.sha256(bytes_ + b'N').hexdigest()}
    env.pop('UPDATE_FIXTURE_CRASH_NEW', None)
    if scenario == 'crash':
        env['UPDATE_FIXTURE_CRASH_NEW'] = '1'
    guard = hold_target(target) if scenario == 'locked' else nullcontext()
    with guard:
        with subprocess.Popen([str(target), 'install'], env=env, creationflags=CREATE_NO_WINDOW) as owner:
            wait_until(lambda: (folder / 'prepared').exists() or owner.poll() is not None)
            assert owner.poll() is None, (scenario, owner.returncode)
            assert target.read_bytes() == bytes_ + b'O'
            if scenario == 'tampered':
                (candidate,) = list(folder.glob('*.part'))
                assert candidate.read_bytes() == bytes_ + b'N'
                candidate.write_bytes(bytes_ + b'T')
            (folder / 'release-parent').touch()
            assert owner.wait(timeout=6) == 0
        result = folder / 'restarted'
        workdir = folder / 'restart-working-dir'
        argument = folder / 'restart-arg'
        wait_until(lambda: result.exists() and workdir.exists() and argument.exists())
        version = b'N' if scenario == 'success' else b'O'
        assert result.read_bytes() == version
        assert target.read_bytes() == bytes_ + version
        assert workdir.read_text(encoding='utf-8') == str(folder)
        expected_arg = '' if scenario == 'success' else '--update-failed'
        wait_until(lambda: argument.read_text(encoding='utf-8') == expected_arg)
        if scenario == 'crash':
            assert (folder / 'new-started').exists()
        verify_cleanup(folder)
    return {'restart': version.decode(), 'file': version.decode(), 'replacedOnlyAfterExit': True,
            'temporaryFilesCleaned': True, 'argument': expected_arg or None,
            'candidateModifiedAfterPreparation': scenario == 'tampered'}


def check_blocking(folder, bytes_, scenario):
    folder.mkdir()
    target = folder / '互 测试.exe'
    target.write_bytes(bytes_ + b'O')
    peer = None
    try:
        if scenario == 'peer':
            peer = subprocess.Popen([str(target), 'peer'], creationflags=CREATE_NO_WINDOW)
            wait_until(lambda: (folder / 'peer-ready').exists())
        action = 'install' if peer else 'outside'
        env = {**os.environ, 'UPDATE_FIXTURE_SHA256': hashlib.sha256(bytes_ + b'N').hexdigest()}
        result = subprocess.run([str(target), action], env=env, creationflags=CREATE_NO_WINDOW, timeout=8)
        assert result.returncode == 7
        assert (folder / 'installer-error').exists() and not (folder / 'prepared').exists()
        assert target.read_bytes() == bytes_ + b'O'
        assert not (folder / 'restarted').exists()
        if peer:
            assert peer.poll() is None
        verify_cleanup(folder)
        verify_cleanup(folder.parent)
    finally:
        if peer:
            (folder / 'peer-close').touch()
            assert peer.wait(timeout=5) == 0
    return {'installationBlocked': True, 'oldFilePreserved': True, 'peerLeftRunning': bool(peer),
            'temporaryFilesCleaned': True}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--report', type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix='perchdesk-update-qa-') as scratch:
        root = Path(scratch)
        image = fixture_binary(root)
        results = {name: run_case(root / name, image, name) for name in ('success', 'locked', 'crash', 'tampered')}
        results.update({name: check_blocking(root / name, image, name) for name in ('peer', 'outside')})
    report = {'windowsFixture': True, 'productInstallationAccessed': False, 'unicodeAndSpaces': True,
              'scenarios': results}
    output = json.dumps(report, indent=2)
    if args.report:
        args.report.write_text(output + '\n', encoding='utf-8')
    print(output)


if __name__ == '__main__':
    main()
