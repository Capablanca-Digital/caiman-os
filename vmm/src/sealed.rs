//! What two monitors say to each other when they speak straight across
//! the network, with nobody in between to keep it private for them.
//!
//! A machine's memory holds whatever the machine knows. Between two
//! nodes it used to travel inside the members' TLS, carried by the two
//! APIs; that way every byte is copied four times and passes through two
//! other programs. Here the monitors talk to each other over TCP, and
//! what they say is sealed with a key made for this one move: the node
//! that has the machine makes it up, and hands it to both monitors over
//! channels that are already private (the members' TLS to the other
//! node, a local socket only root can write to on each).
//!
//! On the wire: one record after another, each a length (four bytes) and
//! that many bytes sealed with AES-256-GCM. The nonce is a number that
//! says which way the record goes and how many went before it that way,
//! so a record taken out, put in twice or turned round does not open.
//! Knowing the key is what says who is at the other end.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::os::unix::net::UnixStream;
use std::time::Duration;

use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};

/// How much is sealed at once, at most.
const RECORD: usize = 256 << 10;
const TAG: usize = 16;

/// A key for one move: 32 bytes, said as 64 hexadecimal digits.
pub type Key = [u8; 32];

pub fn key_from(hex: &str) -> Option<Key> {
    let hex = hex.trim().as_bytes();
    if hex.len() != 64 {
        return None;
    }
    let mut key = [0u8; 32];
    for (byte, pair) in key.iter_mut().zip(hex.chunks_exact(2)) {
        *byte = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    Some(key)
}

fn key_of(key: &Key) -> LessSafeKey {
    LessSafeKey::new(UnboundKey::new(&AES_256_GCM, key).expect("a key of the length the cipher takes"))
}

fn nonce(way: u32, count: u64) -> Nonce {
    let mut bytes = [0u8; 12];
    bytes[..4].copy_from_slice(&way.to_le_bytes());
    bytes[4..].copy_from_slice(&count.to_le_bytes());
    Nonce::assume_unique_for_key(bytes)
}

/// The writing end: what is written is gathered and sealed, a record at
/// a time, and goes out when a record is full or on `flush`.
pub struct Sealed<W: Write> {
    inner: W,
    key: LessSafeKey,
    way: u32,
    count: u64,
    /// Four bytes kept for the length, then what waits to be sealed.
    buf: Vec<u8>,
}

impl<W: Write> Sealed<W> {
    pub fn new(inner: W, key: &Key, way: u32) -> Self {
        let mut buf = Vec::with_capacity(4 + RECORD + TAG);
        buf.extend_from_slice(&[0u8; 4]);
        Self { inner, key: key_of(key), way, count: 0, buf }
    }

    fn seal(&mut self) -> std::io::Result<()> {
        if self.buf.len() == 4 {
            return Ok(());
        }
        let len = (self.buf.len() - 4 + TAG) as u32;
        self.buf[..4].copy_from_slice(&len.to_le_bytes());
        let tag = self
            .key
            .seal_in_place_separate_tag(nonce(self.way, self.count), Aad::empty(), &mut self.buf[4..])
            .map_err(|_| std::io::Error::other("sealing what is sent"))?;
        self.count += 1;
        self.buf.extend_from_slice(tag.as_ref());
        let sent = self.inner.write_all(&self.buf);
        self.buf.truncate(4);
        sent
    }
}

impl<W: Write> Write for Sealed<W> {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        let room = 4 + RECORD - self.buf.len();
        let take = data.len().min(room);
        self.buf.extend_from_slice(&data[..take]);
        if self.buf.len() == 4 + RECORD {
            self.seal()?;
        }
        Ok(take)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.seal()?;
        self.inner.flush()
    }
}

/// The reading end: records are opened as they come, and one that does
/// not open ends the conversation.
pub struct Opened<R: Read> {
    inner: R,
    key: LessSafeKey,
    way: u32,
    count: u64,
    buf: Vec<u8>,
    at: usize,
    end: usize,
}

impl<R: Read> Opened<R> {
    pub fn new(inner: R, key: &Key, way: u32) -> Self {
        Self { inner, key: key_of(key), way, count: 0, buf: Vec::new(), at: 0, end: 0 }
    }
}

