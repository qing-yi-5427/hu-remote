use std::ffi::OsString;
use std::fmt;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::{AsHandle, AsRawHandle, OwnedHandle, RawHandle};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::{Mutex, PoisonError};

use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tempfile::{Builder, TempPath};

const MANIFEST_URL: &str =
    "https://raw.githubusercontent.com/qing-yi-5427/hu-remote/main/update.json";
const RELEASES_URL: &str = "https://github.com/qing-yi-5427/hu-remote/releases/download";
const ASSET_NAME: &str = "hu-remote.exe";
const MANIFEST_LIMIT: u64 = 4096;
const DOWNLOAD_LIMIT: u64 = 128 * 1024 * 1024;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// Typed update failure. `Display` keeps the previously emitted text byte for
/// byte, so the localized UI wording stays unchanged while callers match on the
/// cause instead of the string.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateError {
    InstalledVersion,
    ApplicationMissing(String),
    ApplicationFolder,
    Manifest,
    ManifestVersion,
    UnstableVersion,
    FileSize,
    Checksum,
    SystemFolder,
    SystemFolderPath,
    CurlStart(String),
    DownloadStream,
    Wait(String),
    CurlConnect,
    CurlIncomplete,
    CurlRefused,
    CurlTimeout,
    CurlTls,
    CurlTooLarge,
    CurlFailed(i32),
    CurlInterrupted,
    ManifestRead(String),
    ManifestTooLarge,
    DownloadRead(String),
    DownloadTooLarge,
    DownloadWrite(String),
    StagingFolder(String),
    DownloadSize,
    DownloadChecksum,
    SaveVerified(String),
    CancellationHandle(String),
    CancellationBusy,
    Canceled,
    /// A ready-made message from the background channel (for example a stopped task).
    Background(String),
}

impl From<String> for UpdateError {
    fn from(message: String) -> Self {
        Self::Background(message)
    }
}

impl fmt::Display for UpdateError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InstalledVersion => {
                formatter.write_str("The installed application version is invalid.")
            }
            Self::ApplicationMissing(error) => {
                write!(formatter, "Could not locate the running application: {error}")
            }
            Self::ApplicationFolder => {
                formatter.write_str("Could not locate the application folder.")
            }
            Self::Manifest => formatter.write_str("The official update manifest is invalid."),
            Self::ManifestVersion => {
                formatter.write_str("The official update version is invalid.")
            }
            Self::UnstableVersion => formatter.write_str(
                "The official update version must be a stable major.minor.patch version.",
            ),
            Self::FileSize => formatter.write_str(
                "The official update file size is unavailable or out of range.",
            ),
            Self::Checksum => {
                formatter.write_str("The official update has no valid SHA-256 checksum.")
            }
            Self::SystemFolder => formatter
                .write_str("Could not locate the Windows system folder for curl.exe."),
            Self::SystemFolderPath => {
                formatter.write_str("The Windows system folder path is invalid.")
            }
            Self::CurlStart(error) => {
                write!(formatter, "Could not start Windows curl.exe: {error}")
            }
            Self::DownloadStream => {
                formatter.write_str("Could not open the update download stream.")
            }
            Self::Wait(error) => {
                write!(formatter, "Could not wait for the update request: {error}")
            }
            Self::CurlConnect => formatter
                .write_str("Could not connect to the official GitHub update service."),
            Self::CurlIncomplete => {
                formatter.write_str("The official update response was incomplete.")
            }
            Self::CurlRefused => formatter.write_str(
                "GitHub refused the update request or the update file is unavailable.",
            ),
            Self::CurlTimeout => formatter.write_str("The update request timed out."),
            Self::CurlTls => formatter
                .write_str("Could not verify the HTTPS connection to the update service."),
            Self::CurlTooLarge => {
                formatter.write_str("The update response exceeds the allowed size.")
            }
            Self::CurlFailed(code) => {
                write!(formatter, "The update request failed (curl code {code}).")
            }
            Self::CurlInterrupted => {
                formatter.write_str("The update request was interrupted.")
            }
            Self::ManifestRead(error) => write!(
                formatter,
                "Could not read the official update manifest: {error}"
            ),
            Self::ManifestTooLarge => formatter
                .write_str("The official update manifest exceeds the allowed size."),
            Self::DownloadRead(error) => {
                write!(formatter, "Could not read the update download: {error}")
            }
            Self::DownloadTooLarge => formatter
                .write_str("The update download is larger than the official file size."),
            Self::DownloadWrite(error) => {
                write!(formatter, "Could not write the update file: {error}")
            }
            Self::StagingFolder(error) => write!(
                formatter,
                "Could not create an update file in the application folder: {error}"
            ),
            Self::DownloadSize => formatter
                .write_str("The update download does not match the official file size."),
            Self::DownloadChecksum => {
                formatter.write_str("The update file failed SHA-256 verification.")
            }
            Self::SaveVerified(error) => {
                write!(formatter, "Could not save the verified update to disk: {error}")
            }
            Self::CancellationHandle(error) => write!(
                formatter,
                "Could not open the update cancellation handle: {error}"
            ),
            Self::CancellationBusy => {
                formatter.write_str("A download already uses this cancellation handle.")
            }
            Self::Canceled => formatter.write_str("The update download was canceled."),
            Self::Background(message) => formatter.write_str(message),
        }
    }
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetSystemDirectoryW(buffer: *mut u16, capacity: u32) -> u32;
    fn TerminateProcess(process: RawHandle, exit_code: u32) -> i32;
}

