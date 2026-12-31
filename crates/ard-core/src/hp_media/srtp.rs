//! AES-256-CM/HMAC-SHA1-80 for incoming Mac media and outgoing RTCP feedback.

use std::collections::HashMap;

use aes::Aes256;
use aes::cipher::{Block, BlockEncrypt, KeyInit};
use hmac::{Hmac, Mac};
use sha1::Sha1;
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

pub const SUBPROTOCOL: &str = "ard-media-native-v2";
pub const CONFIGURE: u8 = 3;
pub const READY: u8 = 4;
pub const BATCH: u8 = 5;
pub const COMMIT: u8 = 6;
pub const FEEDBACK: u8 = 7;
pub const PICTURE_ACKS: u8 = 8;
const CONFIG_BYTES: usize = 5 + 4 * MASTER_BYTES;
// The largest compound report is 116 bytes (four video sources and SDES).
const MAX_REPORT: usize = 116;
pub const FEEDBACK_CAPACITY: usize = MAX_REPORT + 4 + TAG;

const TAG: usize = 10;
const MASTER_BYTES: usize = 46;
pub(super) const REPLAY: u64 = 128;
const MAX_SOURCES: usize = 64;

// Each entry is a complete, unchanged FEEDBACK command. Only picture
// acknowledgements produced synchronously by one input batch may share a
// WebSocket write. Validate the envelope before advancing any SRTCP index.
pub fn feedback_records(message: &[u8]) -> Option<std::slice::ChunksExact<'_, u8>> {
    const ENTRY: usize = 6 + 16;
    let (bytes, size) = match message.split_first()? {
        (&FEEDBACK, _) => (message, message.len()),
        (&PICTURE_ACKS, bytes) => {
            let (records, remainder) = bytes.as_chunks::<ENTRY>();
            if !(2..=8).contains(&records.len()) || !remainder.is_empty() {
                return None;
            }
            for r in records {
                if r[0] != FEEDBACK
                    || r[1..5] != bytes[1..5]
                    || r[5] != 1
                    || r[6..10] != [0x80, 204, 0, 3]
                    || r[14..18] != [0, 0, 0, 5]
                {
                    return None;
                }
            }
            (bytes, ENTRY)
        }
        _ => return None,
    };
    Some(bytes.chunks_exact(size))
}

#[derive(Default)]
pub struct MediaReceiver {
    active: Option<Epoch>,
    staged: Option<Epoch>,
    greatest_epoch: u64,
    rejected: u32,
}

pub(super) struct Epoch {
    pub id: u64,
    channels: [Receiver; 2],
    feedback: [Feedback; 2],
}

impl Epoch {
    // Derive both directional contexts from borrowed key blocks before
    // handing the generation to the worker. No raw offer bytes are queued.
    pub fn from_keys(id: u64, keys: &crate::hp_control::StreamKeys) -> Self {
        let blocks = [&keys.audio, &keys.video];
        Self {
            id,
            channels: blocks
                .map(|block| Receiver::new(block.last_chunk::<MASTER_BYTES>().unwrap())),
            feedback: blocks
                .map(|block| Feedback::new(block.first_chunk::<MASTER_BYTES>().unwrap())),
        }
    }
}

impl MediaReceiver {
    pub(super) fn stage(&mut self, epoch: Epoch) -> bool {
        if epoch.id <= self.greatest_epoch {
            return false;
        }
        self.greatest_epoch = epoch.id;
        self.staged = Some(epoch);
        true
    }

    pub(super) fn abort(&mut self, id: u64) -> bool {
        if self.staged.as_ref().is_some_and(|epoch| epoch.id == id) {
            self.staged = None;
            return true;
        }
        false
    }

    // Compatibility entry points for the original local relay.

    pub fn configure(&mut self, message: &[u8]) -> Option<u32> {
        let bytes: &[u8; CONFIG_BYTES] = message.try_into().ok()?;
        let epoch = u32::from_be_bytes(bytes[1..5].try_into().ok()?);
        if bytes[0] != CONFIGURE || u64::from(epoch) <= self.greatest_epoch {
            return None;
        }
        let channels = std::array::from_fn(|index| {
            let start = 5 + MASTER_BYTES * index;
            Receiver::new(bytes[start..start + MASTER_BYTES].try_into().unwrap())
        });
        let feedback = std::array::from_fn(|index| {
            let start = 5 + MASTER_BYTES * (2 + index);
            Feedback::new(bytes[start..start + MASTER_BYTES].try_into().unwrap())
        });
        self.stage(Epoch {
            id: u64::from(epoch),
            channels,
            feedback,
        })
        .then_some(epoch)
    }