impl<R: Read> Read for Opened<R> {
    fn read(&mut self, into: &mut [u8]) -> std::io::Result<usize> {
        if self.at == self.end {
            let mut len = [0u8; 4];
            // The end of what was sent, between two records, is an end.
            match self.inner.read(&mut len)? {
                0 => return Ok(0),
                got => self.inner.read_exact(&mut len[got..])?,
            }
            let len = u32::from_le_bytes(len) as usize;
            if !(TAG < len && len <= RECORD + TAG) {
                return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "what arrived is not sealed as agreed"));
            }
            self.buf.resize(len, 0);
            self.inner.read_exact(&mut self.buf)?;
            let opened = self
                .key
                .open_in_place(nonce(self.way, self.count), Aad::empty(), &mut self.buf)
                .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "what arrived was not sealed with the key of this move"))?
                .len();
            self.count += 1;
            (self.at, self.end) = (0, opened);
        }
        let take = into.len().min(self.end - self.at);
        into[..take].copy_from_slice(&self.buf[self.at..self.at + take]);
        self.at += take;
        Ok(take)
    }
}

/// The socket under a conversation between two monitors, of either kind.
pub enum Wire {
    Unix(UnixStream),
    Tcp(TcpStream),
}

impl Wire {
    pub fn try_clone(&self) -> std::io::Result<Wire> {
        Ok(match self {
            Wire::Unix(s) => Wire::Unix(s.try_clone()?),
            Wire::Tcp(s) => Wire::Tcp(s.try_clone()?),
        })
    }

    pub fn set_read_timeout(&self, within: Option<Duration>) -> std::io::Result<()> {
        match self {
            Wire::Unix(s) => s.set_read_timeout(within),
            Wire::Tcp(s) => s.set_read_timeout(within),
        }
    }

    /// End it for both sides: whoever is reading or writing finds out.
    pub fn cut(&self) {
        let _ = match self {
            Wire::Unix(s) => s.shutdown(std::net::Shutdown::Both),
            Wire::Tcp(s) => s.shutdown(std::net::Shutdown::Both),
        };
    }

    pub fn is_direct(&self) -> bool {
        matches!(self, Wire::Tcp(_))
    }
}

impl Read for Wire {
    fn read(&mut self, into: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Wire::Unix(s) => s.read(into),
            Wire::Tcp(s) => s.read(into),
        }
    }
}

impl Write for Wire {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        match self {
            Wire::Unix(s) => s.write(data),
            Wire::Tcp(s) => s.write(data),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Wire::Unix(s) => s.flush(),
            Wire::Tcp(s) => s.flush(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: Key = [7u8; 32];

    fn sealed(what: &[&[u8]]) -> Vec<u8> {
        let mut out = Sealed::new(Vec::new(), &KEY, 0);
        for part in what {
            out.write_all(part).unwrap();
            out.flush().unwrap();
        }
        out.inner
    }

    #[test]
    fn what_is_sealed_opens_the_same_and_does_not_show() {
        let big = vec![0x5au8; 3 * RECORD + 123];
        let wire = sealed(&[b"hello", &big, b"bye"]);
        assert!(!wire.windows(5).any(|w| w == b"hello"));
        let mut back = Vec::new();
        Opened::new(&wire[..], &KEY, 0).read_to_end(&mut back).unwrap();
        assert_eq!(back.len(), 5 + big.len() + 3);
        assert_eq!((&back[..5], &back[back.len() - 3..]), (&b"hello"[..], &b"bye"[..]));
        assert!(back[5..back.len() - 3].iter().all(|b| *b == 0x5a));
    }

    #[test]
    fn another_key_a_changed_byte_a_missing_record_or_the_other_way_do_not_open() {
        let wire = sealed(&[b"one", b"two"]);
        let opens = |wire: &[u8], key: &Key, way: u32| Opened::new(wire, key, way).read_to_end(&mut Vec::new()).is_ok();
        assert!(opens(&wire, &KEY, 0));
        assert!(!opens(&wire, &[8u8; 32], 0));
        assert!(!opens(&wire, &KEY, 1));
        let mut changed = wire.clone();
        changed[6] ^= 1;
        assert!(!opens(&changed, &KEY, 0));
        // The second record alone: it is not the first of its way.
        let first = 4 + u32::from_le_bytes(wire[..4].try_into().unwrap()) as usize;
        assert!(!opens(&wire[first..], &KEY, 0));
        // A length nobody would send.
        assert!(!opens(&[0xff, 0xff, 0xff, 0x7f, 1, 2, 3], &KEY, 0));
    }

    #[test]
    fn a_key_is_sixty_four_hexadecimal_digits() {
        assert_eq!(key_from(&"07".repeat(32)), Some(KEY));
        assert_eq!(key_from("07"), None);
        assert_eq!(key_from(&"zz".repeat(32)), None);
    }
}