#[derive(Clone, Debug)]
pub struct Release {
    pub version: String,
    asset_url: String,
    size: u64,
    sha256: [u8; 32],
}

#[derive(Default)]
pub struct DownloadCancellation {
    state: Mutex<DownloadState>,
}

#[derive(Default)]
struct DownloadState {
    canceled: bool,
    child: Option<OwnedHandle>,
}

impl DownloadCancellation {
    pub fn cancel(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.canceled = true;
        if let Some(child) = &state.child {
            // SAFETY: `state.child` 是本下载专用 curl 子进程句柄的独立副本，
            // 句柄在 `state` 存活期间有效，TerminateProcess 不转移所有权。
            unsafe { TerminateProcess(child.as_raw_handle(), 1) };
        }
    }

    fn is_canceled(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .canceled
    }

    fn attach(&self, child: &Child) -> Result<(), UpdateError> {
        let handle = child
            .as_handle()
            .try_clone_to_owned()
            .map_err(|error| UpdateError::CancellationHandle(error.to_string()))?;
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.canceled {
            return Err(UpdateError::Canceled);
        }
        if state.child.is_some() {
            return Err(UpdateError::CancellationBusy);
        }
        state.child = Some(handle);
        Ok(())
    }

    fn finish(&self) -> bool {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.child.take();
        state.canceled
    }
}

impl Release {
    pub fn checksum(&self) -> String {
        format!("{:x}", sha2::digest::Output::<Sha256>::from(self.sha256))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    version: String,
    size: Option<u64>,
    sha256: Option<String>,
}

pub fn check() -> Result<Option<Release>, UpdateError> {
    let installed =
        Version::parse(env!("CARGO_PKG_VERSION")).map_err(|_| UpdateError::InstalledVersion)?;
    let bytes = transfer(Request::Manifest, read_manifest)?;
    parse_manifest(&bytes, &installed)
}

pub fn download(
    release: &Release,
    cancellation: &DownloadCancellation,
) -> Result<TempPath, UpdateError> {
    if cancellation.is_canceled() {
        return Err(UpdateError::Canceled);
    }
    let executable = std::env::current_exe()
        .map_err(|error| UpdateError::ApplicationMissing(error.to_string()))?;
    let directory = executable
        .parent()
        .ok_or(UpdateError::ApplicationFolder)?;
    let staged = stage_download(directory, release, |file| {
        transfer(Request::Asset(release, cancellation), |body| {
            copy_download(body, file, release.size)
        })
    })?;
    if cancellation.is_canceled() {
        return Err(UpdateError::Canceled);
    }
    Ok(staged)
}

fn parse_manifest(bytes: &[u8], installed: &Version) -> Result<Option<Release>, UpdateError> {
    let manifest: Manifest = serde_json::from_slice(bytes).map_err(|_| UpdateError::Manifest)?;
    let version = Version::parse(&manifest.version).map_err(|_| UpdateError::ManifestVersion)?;
    if !version.pre.is_empty()
        || !version.build.is_empty()
        || manifest.version != version.to_string()
    {
        return Err(UpdateError::UnstableVersion);
    }
    if !version.cmp_precedence(installed).is_gt() {
        // Up-to-date installs do not depend on metadata for earlier download names.
        return Ok(None);
    }
    let size = manifest
        .size
        .filter(|&size| (1..=DOWNLOAD_LIMIT).contains(&size))
        .ok_or(UpdateError::FileSize)?;
    let sha256 = manifest
        .sha256
        .as_deref()
        .and_then(parse_sha256)
        .ok_or(UpdateError::Checksum)?;
    let asset_url = format!("{RELEASES_URL}/v{version}/{ASSET_NAME}");
    Ok(Some(Release {
        version: manifest.version,
        asset_url,
        size,
        sha256,
    }))
}

fn parse_sha256(hex: &str) -> Option<[u8; 32]> {
    if hex.len() != 64 || !hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    let mut digest = [0; 32];
    for (index, byte) in digest.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[index * 2..index * 2 + 2], 16).ok()?;
    }
    Some(digest)
}

