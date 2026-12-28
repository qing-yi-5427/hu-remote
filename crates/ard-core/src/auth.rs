use std::io::{self, Read, Write};

use aes::Aes128;
use aes::cipher::{Block, BlockEncrypt, KeyInit};
use des::Des;
use md5::{Digest, Md5};
use num_bigint::BigUint;
use rand::{RngCore, rngs::OsRng};
use rsa::{
    Pkcs1v15Encrypt, RsaPublicKey, pkcs1::DecodeRsaPublicKey, pkcs8::DecodePublicKey,
    traits::PublicKeyParts,
};
use zeroize::{Zeroize, Zeroizing};

use crate::wire::{ReadWire, invalid};
use crate::{Authentication, DisplayMode, Error};

pub(crate) struct Handshake {
    pub(crate) native: bool,
    pub(crate) bitmap: [u8; 16],
    pub(crate) virtual_granted: bool,
    pub(crate) key: Option<Zeroizing<[u8; 16]>>,
    pub(crate) name: String,
    pub(crate) width: u16,
    pub(crate) height: u16,
}

fn rng(buffer: &mut [u8]) -> io::Result<()> {
    OsRng.try_fill_bytes(buffer).map_err(io::Error::other)
}

fn credentials(username: &str, password: &str) -> io::Result<Zeroizing<[u8; 128]>> {
    if username.len() > 63 || password.len() > 63 {
        return Err(invalid("Mac 账户名或密码过长。"));
    }
    let mut data = Zeroizing::new([0; 128]);
    rng(&mut *data)?;
    data[..username.len()].copy_from_slice(username.as_bytes());
    data[username.len()] = 0;
    data[64..64 + password.len()].copy_from_slice(password.as_bytes());
    data[64 + password.len()] = 0;
    Ok(data)
}

fn encrypt_credentials(secret: &[u8; 16], plain: &mut [u8; 128]) {
    let cipher = Aes128::new(secret.into());
    for block in plain.as_chunks_mut::<16>().0 {
        cipher.encrypt_block(Block::<Aes128>::from_mut_slice(block));
    }
}

fn ard_dh(
    reader: &mut impl Read,
    writer: &mut impl Write,
    username: &str,
    password: &str,
) -> io::Result<Zeroizing<[u8; 16]>> {
    let generator = BigUint::from(reader.u16()?);
    let size = reader.u16()? as usize;
    if !(64..=512).contains(&size) || generator < BigUint::from(2u8) {
        return Err(invalid("Mac 账户登录参数不受支持。"));
    }
    let prime = BigUint::from_bytes_be(&reader.read_bytes(size, 512)?);
    let public = BigUint::from_bytes_be(&reader.read_bytes(size, 512)?);
    if !prime.bit(0) || prime.bits() < (size * 8 - 7) as u64 || public <= BigUint::from(1u8) {
        return Err(invalid("Mac 账户登录参数无效。"));
    }
    let largest = &prime - 1u8;
    if public >= largest || generator >= largest {
        return Err(invalid("Mac 账户登录参数无效。"));
    }
    let mut entropy = Zeroizing::new([0; 32]);
    rng(&mut *entropy)?;
    let exponent = BigUint::from_bytes_be(&*entropy) + 2u8;
    let shared = Zeroizing::new(public.modpow(&exponent, &prime).to_bytes_be());
    let mut padded = Zeroizing::new(vec![0; size]);
    padded[size - shared.len()..].copy_from_slice(&shared);
    let mut hash = Md5::digest(&*padded);
    let mut key = Zeroizing::new([0; 16]);
    key.copy_from_slice(&hash);
    hash.as_mut_slice().zeroize();
    let mut data = credentials(username, password)?;
    encrypt_credentials(&key, &mut data);
    writer.write_all(&*data)?;
    let client_public = generator.modpow(&exponent, &prime).to_bytes_be();
    padded.fill(0);
    padded[size - client_public.len()..].copy_from_slice(&client_public);
    writer.write_all(&padded)?;
    Ok(key)
}

