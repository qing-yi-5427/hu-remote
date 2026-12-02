use std::ffi::OsString;
use std::fs;
use std::io::{self, BufRead, BufReader};
use std::os::windows::{ffi::OsStringExt, fs::MetadataExt, process::CommandExt};
use std::path::{Path, PathBuf};
use std::process::{self, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use tempfile::TempPath;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetSystemDirectoryW(buffer: *mut u16, size: u32) -> u32;
}

fn system_powershell() -> io::Result<PathBuf> {
    let mut buffer = [0; 260];
    // SAFETY: GetSystemDirectoryW writes at most buffer.len() UTF-16 units into
    // the local buffer and does not retain the pointer.
    let length = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
    if length == 0 {
        return Err(io::Error::last_os_error());
    }
    if length >= buffer.len() {
        return Err(io::Error::other("系统目录路径过长。"));
    }
    Ok(PathBuf::from(OsString::from_wide(&buffer[..length]))
        .join("WindowsPowerShell/v1.0/powershell.exe"))
}

fn regular_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| {
        metadata.is_file() && metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
    })
}

/// Schedules a verified same-directory update. The caller should exit only on success.
pub fn install(candidate: TempPath, expected_sha256: &str) -> Result<(), String> {
    if expected_sha256.len() != 64 || !expected_sha256.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err("更新文件的 SHA-256 无效。".into());
    }
    let target = std::env::current_exe().map_err(|error| error.to_string())?;
    let pending = candidate.to_path_buf();
    if !regular_file(&target) || !regular_file(&pending) || !pending.is_absolute() {
        return Err("无法访问更新文件或当前程序。".into());
    }
    let canonical_target = target.canonicalize().map_err(|error| error.to_string())?;
    let canonical_pending = pending.canonicalize().map_err(|error| error.to_string())?;
    if canonical_pending == canonical_target
        || canonical_pending.parent() != canonical_target.parent()
    {
        return Err("更新文件必须位于程序所在文件夹。".into());
    }

    let mut child = Command::new(system_powershell().map_err(|error| error.to_string())?)
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            HELPER,
        ])
        .env("PERCHDESK_UPDATE_PARENT", process::id().to_string())
        .env("PERCHDESK_UPDATE_TARGET", target)
        .env("PERCHDESK_UPDATE_PENDING", pending)
        .env("PERCHDESK_UPDATE_SHA256", expected_sha256)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("无法启动更新助手。{error}"))?;

    let output = child.stdout.take().expect("piped update helper stdout");
    let (send, receive) = mpsc::channel();
    let reader = thread::Builder::new()
        .name("perchdesk-update-ready".into())
        .spawn(move || {
            let mut line = String::new();
            let _ = send.send(BufReader::new(output).read_line(&mut line).map(|_| line));
        });
    let ready = if reader.is_ok() {
        receive
            .recv_timeout(Duration::from_secs(5))
            .ok()
            .and_then(Result::ok)
    } else {
        None
    };
    let error = match ready.as_deref().map(str::trim) {
        Some("ready") => match candidate.keep() {
            Ok(_) => return Ok(()),
            Err(error) => format!("无法移交更新文件。{}", error.error),
        },
        Some("busy") => "请关闭其他互窗口和高级会话后再次更新。".into(),
        _ => "更新助手未能准备就绪。".into(),
    };
    let _ = child.kill();
    let _ = child.wait();
    Err(error)
}

// All arguments are transported as data. No paths or account values enter the script.
const HELPER: &str = r#"
$ErrorActionPreference = 'Stop'
$target = $env:PERCHDESK_UPDATE_TARGET
$pending = $env:PERCHDESK_UPDATE_PENDING
$expected = $env:PERCHDESK_UPDATE_SHA256
$parentId = [int]$env:PERCHDESK_UPDATE_PARENT
$env:PERCHDESK_UPDATE_TARGET = $null
$env:PERCHDESK_UPDATE_PENDING = $null
$env:PERCHDESK_UPDATE_SHA256 = $null
$env:PERCHDESK_UPDATE_PARENT = $null
$directory = [IO.Path]::GetDirectoryName($target)
$parent = $null
$guard = $null
$acquired = $false
$ownsPending = $false

