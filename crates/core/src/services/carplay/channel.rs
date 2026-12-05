//! The receiver's encrypted channels, once pair-verify is done (the control
//! channel, and the session's event channel): each frame is its length (two
//! bytes, little-endian, at most 0x4000, as LIVI has it), which is also its
//! associated data, then that much data sealed with ChaCha20-Poly1305, and
//! the tag. Each direction numbers its frames from 0, for their nonces.

use std::io::{self, Read};

use super::crypto::{counter_nonce, open, seal, TAG};

/// A frame's data, at most.
pub const MAX_FRAME: usize = 0x4000;

/// Seals what the car sends.
pub struct Sealer {
    key: [u8; 32],
    counter: u64,
}

impl Sealer {
    pub fn new(key: [u8; 32]) -> Self {
        Self { key, counter: 0 }
    }

    /// `plain` in frames.
    pub fn seal(&mut self, plain: &[u8]) -> Result<Vec<u8>, String> {
        let mut frames = Vec::new();
        for piece in plain.chunks(MAX_FRAME) {
            let length = (piece.len() as u16).to_le_bytes();
            let sealed = seal(&self.key, &counter_nonce(self.counter), &length, piece)?;
            self.counter += 1;
            frames.extend_from_slice(&length);
            frames.extend_from_slice(&sealed);
        }
        Ok(frames)
    }
}

/// The plain text of the frames `inner` gives.
pub struct Opener<R> {
    inner: R,
    /// The keys it may be sealed with.
    keys: Vec<[u8; 32]>,
    /// The one that opened the first frame, by its place in `keys`.
    chosen: Option<usize>,
    counter: u64,
    plain: Vec<u8>,
    at: usize,
}

impl<R: Read> Opener<R> {
    pub fn new(inner: R, key: [u8; 32]) -> Self {
        Self::either(inner, &[key])
    }

    /// Sealed with one of `keys`: the one that opens the first frame.
    pub fn either(inner: R, keys: &[[u8; 32]]) -> Self {
        Self {
            inner,
            keys: keys.to_vec(),
            chosen: None,
            counter: 0,
            plain: Vec::new(),
            at: 0,
        }
    }

    /// The key's place in `either`'s list, once a frame opened.
    pub fn chosen(&self) -> Option<usize> {
        self.chosen
    }

    /// The next frame's plain text, or None if it does not open.
    fn open_frame(&mut self, length: &[u8; 2], sealed: &[u8]) -> Option<Vec<u8>> {
        let nonce = counter_nonce(self.counter);
        let tried = match self.chosen {
            Some(chosen) => chosen..chosen + 1,
            None => 0..self.keys.len(),
        };
        for at in tried {
            if let Ok(plain) = open(&self.keys[at], &nonce, length, sealed) {
                self.chosen = Some(at);
                return Some(plain);
            }
        }
        None
    }
}

impl<R: Read> Read for Opener<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        while self.at == self.plain.len() {
            let mut length = [0u8; 2];
            // Closed between frames: the end.
            if self.inner.read(&mut length[..1])? == 0 {
                return Ok(0);
            }
            self.inner.read_exact(&mut length[1..])?;
            let size = usize::from(u16::from_le_bytes(length));
            if size > MAX_FRAME {
                let what = format!("an encrypted frame of {size} bytes");
                return Err(io::Error::new(io::ErrorKind::InvalidData, what));
            }
            let mut sealed = vec![0u8; size + TAG];
            self.inner.read_exact(&mut sealed)?;
            let Some(plain) = self.open_frame(&length, &sealed) else {
                let what = format!("encrypted frame {}: does not authenticate", self.counter);
                return Err(io::Error::new(io::ErrorKind::InvalidData, what));
            };
            self.plain = plain;
            self.counter += 1;
            self.at = 0;
        }
        let count = buffer.len().min(self.plain.len() - self.at);
        buffer[..count].copy_from_slice(&self.plain[self.at..self.at + count]);
        self.at += count;
        Ok(count)
    }
}