fn system_directory() -> Result<PathBuf, UpdateError> {
    let mut path = [0u16; 260];
    // SAFETY: GetSystemDirectoryW 最多写入 `path.len()` 个 UTF-16 单元，且不保留该指针。
    let length = unsafe { GetSystemDirectoryW(path.as_mut_ptr(), path.len() as u32) } as usize;
    if length == 0 || length >= path.len() {
        return Err(UpdateError::SystemFolder);
    }
    let directory = PathBuf::from(OsString::from_wide(&path[..length]));
    if !directory.is_absolute() {
        return Err(UpdateError::SystemFolderPath);
    }
    Ok(directory)
}

enum Request<'a> {
    Manifest,
    Asset(&'a Release, &'a DownloadCancellation),
}

fn transfer<T>(
    request: Request<'_>,
    consume: impl FnOnce(ChildStdout) -> Result<T, UpdateError>,
) -> Result<T, UpdateError> {
    let (url, max_time, limit, cancellation) = match request {
        Request::Manifest => (MANIFEST_URL, "20", MANIFEST_LIMIT, None),
        Request::Asset(release, cancel) => (
            release.asset_url.as_str(),
            "180",
            release.size,
            Some(cancel),
        ),
    };
    let system = system_directory()?;
    let mut command = Command::new(system.join("curl.exe"));
    command
        // curl only honors this option for ignoring curlrc when it is first.
        .args([
            "--disable",
            "--silent",
            "--fail",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--connect-timeout",
            "10",
            "--max-time",
            max_time,
        ])
        .arg("--max-filesize")
        .arg((limit + 1).to_string())
        .args([
            "--user-agent",
            concat!("hu-remote-update/", env!("CARGO_PKG_VERSION")),
        ])
        .env_remove("CURL_CA_BUNDLE")
        .env_remove("SSL_CERT_FILE")
        .env_remove("SSL_CERT_DIR")
        .current_dir(system)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if cancellation.is_some() {
        // GitHub's version-specific asset URL redirects to its HTTPS CDN.
        command.args(["--location", "--max-redirs", "4"]);
    }
    let mut child = command
        .args(["--url", url])
        .spawn()
        .map_err(|error| UpdateError::CurlStart(error.to_string()))?;
    if let Some(cancellation) = cancellation
        && let Err(error) = cancellation.attach(&child)
    {
        let _ = child.kill();
        let _ = child.wait();
        return Err(error);
    }
    let result = child
        .stdout
        .take()
        .ok_or(UpdateError::DownloadStream)
        .and_then(consume);
    if result.is_err() {
        let _ = child.kill();
    }
    let status = child.wait();
    if cancellation.is_some_and(DownloadCancellation::finish) {
        return Err(UpdateError::Canceled);
    }
    let data = result?;
    let status = status.map_err(|error| UpdateError::Wait(error.to_string()))?;
    if !status.success() {
        return Err(match status.code() {
            Some(5..=7) => UpdateError::CurlConnect,
            Some(18) => UpdateError::CurlIncomplete,
            Some(22) => UpdateError::CurlRefused,
            Some(28) => UpdateError::CurlTimeout,
            Some(35 | 51 | 58 | 60) => UpdateError::CurlTls,
            Some(63) => UpdateError::CurlTooLarge,
            Some(code) => UpdateError::CurlFailed(code),
            None => UpdateError::CurlInterrupted,
        });
    }
    Ok(data)
}

fn read_manifest(body: impl Read) -> Result<Vec<u8>, UpdateError> {
    let mut bytes = Vec::new();
    body.take(MANIFEST_LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| UpdateError::ManifestRead(error.to_string()))?;
    if bytes.len() as u64 > MANIFEST_LIMIT {
        return Err(UpdateError::ManifestTooLarge);
    }
    Ok(bytes)
}

fn copy_download(
    mut body: impl Read,
    mut file: impl Write,
    expected_size: u64,
) -> Result<(u64, [u8; 32]), UpdateError> {
    let mut buffer = [0u8; 64 * 1024];
    let mut copied = 0u64;
    let mut hasher = Sha256::new();
    loop {
        let read = match body.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(UpdateError::DownloadRead(error.to_string())),
        };
        copied += read as u64;
        if copied > expected_size {
            return Err(UpdateError::DownloadTooLarge);
        }
        file.write_all(&buffer[..read])
            .map_err(|error| UpdateError::DownloadWrite(error.to_string()))?;
        hasher.update(&buffer[..read]);
    }
    Ok((copied, hasher.finalize().into()))
}