    pub fn commit(&mut self, message: &[u8]) -> bool {
        let Ok([COMMIT, a, b, c, d]) = <[u8; 5]>::try_from(message) else {
            return false;
        };
        self.activate(u64::from(u32::from_be_bytes([a, b, c, d])))
    }

    pub(super) fn activate(&mut self, epoch: u64) -> bool {
        if self.staged.as_ref().is_none_or(|staged| staged.id != epoch) {
            return false;
        }
        self.active = self.staged.take();
        true
    }

    pub fn open(&mut self, channel: u8, packet: &mut [u8]) -> Option<(u32, usize)> {
        let (id, len) = self.open_datagram(channel, packet)?;
        Some((u32::try_from(id).ok()?, len))
    }

    pub(super) fn open_datagram(&mut self, channel: u8, packet: &mut [u8]) -> Option<(u64, usize)> {
        let index = usize::from(channel);
        let metadata = Metadata::read(packet)?;
        for epoch in [&mut self.staged, &mut self.active].into_iter().flatten() {
            if let Some(receiver) = epoch.channels.get_mut(index)
                && let Some(length) = receiver.open(&metadata, packet)
            {
                return Some((epoch.id, length));
            }
        }
        self.rejected = self.rejected.saturating_add(1);
        None
    }

    // Native control packets share the same ordered socket as COMMIT.
    // Do not allow queued feedback to cross a re-offer boundary.
    pub fn feedback(
        &mut self,
        message: &[u8],
        out: &mut [u8; FEEDBACK_CAPACITY],
    ) -> Option<(usize, usize)> {
        let (&[FEEDBACK, a, b, c, d, channel], plain) = message.split_first_chunk::<6>()? else {
            return None;
        };
        let id = u64::from(u32::from_be_bytes([a, b, c, d]));
        let index = usize::from(channel);
        self.seal(id, index, plain, out).map(|len| (index, len))
    }

    pub(super) fn seal(
        &mut self,
        id: u64,
        channel: usize,
        plain: &[u8],
        out: &mut [u8; FEEDBACK_CAPACITY],
    ) -> Option<usize> {
        let epoch = self.active.as_mut()?;
        if epoch.id != id {
            return None;
        }
        epoch.feedback.get_mut(channel)?.seal(plain, out)
    }

    pub fn rejected(&self) -> u32 {
        self.rejected
    }
}

struct Feedback {
    keys: Direction,
    index: u32,
}

impl Feedback {
    fn new(master: &[u8; MASTER_BYTES]) -> Self {
        let cipher = Aes256::new_from_slice(&master[..32]).unwrap();
        Self {
            keys: Direction::new(&cipher, master[32..].try_into().unwrap(), 3),
            index: 0,
        }
    }

    // Each channel uses the same on-wire format and initial index as the
    // WebCrypto path. Allocate neither a task nor a heap buffer per picture.
    fn seal(&mut self, plain: &[u8], out: &mut [u8; FEEDBACK_CAPACITY]) -> Option<usize> {
        let n = plain.len();
        if !(8..=MAX_REPORT).contains(&n)
            || !n.is_multiple_of(4)
            || plain[0] >> 6 != 2
            || !(192..=223).contains(&plain[1])
            || self.index >= 0x7fff_ffff
        {
            return None;
        }
        let ssrc = u32::from_be_bytes(plain[4..8].try_into().ok()?);
        self.index += 1;
        out[..n].copy_from_slice(plain);
        self.keys.apply(ssrc, u64::from(self.index), &mut out[8..n]);
        out[n..n + 4].copy_from_slice(&(self.index | 0x8000_0000).to_be_bytes());
        let mut mac = self.keys.auth.clone();
        mac.update(&out[..n + 4]);
        out[n + 4..n + 4 + TAG].copy_from_slice(&mac.finalize().into_bytes()[..TAG]);
        Some(n + 4 + TAG)
    }
}

struct Receiver {
    rtp: Direction,
    rtcp: Direction,
    rtp_replay: HashMap<u32, ReplayWindow>,
    rtcp_replay: HashMap<u32, ReplayWindow>,
}

