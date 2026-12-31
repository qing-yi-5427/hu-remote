use std::ffi::OsString;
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
const CANCELED: &str = "The update download was canceled.";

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
            // This owned duplicate refers exclusively to this download's curl child.
            unsafe { TerminateProcess(child.as_raw_handle(), 1) };
        }
    }

    fn is_canceled(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .canceled
    }

    fn attach(&self, child: &Child) -> Result<(), String> {
        let handle = child
            .as_handle()
            .try_clone_to_owned()
            .map_err(|error| format!("Could not open the update cancellation handle: {error}"))?;
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.canceled {
            return Err(CANCELED.into());
        }
        if state.child.is_some() {
            return Err("A download already uses this cancellation handle.".into());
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

pub fn check() -> Result<Option<Release>, String> {
    let installed = Version::parse(env!("CARGO_PKG_VERSION"))
        .map_err(|_| "The installed application version is invalid.".to_owned())?;
    let bytes = transfer(Request::Manifest, read_manifest)?;
    parse_manifest(&bytes, &installed)
}

pub fn download(
    release: &Release,
    cancellation: &DownloadCancellation,
) -> Result<TempPath, String> {
    if cancellation.is_canceled() {
        return Err(CANCELED.into());
    }
    let executable = std::env::current_exe()
        .map_err(|error| format!("Could not locate the running application: {error}"))?;
    let directory = executable
        .parent()
        .ok_or("Could not locate the application folder.")?;
    let staged = stage_download(directory, release, |file| {
        transfer(Request::Asset(release, cancellation), |body| {
            copy_download(body, file, release.size)
        })
    })?;
    if cancellation.is_canceled() {
        return Err(CANCELED.into());
    }
    Ok(staged)
}

pub(super) fn parse_manifest(bytes: &[u8], installed: &Version) -> Result<Option<Release>, String> {
    let manifest: Manifest = serde_json::from_slice(bytes)
        .map_err(|_| "The official update manifest is invalid.".to_owned())?;
    let version = Version::parse(&manifest.version)
        .map_err(|_| "The official update version is invalid.".to_owned())?;
    if !version.pre.is_empty()
        || !version.build.is_empty()
        || manifest.version != version.to_string()
    {
        return Err(
            "The official update version must be a stable major.minor.patch version.".into(),
        );
    }
    if !version.cmp_precedence(installed).is_gt() {
        // Up-to-date installs do not depend on metadata for earlier download names.
        return Ok(None);
    }
    let size = manifest
        .size
        .filter(|&size| (1..=DOWNLOAD_LIMIT).contains(&size))
        .ok_or("The official update file size is unavailable or out of range.")?;
    let sha256 = manifest
        .sha256
        .as_deref()
        .and_then(parse_sha256)
        .ok_or("The official update has no valid SHA-256 checksum.")?;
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

fn system_directory() -> Result<PathBuf, String> {
    let mut path = [0u16; 260];
    // The API writes at most `capacity` UTF-16 code units to `path`.
    let length = unsafe { GetSystemDirectoryW(path.as_mut_ptr(), path.len() as u32) } as usize;
    if length == 0 || length >= path.len() {
        return Err("Could not locate the Windows system folder for curl.exe.".into());
    }
    let directory = PathBuf::from(OsString::from_wide(&path[..length]));
    if !directory.is_absolute() {
        return Err("The Windows system folder path is invalid.".into());
    }
    Ok(directory)
}

enum Request<'a> {
    Manifest,
    Asset(&'a Release, &'a DownloadCancellation),
}

fn transfer<T>(
    request: Request<'_>,
    consume: impl FnOnce(ChildStdout) -> Result<T, String>,
) -> Result<T, String> {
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
        .map_err(|error| format!("Could not start Windows curl.exe: {error}"))?;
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
        .ok_or_else(|| "Could not open the update download stream.".to_owned())
        .and_then(consume);
    if result.is_err() {
        let _ = child.kill();
    }
    let status = child.wait();
    if cancellation.is_some_and(DownloadCancellation::finish) {
        return Err(CANCELED.into());
    }
    let data = result?;
    let status =
        status.map_err(|error| format!("Could not wait for the update request: {error}"))?;
    if !status.success() {
        return Err(match status.code() {
            Some(5..=7) => "Could not connect to the official GitHub update service.".into(),
            Some(18) => "The official update response was incomplete.".into(),
            Some(22) => {
                "GitHub refused the update request or the update file is unavailable.".into()
            }
            Some(28) => "The update request timed out.".into(),
            Some(35 | 51 | 58 | 60) => {
                "Could not verify the HTTPS connection to the update service.".into()
            }
            Some(63) => "The update response exceeds the allowed size.".into(),
            Some(code) => format!("The update request failed (curl code {code})."),
            None => "The update request was interrupted.".into(),
        });
    }
    Ok(data)
}

fn read_manifest(body: impl Read) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    body.take(MANIFEST_LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("Could not read the official update manifest: {error}"))?;
    if bytes.len() as u64 > MANIFEST_LIMIT {
        return Err("The official update manifest exceeds the allowed size.".into());
    }
    Ok(bytes)
}

fn copy_download(
    mut body: impl Read,
    mut file: impl Write,
    expected_size: u64,
) -> Result<(u64, [u8; 32]), String> {
    let mut buffer = [0u8; 64 * 1024];
    let mut copied = 0u64;
    let mut hasher = Sha256::new();
    loop {
        let read = match body.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(format!("Could not read the update download: {error}")),
        };
        copied += read as u64;
        if copied > expected_size {
            return Err("The update download is larger than the official file size.".into());
        }
        file.write_all(&buffer[..read])
            .map_err(|error| format!("Could not write the update file: {error}"))?;
        hasher.update(&buffer[..read]);
    }
    Ok((copied, hasher.finalize().into()))
}

fn stage_download(
    directory: &Path,
    release: &Release,
    save: impl FnOnce(&mut File) -> Result<(u64, [u8; 32]), String>,
) -> Result<TempPath, String> {
    let mut temporary = Builder::new()
        .prefix(".hu-remote-update-")
        .suffix(".part")
        .tempfile_in(directory)
        .map_err(|error| {
            format!("Could not create an update file in the application folder: {error}")
        })?;
    let (received, digest) = save(temporary.as_file_mut())?;
    if received != release.size {
        return Err("The update download does not match the official file size.".into());
    }
    if digest != release.sha256 {
        return Err("The update file failed SHA-256 verification.".into());
    }
    temporary
        .as_file()
        .sync_all()
        .map_err(|error| format!("Could not save the verified update to disk: {error}"))?;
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

    fn parse(document: &Value) -> Result<Option<Release>, String> {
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
            assert!(result.unwrap_err().contains(expected_error));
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
        assert_eq!(download(&release, &cancellation).unwrap_err(), CANCELED);
    }
}