fn ard_rsa(
    reader: &mut impl Read,
    writer: &mut impl Write,
    username: &str,
    password: &str,
    identity: Option<&crate::identity::HostIdentity>,
) -> io::Result<Zeroizing<[u8; 16]>> {
    writer.write_all(&[33, 0, 0, 0, 10, 1, 0, b'R', b'S', b'A', b'1', 0, 0, 0, 0])?;
    let len = reader.u32()? as usize;
    let reply = reader.read_bytes(len, 8192)?;
    let mut header = reply.as_slice();
    let _version = u16::from_le_bytes(header.array()?);
    let _response = header.u16()?;
    let key_len = header.u16()? as usize;
    if key_len > header.len() {
        return Err(invalid("Mac RSA 登录应答无效。"));
    }
    let der = &header[..key_len];
    let server = RsaPublicKey::from_pkcs1_der(der)
        .or_else(|_| RsaPublicKey::from_public_key_der(der))
        .map_err(|_| invalid("Mac RSA 登录密钥无效。"))?;
    if !(1024..=4096).contains(&server.n().bits()) {
        return Err(invalid("Mac RSA 登录密钥长度不受支持。"));
    }
    if let Some(identity) = identity {
        identity.verify(&server)?;
    }
    let mut key = Zeroizing::new([0; 16]);
    rng(&mut *key)?;
    let mut data = credentials(username, password)?;
    encrypt_credentials(&key, &mut data);
    let sealed_key = server
        .encrypt(&mut OsRng, Pkcs1v15Encrypt, &*key)
        .map_err(|_| invalid("无法加密 Mac 账户登录信息。"))?;
    let mut blob = Zeroizing::new(Vec::with_capacity(142 + sealed_key.len()));
    blob.extend_from_slice(&((138 + sealed_key.len()) as u32).to_be_bytes());
    blob.extend_from_slice(&[1, 0, b'R', b'S', b'A', b'1', 0, 1]);
    blob.extend_from_slice(&*data);
    blob.extend_from_slice(&(sealed_key.len() as u16).to_le_bytes());
    blob.extend_from_slice(&sealed_key);
    writer.write_all(&blob)?;
    let size = reader.u32()? as usize;
    if size > 8192 {
        return Err(invalid("Mac RSA 登录应答无效。"));
    }
    reader.skip(size)?;
    Ok(key)
}

fn vnc(reader: &mut impl Read, writer: &mut impl Write, password: &str) -> io::Result<()> {
    let mut key = Zeroizing::new([0; 8]);
    for (output, ch) in key.iter_mut().zip(password.chars()) {
        *output = (ch as u8).reverse_bits();
    }
    let mut challenge = Zeroizing::new(reader.array::<16>()?);
    let cipher = Des::new((&*key).into());
    for block in challenge.as_chunks_mut::<8>().0 {
        cipher.encrypt_block(Block::<Des>::from_mut_slice(block));
    }
    writer.write_all(&*challenge)
}

fn choose_session(
    reader: &mut impl Read,
    writer: &mut impl Write,
    display: DisplayMode,
) -> Result<(), Error> {
    let len = reader.u16()? as usize;
    let info = reader.read_bytes(len, 8192)?;
    let mut header = info.as_slice();
    let _version = header.u16()?;
    let allowed = header.u32()?;
    header.skip(4)?;
    let username = header.split(|&byte| byte == 0).next().unwrap_or_default();
    let command = match display {
        DisplayMode::Virtual => 2,
        DisplayMode::Shared if username.is_empty() && allowed & 2 == 0 => 0,
        DisplayMode::Shared => 1,
    };
    if allowed & (1 << command) == 0 {
        return Err(Error::Authentication("Mac 未授权此显示会话。"));
    }
    let mut message = [0; 74];
    message[..4].copy_from_slice(&[0, 72, 0, 1]);
    message[8] = command;
    let length = username.len().min(63);
    message[10..10 + length].copy_from_slice(&username[..length]);
    writer.write_all(&message)?;
    loop {
        let len = reader.u16()? as usize;
        let result = reader.read_bytes(len, 8192)?;
        let mut header = result.as_slice();
        let _version = header.u16()?;
        match header.u32()? {
            0 | 4 => return Ok(()),
            2 | 3 => (),
            _ => return Err(Error::Authentication("Mac 拒绝了屏幕共享会话。")),
        }
    }
}