impl Receiver {
    fn new(master: &[u8; MASTER_BYTES]) -> Self {
        let cipher = Aes256::new_from_slice(&master[..32]).unwrap();
        let salt: &[u8; 14] = master[32..].try_into().unwrap();
        Self {
            rtp: Direction::new(&cipher, salt, 0),
            rtcp: Direction::new(&cipher, salt, 3),
            rtp_replay: HashMap::with_capacity(8),
            rtcp_replay: HashMap::with_capacity(8),
        }
    }

    fn open(&mut self, meta: &Metadata, data: &mut [u8]) -> Option<usize> {
        let (keys, window, index, start, end, encrypted, roll) = match *meta {
            Metadata::Rtp { ssrc, seq, offset } => {
                let roll = self
                    .rtp_replay
                    .get(&ssrc)
                    .map_or(Some(0), |window| window.estimate_rollover(seq))?;
                let index = (u64::from(roll) << 16) | u64::from(seq);
                (
                    &self.rtp,
                    &mut self.rtp_replay,
                    index,
                    offset,
                    data.len() - TAG,
                    true,
                    Some(roll.to_be_bytes()),
                )
            }
            Metadata::Rtcp {
                index, encrypted, ..
            } => (
                &self.rtcp,
                &mut self.rtcp_replay,
                u64::from(index),
                8,
                data.len() - TAG - 4,
                encrypted,
                None,
            ),
        };
        let ssrc = meta.ssrc();
        let packet_end = data.len() - TAG;
        if !keys.verify(
            &data[..packet_end],
            roll.as_ref().map_or(&[], |bytes| &bytes[..]),
            &data[packet_end..],
        ) {
            return None;
        }
        if window.len() == MAX_SOURCES && !window.contains_key(&ssrc) {
            return None;
        }
        if !window.entry(ssrc).or_default().observe(index) {
            return None;
        }
        if encrypted {
            keys.apply(ssrc, index, &mut data[start..end]);
        }
        Some(end)
    }
}

struct Direction {
    cipher: Aes256,
    auth: Hmac<Sha1>,
    salt: Zeroizing<[u8; 14]>,
}

impl Direction {
    fn new(master: &Aes256, salt: &[u8; 14], label: u8) -> Self {
        let cipher_key = Zeroizing::new(derive::<32>(master, salt, label));
        let auth_key = Zeroizing::new(derive::<20>(master, salt, label + 1));
        Self {
            cipher: Aes256::new((&*cipher_key).into()),
            auth: <Hmac<Sha1> as Mac>::new_from_slice(&*auth_key).unwrap(),
            salt: Zeroizing::new(derive(master, salt, label + 2)),
        }
    }

    fn verify(&self, body: &[u8], extra: &[u8], tag: &[u8]) -> bool {
        let mut auth = self.auth.clone();
        auth.update(body);
        auth.update(extra);
        bool::from(auth.finalize().into_bytes()[..TAG].ct_eq(tag))
    }

    fn apply(&self, ssrc: u32, index: u64, body: &mut [u8]) {
        let mut counter = [0; 16];
        counter[4..8].copy_from_slice(&ssrc.to_be_bytes());
        counter[8..14].copy_from_slice(&index.to_be_bytes()[2..]);
        for (counter, salt) in counter.iter_mut().zip(self.salt.iter()) {
            *counter ^= *salt;
        }
        xor_ctr(&self.cipher, counter, body);
    }
}

fn derive<const N: usize>(cipher: &Aes256, salt: &[u8; 14], label: u8) -> [u8; N] {
    let mut out = [0; N];
    let mut counter = [0; 16];
    counter[..14].copy_from_slice(salt);
    counter[7] ^= label;
    xor_ctr(cipher, counter, &mut out);
    out
}

fn xor_ctr(cipher: &Aes256, counter: [u8; 16], body: &mut [u8]) {
    const GROUP: usize = 8;
    let mut blocks = [Block::<Aes256>::default(); GROUP];
    for (group, bytes) in body.chunks_mut(16 * GROUP).enumerate() {
        let count = bytes.len().div_ceil(16);
        for (i, block) in blocks[..count].iter_mut().enumerate() {
            block.copy_from_slice(&counter);
            block[14..].copy_from_slice(&((group * GROUP + i) as u16).to_be_bytes());
        }
        cipher.encrypt_blocks(&mut blocks[..count]);
        for (chunk, stream) in bytes.chunks_mut(16).zip(&blocks[..count]) {
            for (byte, data) in chunk.iter_mut().zip(stream) {
                *byte ^= data;
            }
        }
    }
}

