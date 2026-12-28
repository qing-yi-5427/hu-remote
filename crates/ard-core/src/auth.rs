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
    question: Option<SessionQuestion>,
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
    submitted: Option<&(dyn Fn() + Send + Sync)>,
) -> Result<Zeroizing<[u8; 16]>, Error> {
    writer.write_all(&[33, 0, 0, 0, 10, 1, 0, b'R', b'S', b'A', b'1', 0, 0, 0, 0])?;
    let len = reader.u32()? as usize;
    let reply = reader.read_bytes(len, 8192)?;
    let mut header = reply.as_slice();
    let _version = u16::from_le_bytes(header.array()?);
    let _response = header.u16()?;
    let key_len = header.u16()? as usize;
    if key_len > header.len() {
        return Err(invalid("Mac RSA 登录应答无效。").into());
    }
    let der = &header[..key_len];
    let server = RsaPublicKey::from_pkcs1_der(der)
        .or_else(|_| RsaPublicKey::from_public_key_der(der))
        .map_err(|_| Error::Authentication(crate::identity::INVALID))?;
    if !(1024..=4096).contains(&server.n().bits()) {
        return Err(Error::Authentication(crate::identity::INVALID));
    }
    if let Some(identity) = identity {
        // Trust errors are terminal for this login on both platforms. Keep
        // them distinct from transport failures without parsing UI text.
        identity.verify(&server).map_err(Error::Authentication)?;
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
    if let Some(sent) = submitted {
        sent();
    }
    let size = reader.u32()? as usize;
    if size > 8192 {
        return Err(invalid("Mac RSA 登录应答无效。").into());
    }
    reader.skip(size)?;
    Ok(key)
}

#[test]
fn changed_or_unavailable_login_identity_stops_before_credentials() {
    use crate::identity::{CHANGED, HostIdentity, UNAVAILABLE};
    use rsa::pkcs1::EncodeRsaPublicKey;
    let dir = tempfile::tempdir().unwrap();
    let identity = HostIdentity::at(dir.path(), "fixture.invalid", 5900);
    let make = |n| {
        RsaPublicKey::new(
            (rsa::BigUint::from(1u32) << 1023) + rsa::BigUint::from(n),
            65537u32.into(),
        )
        .unwrap()
    };
    let first = make(3u32);
    identity.verify(&first).unwrap();
    let changed = make(5u32).to_pkcs1_der().unwrap();
    let der = changed.as_bytes();
    let mut response = Vec::new();
    response.extend_from_slice(&((6 + der.len()) as u32).to_be_bytes());
    response.extend_from_slice(&[1, 0, 0, 0]);
    response.extend_from_slice(&(der.len() as u16).to_be_bytes());
    response.extend_from_slice(der);

    let blocked = dir.path().join("not-a-directory");
    std::fs::write(&blocked, b"").unwrap();
    let inaccessible = HostIdentity::at(&blocked, "fixture.invalid", 5900);
    for (pin, expected) in [(&identity, CHANGED), (&inaccessible, UNAVAILABLE)] {
        let mut sent = Vec::new();
        let result = ard_rsa(
            &mut response.as_slice(),
            &mut sent,
            "fixture",
            "demo",
            Some(pin),
            Some(&|| panic!("identity refusal must precede login progress")),
        );
        assert!(matches!(result, Err(Error::Authentication(reason)) if reason == expected));
        assert_eq!(
            &sent,
            &[33, 0, 0, 0, 10, 1, 0, b'R', b'S', b'A', b'1', 0, 0, 0, 0]
        );
    }
    identity.verify(&first).unwrap();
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

struct SessionQuestion {
    allowed: u32,
    username: Vec<u8>,
}

impl SessionQuestion {
    fn command(&self, display: DisplayMode) -> Option<u8> {
        let cmd = match display {
            DisplayMode::Virtual => 2,
            DisplayMode::Shared if self.username.is_empty() && self.allowed & 2 == 0 => 0,
            DisplayMode::Shared => 1,
        };
        (self.allowed & (1 << cmd) != 0).then_some(cmd)
    }
}

impl Handshake {
    pub(crate) fn offer(&self) -> crate::DisplayOffer {
        let allowed = |mode| {
            self.question
                .as_ref()
                .is_none_or(|q| q.command(mode).is_some())
        };
        crate::DisplayOffer {
            shared: allowed(DisplayMode::Shared),
            virtual_display: self.question.is_some() && allowed(DisplayMode::Virtual),
            high_performance: allowed(DisplayMode::Virtual)
                && crate::hp_control::offers_high_performance(&self.bitmap),
            console_user: self.question.as_ref().map_or_else(String::new, |q| {
                String::from_utf8_lossy(&q.username)
                    .chars()
                    .filter(|c| !c.is_control())
                    .collect()
            }),
        }
    }

    /// Return true only for an actual, confirmed virtual login. Advertising
    /// a media route alone can never authorize a standard RFB fallback.
    pub(crate) fn select(
        &self,
        reader: &mut impl Read,
        writer: &mut impl Write,
        display: DisplayMode,
        media: bool,
    ) -> Result<bool, Error> {
        if let Some(question) = &self.question {
            let cmd = question
                .command(display)
                .ok_or(Error::Authentication("Mac 未授权此显示会话。"))?;
            answer_question(reader, writer, &question.username, cmd)?;
            return Ok(display == DisplayMode::Virtual);
        }
        if display == DisplayMode::Virtual
            && !(media && crate::hp_control::offers_high_performance(&self.bitmap))
        {
            return Err(Error::Protocol("Mac 未提供独立的虚拟显示会话。"));
        }
        Ok(false)
    }
}

fn read_question(reader: &mut impl Read) -> Result<SessionQuestion, Error> {
    let len = reader.u16()? as usize;
    let info = reader.read_bytes(len, 8192)?;
    let mut header = info.as_slice();
    let _version = header.u16()?;
    let allowed = header.u32()?;
    header.skip(4)?;
    let username = header.split(|&byte| byte == 0).next().unwrap_or_default();
    Ok(SessionQuestion {
        allowed,
        username: username[..username.len().min(63)].to_vec(),
    })
}

fn answer_question(
    reader: &mut impl Read,
    writer: &mut impl Write,
    username: &[u8],
    command: u8,
) -> Result<(), Error> {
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
    identity: Option<&crate::identity::HostIdentity>,
    mut submitted: Option<&(dyn Fn() + Send + Sync)>,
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
            Some(ard_rsa(
                reader,
                writer,
                username,
                password,
                identity,
                submitted.take(),
            )?)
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
    if let Some(sent) = submitted {
        sent();
    }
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
    let mut question = None;
    let title = if extended {
        bitmap.copy_from_slice(&description[6..22]);
        let flags = u32::from_be_bytes(description[2..6].try_into().unwrap());
        if flags & 4 != 0 {
            question = Some(read_question(reader)?);
        }
        description[22..]
            .rsplit(|&byte| byte == 0)
            .next()
            .unwrap_or_default()
    } else {
        description.as_slice()
    };
    Ok(Handshake {
        native,
        bitmap,
        question,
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

#[cfg(test)]
mod display_tests {
    use super::{DisplayMode::*, *};

    fn peer(allowed: Option<u32>, user: &[u8], hp: bool) -> Handshake {
        let mut bitmap = [0u8; 16];
        if hp {
            bitmap[3] = 0x0c;
        }
        let question = allowed.map(|mask| {
            let mut record = Vec::from((10 + user.len() as u16).to_be_bytes());
            record.extend([0, 1]);
            record.extend(mask.to_be_bytes());
            record.extend([0; 4]);
            record.extend(user);
            read_question(&mut record.as_slice()).unwrap()
        });
        Handshake {
            native: true,
            bitmap,
            question,
            key: None,
            name: String::new(),
            width: 640,
            height: 480,
        }
    }

    #[test]
    fn direct_media_offers_do_not_authorize_standard_virtual_fallback() {
        let init = peer(None, b"", true);
        let offer = init.offer();
        assert!(offer.shared && offer.high_performance && !offer.virtual_display);
        let mut wire = Vec::new();
        assert!(
            !init
                .select(&mut io::empty(), &mut wire, Virtual, true)
                .unwrap()
        );
        assert!(
            init.select(&mut io::empty(), &mut wire, Virtual, false)
                .is_err()
        );
        assert!(wire.is_empty());
        let init = peer(Some(2), b"console", true);
        assert!(!init.offer().high_performance);
        assert!(
            init.select(&mut io::empty(), &mut wire, Virtual, true)
                .is_err()
        );
        assert!(wire.is_empty());
    }

    #[test]
    fn only_a_confirmed_command_two_grants_a_virtual_session() {
        for (mask, user, mode, expected) in [
            (1, "", Shared, 0),
            (3, "", Shared, 1),
            (2, "user", Shared, 1),
            (6, "示例", Virtual, 2),
        ] {
            let init = peer(Some(mask), user.as_bytes(), false);
            let mut wire = Vec::new();
            let replies: &[u8] = &[0, 6, 0, 1, 0, 0, 0, 2, 0, 6, 0, 1, 0, 0, 0, 4];
            let result = init.select(&mut &*replies, &mut wire, mode, false).unwrap();
            assert_eq!(result, expected == 2);
            assert_eq!(wire.len(), 74);
            assert_eq!(wire[8], expected);
            assert_eq!(&wire[10..10 + user.len()], user.as_bytes());
            let denial: &[u8] = &[0, 6, 0, 1, 0, 0, 0, 1];
            assert!(
                init.select(&mut &*denial, &mut Vec::new(), mode, false)
                    .is_err()
            );
        }
    }

    #[test]
    fn session_question_only_exposes_bounded_console_text() {
        let init = peer(Some(5), b"a\nb\0ignored", true);
        let offer = init.offer();
        assert_eq!(offer.console_user, "ab");
        assert!(!offer.shared && offer.virtual_display && offer.high_performance);
        assert!(read_question(&mut &[0, 2, 0, 0][..]).is_err());
        assert!(read_question(&mut &[0x20, 1][..]).is_err());
    }
}