function OtherInstance {
    foreach ($process in [Diagnostics.Process]::GetProcessesByName([IO.Path]::GetFileNameWithoutExtension($target))) {
        try {
            if ($process.Id -ne $parentId -and
                [string]::Equals($process.MainModule.FileName, $target, [StringComparison]::OrdinalIgnoreCase)) {
                return $true
            }
        } catch {
            # Processes that already exited cannot be holding the file.
            if (!$process.HasExited) { return $true }
        } finally { $process.Dispose() }
    }
    return $false
}

function RestartApp([bool]$failed) {
    $config = [Diagnostics.ProcessStartInfo]::new($target)
    $config.WorkingDirectory = $directory
    $config.UseShellExecute = $false
    if ($failed) { $config.Arguments = '--update-failed' }
    return [Diagnostics.Process]::Start($config)
}

function VerifyCandidate {
    if ([IO.File]::GetAttributes($pending) -band [IO.FileAttributes]::ReparsePoint) {
        throw 'The candidate is a reparse point.'
    }
    $stream = [IO.File]::Open($pending, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::Read)
    try {
        $hash = [Security.Cryptography.SHA256]::Create()
        try { $actual = [BitConverter]::ToString($hash.ComputeHash($stream)).Replace('-', '') }
        finally { $hash.Dispose() }
    } finally { $stream.Dispose() }
    if (![string]::Equals($actual, $expected, [StringComparison]::OrdinalIgnoreCase)) {
        throw 'The candidate no longer matches the expected checksum.'
    }
}

try {
    $parent = [Diagnostics.Process]::GetProcessById($parentId)
    $null = $parent.Handle
    if (![string]::Equals($parent.MainModule.FileName, $target, [StringComparison]::OrdinalIgnoreCase)) { return }
    if (![IO.File]::Exists($pending)) { return }

    $sha = [Security.Cryptography.SHA256]::Create()
    try {
        $key = [BitConverter]::ToString($sha.ComputeHash([Text.Encoding]::Unicode.GetBytes($target.ToUpperInvariant())))
    } finally { $sha.Dispose() }
    $guard = [Threading.Mutex]::new($false, 'Local\PerchDesk-Update-' + $key)
    try { $acquired = $guard.WaitOne(0) } catch [Threading.AbandonedMutexException] { $acquired = $true }
    if (!$acquired -or (OtherInstance)) {
        [Console]::WriteLine('busy')
        return
    }

    $ownsPending = $true
    [Console]::WriteLine('ready')
    if (!$parent.WaitForExit(120000) -or (OtherInstance)) { return }

    $backup = [IO.Path]::Combine($directory, '.perchdesk-update-' + [Guid]::NewGuid().ToString('N') + '.bak')
    try {
        for ($attempt = 0; ; $attempt++) {
            try {
                VerifyCandidate
                [IO.File]::Replace($pending, $target, $backup)
                break
            } catch [IO.IOException] {
                if ($attempt -eq 4 -or [IO.File]::Exists($backup) -or ![IO.File]::Exists($target)) { throw }
                [Threading.Thread]::Sleep(150)
            }
        }
        $started = RestartApp $false
        try {
            if ($started.WaitForExit(900) -and $started.ExitCode -ne 0) { throw 'The updated process exited with an error.' }
        } finally { $started.Dispose() }
    } catch {
        # A failed ReplaceFile can already have renamed the original to the backup path.
        if ([IO.File]::Exists($backup)) {
            if ([IO.File]::Exists($target)) { [IO.File]::Replace($backup, $target, $pending) }
            else { [IO.File]::Move($backup, $target) }
        }
        if ([IO.File]::Exists($target) -and !(OtherInstance)) { (RestartApp $true).Dispose() }
        return
    }
    [IO.File]::Delete($backup)
} finally {
    if ($ownsPending) {
        try { [IO.File]::Delete($pending) } catch {}
    }
    if ($parent) { $parent.Dispose() }
    if ($guard) {
        if ($acquired) { $guard.ReleaseMutex() }
        $guard.Dispose()
    }
}
"#;