enum Metadata {
    Rtp {
        ssrc: u32,
        seq: u16,
        offset: usize,
    },
    Rtcp {
        ssrc: u32,
        index: u32,
        encrypted: bool,
    },
}

impl Metadata {
    fn ssrc(&self) -> u32 {
        match *self {
            Self::Rtp { ssrc, .. } | Self::Rtcp { ssrc, .. } => ssrc,
        }
    }

    fn read(packet: &[u8]) -> Option<Self> {
        if packet.len() < 8 + 4 + TAG || packet[0] >> 6 != 2 {
            return None;
        }
        if (192..=223).contains(&packet[1]) {
            let control = packet.len() - 4 - TAG;
            let word = u32::from_be_bytes(packet[control..control + 4].try_into().ok()?);
            let ssrc = u32::from_be_bytes(packet[4..8].try_into().ok()?);
            return Some(Self::Rtcp {
                ssrc,
                index: word & 0x7fff_ffff,
                encrypted: word >> 31 != 0,
            });
        }
        let end = packet.len() - TAG;
        let base = 12 + 4 * usize::from(packet[0] & 15);
        let mut offset = base;
        if packet[0] & 0x10 != 0 {
            if base + 4 > end {
                return None;
            }
            let words = u16::from_be_bytes(packet[base + 2..base + 4].try_into().ok()?);
            offset += 4 + 4 * usize::from(words);
        }
        if offset > end {
            return None;
        }
        let seq = u16::from_be_bytes(packet[2..4].try_into().ok()?);
        let ssrc = u32::from_be_bytes(packet[8..12].try_into().ok()?);
        Some(Self::Rtp { ssrc, seq, offset })
    }
}

#[derive(Default)]
struct ReplayWindow {
    highest: u64,
    history: u128,
}

impl ReplayWindow {
    fn estimate_rollover(&self, seq: u16) -> Option<u32> {
        let roll = (self.highest >> 16) as u32;
        let last = (self.highest & 0xffff) as u16;
        if last < 0x8000 && seq.saturating_sub(last) > 0x8000 {
            Some(roll.saturating_sub(1))
        } else if last >= 0x8000 && last.saturating_sub(seq) > 0x8000 {
            roll.checked_add(1)
        } else {
            Some(roll)
        }
    }

