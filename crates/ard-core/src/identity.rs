use rsa::pkcs1::{DecodeRsaPublicKey, EncodeRsaPublicKey};
use rsa::{RsaPublicKey, pkcs8::DecodePublicKey, traits::PublicKeyParts};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Write},
    net::IpAddr,
    path::{Path, PathBuf},
};

pub const CHANGED: &str = "Mac 登录密钥已改变。请在 Mac 上核实身份，再到高级设置中重置信任。";
pub const NO_IDENTITY: &str = "此 Mac 的登录方式无法验证主机身份。请通过 SSH 隧道连接。";
pub const UNAVAILABLE: &str = "无法读取或保存 Mac 的登录密钥。请检查本地配置目录。";
pub const INVALID: &str = "Mac RSA 登录密钥无效。";

#[derive(Clone)]
pub struct HostIdentity(PathBuf);

impl HostIdentity {
    pub fn for_endpoint(host: &str, port: u16) -> io::Result<Self> {
        let data = std::env::var_os("LOCALAPPDATA").ok_or_else(|| io::Error::other(UNAVAILABLE))?;
        Ok(Self::at(
            &PathBuf::from(data).join("PerchDesk").join("trusted-hosts"),
            host,
            port,
        ))
    }

    pub fn for_ssh_endpoint(host: &str, port: u16) -> io::Result<Self> {
        let data = std::env::var_os("LOCALAPPDATA").ok_or_else(|| io::Error::other(UNAVAILABLE))?;
        Ok(Self::at(
            &PathBuf::from(data)
                .join("PerchDesk")
                .join("trusted-ssh-hosts"),
            host,
            port,
        ))
    }

    pub fn verify_ssh_key(&self, fingerprint: &[u8; 32]) -> io::Result<()> {
        self.check_or_record(fingerprint)
    }

    /// Use a platform-provided private directory, e.g. Android's noBackupFilesDir.
    /// The directory determines the trust namespace. Never take it from a peer.
    pub fn at(dir: &Path, host: &str, port: u16) -> Self {
        let name = host
            .trim()
            .trim_matches(['[', ']'])
            .trim_end_matches('.')
            .to_ascii_lowercase();
        let name = name.parse::<IpAddr>().map_or(name, |ip| ip.to_string());
        let endpoint = format!("{name}\n{port}");
        Self(dir.join(format!("{:x}", Sha256::digest(endpoint.as_bytes()))))
    }

    pub fn verify_der(&self, der: &[u8]) -> io::Result<()> {
        let key = RsaPublicKey::from_pkcs1_der(der)
            .or_else(|_| RsaPublicKey::from_public_key_der(der))
            .map_err(|_| io::Error::other(INVALID))?;
        self.verify(&key)
    }

    pub(crate) fn verify(&self, key: &RsaPublicKey) -> io::Result<()> {
        if !(1024..=4096).contains(&key.n().bits()) {
            return Err(io::Error::other(INVALID));
        }
        let canonical = key.to_pkcs1_der().map_err(|_| io::Error::other(INVALID))?;
        let fingerprint = Sha256::digest(canonical.as_bytes());
        self.check_or_record(fingerprint.as_ref())
    }

    fn check_or_record(&self, fingerprint: &[u8; 32]) -> io::Result<()> {
        let compare = |saved: &[u8]| {
            if saved == fingerprint {
                Ok(())
            } else {
                Err(io::Error::other(CHANGED))
            }
        };
        match fs::read(&self.0) {
            Ok(saved) => return compare(&saved),
            Err(err) if err.kind() == io::ErrorKind::NotFound => (),
            Err(_) => return Err(io::Error::other(UNAVAILABLE)),
        }
        let parent = self.0.parent().expect("endpoint file");
        let record = || -> io::Result<()> {
            fs::create_dir_all(parent)?;
            let mut temp = tempfile::NamedTempFile::new_in(parent)?;
            temp.write_all(fingerprint)?;
            temp.as_file().sync_all()?;
            temp.persist_noclobber(&self.0).map_err(|err| err.error)?;
            Ok(())
        };
        match record() {
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                compare(&fs::read(&self.0).map_err(|_| io::Error::other(UNAVAILABLE))?)
            }
            Err(_) => Err(io::Error::other(UNAVAILABLE)),
            ok => ok,
        }
    }

    pub fn forget(&self) -> io::Result<()> {
        match fs::remove_file(&self.0) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            other => other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_and_studio_recognize_both_encodings_of_one_key() {
        use rsa::{BigUint, pkcs8::EncodePublicKey};
        let dir = tempfile::tempdir().unwrap();
        let identity = HostIdentity::at(dir.path(), "test.invalid", 5900);
        let key = RsaPublicKey::new(
            (BigUint::from(1u32) << 1023) + BigUint::from(3u32),
            65537u32.into(),
        )
        .unwrap();
        identity.verify(&key).unwrap();
        identity
            .verify_der(key.to_public_key_der().unwrap().as_bytes())
            .unwrap();
        identity
            .verify_der(key.to_pkcs1_der().unwrap().as_bytes())
            .unwrap();
        assert!(identity.verify_der(b"invalid key").is_err());
    }
    #[test]
    fn concurrent_first_use_has_one_winner_and_reset_is_scoped_to_endpoint() {
        let dir = tempfile::tempdir().unwrap();
        let a = HostIdentity::at(dir.path(), "Mini.LOCAL.", 5900);
        let b = HostIdentity::at(dir.path(), "mini.local", 5900);
        let results = std::thread::scope(|scope| {
            let first = scope.spawn(|| a.check_or_record(&[1; 32]));
            let second = scope.spawn(|| b.check_or_record(&[2; 32]));
            (
                first.join().unwrap().is_ok(),
                second.join().unwrap().is_ok(),
            )
        });
        assert_ne!(results.0, results.1);
        let other = HostIdentity::at(dir.path(), "mini.local", 5901);
        other.check_or_record(&[5; 32]).unwrap();
        a.forget().unwrap();
        b.check_or_record(&[3; 32]).unwrap();
        assert!(other.check_or_record(&[3; 32]).is_err());
    }

    #[test]
    fn platform_trust_directories_are_separate_and_normalize_ipv6() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("a");
        let second = dir.path().join("b");
        let key = HostIdentity::at(&first, "[2001:db8::7]", 5900);
        key.check_or_record(&[1; 32]).unwrap();
        let same = HostIdentity::at(&first, "2001:DB8:0:0:0:0:0:7", 5900);
        assert!(same.check_or_record(&[2; 32]).is_err());
        let other = HostIdentity::at(&second, "2001:db8::7", 5900);
        other.check_or_record(&[2; 32]).unwrap();
        key.forget().unwrap();
        same.check_or_record(&[4; 32]).unwrap();
        assert!(other.check_or_record(&[4; 32]).is_err());
    }
}