fn stage_download(
    directory: &Path,
    release: &Release,
    save: impl FnOnce(&mut File) -> Result<(u64, [u8; 32]), UpdateError>,
) -> Result<TempPath, UpdateError> {
    let mut temporary = Builder::new()
        .prefix(".hu-remote-update-")
        .suffix(".part")
        .tempfile_in(directory)
        .map_err(|error| UpdateError::StagingFolder(error.to_string()))?;
    let (received, digest) = save(temporary.as_file_mut())?;
    if received != release.size {
        return Err(UpdateError::DownloadSize);
    }
    if digest != release.sha256 {
        return Err(UpdateError::DownloadChecksum);
    }
    temporary
        .as_file()
        .sync_all()
        .map_err(|error| UpdateError::SaveVerified(error.to_string()))?;
    Ok(temporary.into_temp_path())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn manifest(version: &str) -> Value {
        json!({"version": version, "size": 3,
            "sha256": "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"})
    }

    fn parse(document: &Value) -> Result<Option<Release>, UpdateError> {
        parse_manifest(
            &serde_json::to_vec(document).unwrap(),
            &Version::new(0, 2, 4),
        )
    }

    #[test]
    fn checks_version_before_requiring_a_download_and_uses_semver_precedence() {
        assert!(parse(&json!({"version": "0.2.4"})).unwrap().is_none());
        assert!(parse(&json!({"version": "0.2.3"})).unwrap().is_none());
        assert!(parse(&json!({"version": "0.2.5"})).is_err());
        let release = parse(&manifest("0.2.10")).unwrap().unwrap();
        assert_eq!(release.version, "0.2.10");
        assert_eq!(
            release.asset_url,
            format!("{RELEASES_URL}/v0.2.10/{ASSET_NAME}")
        );
    }

    #[test]
    fn rejects_noncanonical_versions_and_alternate_download_sources() {
        for version in [
            "0.2",
            "v0.2.5",
            "0.02.5",
            "0.2.5-rc.1",
            "0.2.5+build",
            "0.2.5/../6",
            "0.2.5 ",
        ] {
            assert!(parse(&manifest(version)).is_err(), "{version}");
        }
        let mut document = manifest("0.2.5");
        document["url"] = json!("https://example.test/custom.exe");
        assert!(parse(&document).is_err());
    }

    #[test]
    fn requires_a_bounded_size_and_an_exact_lowercase_sha256() {
        for invalid in [0, DOWNLOAD_LIMIT + 1] {
            let mut document = manifest("0.2.5");
            document["size"] = json!(invalid);
            assert!(parse(&document).is_err());
        }
        for checksum in [
            "a".repeat(63),
            "A".repeat(64),
            "g".repeat(64),
            "é".repeat(32),
        ] {
            let mut document = manifest("0.2.5");
            document["sha256"] = json!(checksum);
            assert!(parse(&document).is_err());
        }
        assert!(read_manifest(io::repeat(b'x')).is_err());
    }

    #[test]
    fn rejects_and_cleans_oversized_short_and_corrupt_downloads() {
        let release = parse(&manifest("0.2.5")).unwrap().unwrap();
        let directory = tempfile::tempdir().unwrap();
        for (body, expected_error) in [
            (&b"abcd"[..], "larger"),
            (&b"ab"[..], "file size"),
            (&b"abd"[..], "SHA-256"),
        ] {
            let result = stage_download(directory.path(), &release, |file| {
                copy_download(body, file, release.size)
            });
            assert!(result.unwrap_err().to_string().contains(expected_error));
            assert!(directory.path().read_dir().unwrap().next().is_none());
        }
    }

    #[test]
    fn verified_download_is_written_in_the_application_folder() {
        let release = parse(&manifest("0.2.5")).unwrap().unwrap();
        let directory = tempfile::tempdir().unwrap();
        let path = stage_download(directory.path(), &release, |file| {
            copy_download(&b"abc"[..], file, release.size)
        })
        .unwrap();
        assert_eq!(path.parent(), Some(directory.path()));
        assert_eq!(std::fs::read(&path).unwrap(), b"abc");
        drop(path);
        assert!(directory.path().read_dir().unwrap().next().is_none());
    }

    #[test]
    fn cancellation_terminates_only_its_attached_child() {
        let mut child = Command::new(
            system_directory()
                .unwrap()
                .join("WindowsPowerShell/v1.0/powershell.exe"),
        )
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Start-Sleep -Seconds 6",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .unwrap();
        let cancellation = DownloadCancellation::default();
        cancellation.attach(&child).unwrap();
        let started = std::time::Instant::now();
        cancellation.cancel();
        assert!(!child.wait().unwrap().success());
        assert!(started.elapsed() < std::time::Duration::from_secs(3));
        assert!(cancellation.finish());
        let release = parse(&manifest("0.2.5")).unwrap().unwrap();
        assert_eq!(
            download(&release, &cancellation).unwrap_err(),
            UpdateError::Canceled
        );
    }
}