    fn observe(&mut self, index: u64) -> bool {
        if index > self.highest {
            let distance = index - self.highest;
            self.history = if distance < REPLAY {
                self.history << distance | 1
            } else {
                1
            };
            self.highest = index;
            return true;
        }
        let distance = self.highest - index;
        if distance >= REPLAY || self.history & (1_u128 << distance) != 0 {
            return false;
        }
        self.history |= 1_u128 << distance;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(value: &str) -> Vec<u8> {
        value
            .as_bytes()
            .as_chunks::<2>()
            .0
            .iter()
            .map(|digits| u8::from_str_radix(std::str::from_utf8(digits).unwrap(), 16).unwrap())
            .collect()
    }

    const RTP_ROLLOVER: [&str; 4] = [
        "90e0fffe00000064deadbeefabcd0001010203043fd3b541d6ab650813c7ab8b34519f6449",
        "90e0000000000064deadbeefabcd0001010203045b782407527fad7e5142dfec651815ef10",
        "90e0ffff00000064deadbeefabcd0001010203048f6bbd8d2da7e41dae2041ac58bc25c5e6",
        "90e0000100000064deadbeefabcd0001010203042e7a6ce742582c13392f90967858699c53",
    ];

    fn master() -> [u8; MASTER_BYTES] {
        std::array::from_fn(|i| {
            if i < 32 {
                i as u8 + 1
            } else {
                255 - (i as u8 - 32)
            }
        })
    }

    #[test]
    fn rfc6188_key_derivation() {
        let key = hex("f0f04914b513f2763a1b1fa130f10e2998f6f6e43e4309d1e622a0e332b9f1b6");
        let cipher = Aes256::new_from_slice(&key).unwrap();
        let salt = hex("3b04803de51ee7c96423ab5b78d2").try_into().unwrap();
        assert_eq!(
            derive::<32>(&cipher, &salt, 0).as_slice(),
            hex("5ba1064e30ec51613cad926c5a28ef731ec7fb397f70a960653caf06554cd8c4")
        );
        assert_eq!(
            derive::<20>(&cipher, &salt, 1).as_slice(),
            hex("fd9c32d39ed5fbb5a9dc96b30818454d1313dc05")
        );
        assert_eq!(
            derive::<14>(&cipher, &salt, 2).as_slice(),
            hex("fa31791685ca444a9e07c6c64e93")
        );
    }

    #[test]
    fn webcrypto_rtp_and_rtcp_interoperate_and_reject_replays() {
        let mut receiver = Receiver::new(&master());
        for encoded in RTP_ROLLOVER {
            let mut body = hex(encoded);
            let metadata = Metadata::read(&body).unwrap();
            let mut altered = body.clone();
            altered[25] ^= 1;
            assert_eq!(receiver.open(&metadata, &mut altered), None);
            assert_eq!(receiver.open(&metadata, &mut body), Some(27));
            assert_eq!(&body[20..27], &[12, 34, 56, 78, 90, 3, 5]);
            assert_eq!(receiver.open(&metadata, &mut hex(encoded)), None);
        }

        let encoded = "80c80003deadbeef83e1a77221568c0080000001cace40b95ad36527d55b";
        let mut body = hex(encoded);
        let metadata = Metadata::read(&body).unwrap();
        assert_eq!(receiver.open(&metadata, &mut body), Some(16));
        assert_eq!(&body[8..16], &[2, 4, 6, 8, 10, 12, 14, 16]);
        assert_eq!(receiver.open(&metadata, &mut hex(encoded)), None);
    }

    #[test]
    fn picture_reports_preserve_datagrams_and_cipher_indices() {
        fn active() -> MediaReceiver {
            let mut state = MediaReceiver::default();
            let mut config = [0; CONFIG_BYTES];
            config[..5].copy_from_slice(&[CONFIGURE, 0, 0, 0, 1]);
            config[143..].copy_from_slice(&master());
            assert_eq!(state.configure(&config), Some(1));
            assert!(state.commit(&[COMMIT, 0, 0, 0, 1]));
            state
        }
        let mut single = active();
        let mut grouped = active();
        let mut packet = vec![PICTURE_ACKS];
        let mut expected = Vec::new();
        for don in [65534u32, 65535, 0, 1, 2, 3, 4, 5] {
            let mut report = vec![FEEDBACK, 0, 0, 0, 1, 1];
            report.extend(hex("80cc00030000005b00000005"));
            report.extend(don.to_be_bytes());
            let mut out = [0; FEEDBACK_CAPACITY];
            let (channel, n) = single.feedback(&report, &mut out).unwrap();
            assert_eq!(channel, 1);
            expected.push(out[..n].to_vec());
            packet.extend(report);
        }
        let records = feedback_records(&packet).unwrap();
        assert_eq!(records.len(), expected.len());
        for (report, datagram) in records.zip(expected) {
            let mut out = [0; FEEDBACK_CAPACITY];
            let (channel, n) = grouped.feedback(report, &mut out).unwrap();
            assert_eq!(channel, 1);
            assert_eq!(&out[..n], datagram);
        }
    }

    #[test]
    fn malformed_or_mixed_picture_reports_do_not_reach_the_cipher() {
        let entry = hex("07000000010180cc00030000005b0000000500000001");
        assert_eq!(feedback_records(&entry).unwrap().next(), Some(&entry[..]));
        let mut batch = vec![PICTURE_ACKS];
        for i in 1..=9 {
            batch.extend(&entry);
            assert_eq!(feedback_records(&batch).is_some(), (2..=8).contains(&i));
        }
        batch.truncate(45);
        for offset in [0, 4, 5, 6, 7, 9, 17] {
            let mut bad = batch.clone();
            bad[23 + offset] ^= 1;
            assert!(feedback_records(&bad).is_none());
        }
        assert!(feedback_records(&batch[..44]).is_none());
        assert!(feedback_records(&[]).is_none());
        assert!(feedback_records(&[PICTURE_ACKS]).is_none());
    }

    #[test]
    fn feedback_matches_webcrypto_and_respects_channel_epoch_and_exhaustion() {
        let mut state = MediaReceiver::default();
        let mut config = [0; CONFIG_BYTES];
        config[..5].copy_from_slice(&[CONFIGURE, 0, 0, 0, 1]);
        for chunk in config[97..].as_chunks_mut::<MASTER_BYTES>().0 {
            chunk.copy_from_slice(&master());
        }
        assert_eq!(state.configure(&config[..97]), None);
        assert_eq!(state.configure(&config), Some(1));
        let mut msg = vec![FEEDBACK, 0, 0, 0, 1, 1];
        msg.extend(hex("80c80003deadbeef020406080a0c0e10"));
        let mut output = [0; FEEDBACK_CAPACITY];
        assert!(state.feedback(&msg, &mut output).is_none());
        assert!(state.commit(&[COMMIT, 0, 0, 0, 1]));
        assert!(state.feedback(&msg[..7], &mut output).is_none());
        let expected = hex("80c80003deadbeef83e1a77221568c0080000001cace40b95ad36527d55b");
        for channel in [1, 0] {
            msg[5] = channel;
            assert_eq!(
                state.feedback(&msg, &mut output),
                Some((usize::from(channel), expected.len()))
            );
            assert_eq!(&output[..expected.len()], expected);
        }
        msg[5] = 2;
        assert!(state.feedback(&msg, &mut output).is_none());
        msg[5] = 1;
        msg.resize(6 + MAX_REPORT + 4, 0);
        assert!(state.feedback(&msg, &mut output).is_none());
        msg.truncate(6 + MAX_REPORT);
        assert_eq!(
            state.feedback(&msg, &mut output),
            Some((1, FEEDBACK_CAPACITY))
        );
        assert_eq!(&output[MAX_REPORT..MAX_REPORT + 4], &[128, 0, 0, 2]);
        state.active.as_mut().unwrap().feedback[1].index = 0x7fff_ffff;
        assert!(state.feedback(&msg, &mut output).is_none());
        config[4] = 2;
        config[97..].fill(9);
        assert_eq!(state.configure(&config), Some(2));
        assert!(state.commit(&[COMMIT, 0, 0, 0, 2]));
        assert!(state.feedback(&msg, &mut output).is_none());
        msg[4] = 2;
        assert!(state.feedback(&msg, &mut output).is_some());
        assert_eq!(&output[MAX_REPORT..MAX_REPORT + 4], &[128, 0, 0, 1]);
    }

    #[test]
    fn staging_never_replaces_the_current_keys_until_commit() {
        let mut state = MediaReceiver::default();
        let mut first = [0; CONFIG_BYTES];
        first[0] = CONFIGURE;
        first[4] = 1;
        first[5..51].copy_from_slice(&master());
        let mut second = [4; CONFIG_BYTES];
        second[..5].copy_from_slice(&[CONFIGURE, 0, 0, 0, 2]);
        assert_eq!(state.configure(&first), Some(1));
        assert!(state.commit(&[COMMIT, 0, 0, 0, 1]));
        assert_eq!(state.configure(&second), Some(2));
        assert_eq!(state.open(0, &mut hex(RTP_ROLLOVER[0])), Some((1, 27)));
        assert_eq!(state.configure(&first), None);
        assert!(!state.commit(&[COMMIT, 0, 0, 0, 3]));
        assert!(state.commit(&[COMMIT, 0, 0, 0, 2]));
        assert_eq!(state.open(0, &mut hex(RTP_ROLLOVER[1])), None);
    }

    #[test]
    #[ignore = "opt-in release-mode throughput measurement"]
    fn synthetic_media_ingress_throughput() {
        const COUNT: u16 = 32_000;
        const PAYLOAD: usize = 1_400;
        let seal = Receiver::new(&master());
        let ssrc = 5_391_u32;
        let mut packets = Vec::with_capacity(COUNT as usize);
        for seq in 0..COUNT {
            let mut packet = [42; 12 + PAYLOAD + TAG];
            packet[..2].copy_from_slice(&[0x80, 96]);
            packet[2..4].copy_from_slice(&seq.to_be_bytes());
            packet[8..12].copy_from_slice(&ssrc.to_be_bytes());
            let end = 12 + PAYLOAD;
            seal.rtp.apply(ssrc, u64::from(seq), &mut packet[12..end]);
            let mut auth = seal.rtp.auth.clone();
            auth.update(&packet[..end]);
            auth.update(&[0_u8; 4]);
            packet[end..].copy_from_slice(&auth.finalize().into_bytes()[..TAG]);
            packets.push(packet);
        }
        let mut receiver = Receiver::new(&master());
        let start = std::time::Instant::now();
        for packet in &mut packets {
            let meta = Metadata::read(packet).unwrap();
            assert_eq!(receiver.open(&meta, packet), Some(PAYLOAD + 12));
        }
        let rate = f64::from(COUNT) / start.elapsed().as_secs_f64();
        println!(
            "SRTP verify/decrypt of {COUNT} synthetic datagrams: {rate:.0} packets/s, {:.0} Mbit/s payload",
            rate * PAYLOAD as f64 * 8.0 / 1_000_000.0
        );
    }
}