pub(crate) fn handshake(
    reader: &mut impl Read,
    writer: &mut impl Write,
    auth: &Authentication,
    display: DisplayMode,
    identity: Option<&crate::identity::HostIdentity>,
    allow_media_route: bool,
) -> Result<Handshake, Error> {
    let banner = reader.array::<12>()?;
    if !banner.starts_with(b"RFB 003.")
        || !banner[8..11].iter().all(u8::is_ascii_digit)
        || banner[11] != b'\n'
    {
        return Err(Error::Protocol("这个地址没有提供受支持的屏幕共享服务。"));
    }
    let minor = u16::from(banner[8] - b'0') * 100
        + u16::from(banner[9] - b'0') * 10
        + u16::from(banner[10] - b'0');
    if minor < 3 {
        return Err(Error::Protocol("屏幕共享服务的 RFB 版本不受支持。"));
    }
    let wants_native = !matches!(auth, Authentication::VncPassword(_));
    let native = minor == 889 && wants_native;
    if wants_native && !native {
        return Err(Error::Protocol(
            "Mac 未提供支持全程加密的原生屏幕共享协议。",
        ));
    }
    let version = if minor >= 8 {
        8
    } else if minor == 7 {
        7
    } else {
        3
    };
    writer.write_all(match (native, version) {
        (true, _) => b"RFB 003.889\n",
        (_, 8) => b"RFB 003.008\n",
        (_, 7) => b"RFB 003.007\n",
        _ => b"RFB 003.003\n",
    })?;
    let offered = if version == 3 {
        let value = reader.u32()?;
        if value == 0 {
            reader.text()?;
            return Err(Error::Authentication("远端拒绝了连接。"));
        }
        u8::try_from(value).ok().into_iter().collect::<Vec<_>>()
    } else {
        let count = reader.u8()?;
        if count == 0 {
            reader.text()?;
            return Err(Error::Authentication("远端拒绝了连接。"));
        }
        reader.read_bytes(count as usize, 255)?
    };
    let key = match auth {
        Authentication::MacAccount { username, password } if offered.contains(&33) => {
            Some(ard_rsa(reader, writer, username, password, identity)?)
        }
        Authentication::MacAccount { username, password } if offered.contains(&30) => {
            if identity.is_some() {
                return Err(Error::Authentication(crate::identity::NO_IDENTITY));
            }
            writer.write_all(&[30])?;
            Some(ard_dh(reader, writer, username, password)?)
        }
        Authentication::MacAccount { .. } => {
            return Err(Error::Authentication("Mac 未提供受支持的账户登录方式。"));
        }
        Authentication::Consent { name, observe } => {
            let scheme = if *observe { 31 } else { 32 };
            if !offered.contains(&scheme) {
                return Err(Error::Authentication("Mac 不接受此次屏幕共享请求。"));
            }
            writer.write_all(&[scheme])?;
            // Apple 31/32 use the same challenge and encrypted 64-byte
            // fields as 30, but the user must approve the request on the Mac.
            Some(ard_dh(reader, writer, name.trim(), "")?)
        }
        Authentication::VncPassword(password) if offered.contains(&2) => {
            if version >= 7 {
                writer.write_all(&[2])?;
            }
            vnc(reader, writer, password)?;
            None
        }
        Authentication::VncPassword(_) => {
            return Err(Error::Authentication("Mac 未启用 VNC 专用密码登录。"));
        }
    };
    if reader.u32()? != 0 {
        if matches!(auth, Authentication::Consent { .. }) {
            return Err(Error::Authentication("Mac 未批准这次屏幕共享请求。"));
        }
        return Err(Error::Authentication("Mac 未接受该账户或密码。"));
    }
    writer.write_all(&[if native { 0xc1 } else { 1 }])?;
    let width = reader.u16()?;
    let height = reader.u16()?;
    reader.skip(16)?;
    let description = reader.text()?;
    let extended = native && description.len() >= 22 && description[0] == 0;
    let mut bitmap = [0u8; 16];
    let mut virtual_granted = false;
    let title = if extended {
        bitmap.copy_from_slice(&description[6..22]);
        let flags = u32::from_be_bytes(description[2..6].try_into().unwrap());
        if flags & 4 != 0 {
            choose_session(reader, writer, display)?;
            virtual_granted = display == DisplayMode::Virtual;
        } else if display == DisplayMode::Virtual
            && !(allow_media_route && crate::hp_control::offers_high_performance(&bitmap))
        {
            return Err(Error::Protocol("Mac 未提供独立的虚拟显示会话。"));
        }
        description[22..]
            .rsplit(|&byte| byte == 0)
            .next()
            .unwrap_or_default()
    } else {
        if native && display == DisplayMode::Virtual {
            return Err(Error::Protocol("Mac 未提供独立的虚拟显示会话。"));
        }
        description.as_slice()
    };
    Ok(Handshake {
        native,
        bitmap,
        virtual_granted,
        key,
        name: String::from_utf8_lossy(title).into_owned(),
        width,
        height,
    })
}

#[cfg(test)]
mod credential_tests {
    use super::credentials;

    #[test]
    fn fixed_credentials_fields_reserve_space_for_their_nul() {
        let field = format!("{}a", "é".repeat(31));
        let payload = credentials(&field, &field).unwrap();
        assert_eq!(&payload[..63], field.as_bytes());
        assert_eq!(&payload[64..127], field.as_bytes());
        assert_eq!((payload[63], payload[127]), (0, 0));
        let too_long = "é".repeat(32);
        assert!(credentials(&too_long, "fixture").is_err());
        assert!(credentials("fixture", &too_long).is_err());
    }
}
