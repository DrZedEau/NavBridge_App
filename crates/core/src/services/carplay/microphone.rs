//! The car's microphone, for the iPhone: Siri's and a call's input.
//!
//! An input stream's SETUP (type 100, speechRecognition or telephony) gives
//! the iPhone's own data port. While the stream lasts, the car captures its
//! microphone on core.toml's [audio] capture device, codes it as SETUP's
//! audioFormat says (Opus, mono, at the bit's rate, in 20 ms packets; or PCM,
//! big-endian), and sends it there as LIVI does: RTP, its header carrying the
//! stream's type as payload type, the packet's number and its first sample's,
//! then the payload sealed with ChaCha20-Poly1305 under the stream's input
//! key, the header's last eight bytes as associated data, then the nonce,
//! little-endian. Numbers, samples and nonces count from 0.

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use alsa::pcm::PCM;
use alsa::Direction;
use ffmpeg_next as ffmpeg;
use tracing::{info, warn};

use super::audio::{
    format, Coding, Format, OPUS_16K_MONO, OPUS_24K_MONO, OPUS_48K_MONO, RTP_HEADER,
};
use super::crypto::{counter_nonce, seal};
use super::session::AudioStream;
use crate::services::audio::{open_buffered_pcm, AudioFormat};

/// A packet's sound, as LIVI sends it.
const PACKET: Duration = Duration::from_millis(20);
/// Opus's bit rate for speech: LIVI's, for 24 kHz and less, and above.
const SPEECH_BITRATE: usize = 48_000;
const WIDEBAND_BITRATE: usize = 96_000;
/// ALSA's buffer for the microphone.
const ALSA_BUFFER: Duration = Duration::from_millis(200);
/// How long a read waits for sound before `on` is looked at again.
const WAIT_MS: u32 = 50;
/// Wait before opening the microphone again after it failed.
const RETRY: Duration = Duration::from_secs(2);
const RETRY_STEP: Duration = Duration::from_millis(100);

/// The format the car's microphone goes in, from SETUP's audioFormat bit:
/// Opus, mono, at the bit's rate; or PCM as the iPhone's own sound reads it.
pub fn microphone_format(bits: i128) -> Option<Format> {
    let opus = |rate| Format {
        coding: Coding::Opus,
        rate,
        channels: 1,
    };
    match bits {
        OPUS_16K_MONO => Some(opus(16000)),
        OPUS_24K_MONO => Some(opus(24000)),
        OPUS_48K_MONO => Some(opus(48000)),
        _ => format(bits).filter(|format| format.coding == Coding::Pcm),
    }
}

/// A packet of the car's: RTP's header, of payload type `kind`, `payload`
/// sealed with `key` under the nonce `nonce`, its tag, then the nonce.
pub fn seal_packet(
    key: &[u8; 32],
    kind: u8,
    sequence: u16,
    sample: u32,
    nonce: u64,
    payload: &[u8],
) -> Result<Vec<u8>, String> {
    let mut packet = Vec::with_capacity(RTP_HEADER + payload.len() + 16 + 8);
    packet.extend([0x80, kind & 0x7F]);
    packet.extend(sequence.to_be_bytes());
    packet.extend(sample.to_be_bytes());
    // No source of its own.
    packet.extend([0; 4]);
    let sealed = seal(key, &counter_nonce(nonce), &packet[4..RTP_HEADER], payload)?;
    packet.extend(sealed);
    packet.extend(nonce.to_le_bytes());
    Ok(packet)
}

/// FFmpeg's Opus encoder (libopus), for 16-bit mono samples.
pub struct OpusEncoder {
    encoder: ffmpeg::encoder::Audio,
    frame: ffmpeg::frame::Audio,
    packet: ffmpeg::Packet,
    /// The next frame's first sample.
    pts: i64,
}

impl OpusEncoder {
    /// At `rate`, in packets of [`PACKET`], for speech.
    pub fn new(rate: u32) -> Result<Self, String> {
        ffmpeg::init().map_err(|e| format!("initialize FFmpeg: {e}"))?;
        let codec =
            ffmpeg::encoder::find_by_name("libopus").ok_or("FFmpeg has no libopus encoder")?;
        let mut encoder = ffmpeg::codec::context::Context::new_with_codec(codec)
            .encoder()
            .audio()
            .map_err(|e| format!("the Opus encoder: {e}"))?;
        encoder.set_rate(rate as i32);
        encoder.set_channel_layout(ffmpeg::ChannelLayout::MONO);
        encoder.set_format(ffmpeg::format::Sample::I16(
            ffmpeg::format::sample::Type::Packed,
        ));
        encoder.set_bit_rate(if rate <= 24000 {
            SPEECH_BITRATE
        } else {
            WIDEBAND_BITRATE
        });
        encoder.set_time_base((1, rate as i32));
        let mut options = ffmpeg::Dictionary::new();
        options.set("application", "voip");
        options.set("frame_duration", &PACKET.as_millis().to_string());
        let encoder = encoder
            .open_as_with(codec, options)
            .map_err(|e| format!("open the Opus encoder: {e}"))?;
        let samples = encoder.frame_size() as usize;
        if samples == 0 {
            return Err("the Opus encoder takes no frame size".into());
        }
        let mut frame = ffmpeg::frame::Audio::new(
            ffmpeg::format::Sample::I16(ffmpeg::format::sample::Type::Packed),
            samples,
            ffmpeg::ChannelLayout::MONO,
        );
        frame.set_rate(rate);
        Ok(Self {
            encoder,
            frame,
            packet: ffmpeg::Packet::empty(),
            pts: 0,
        })
    }

    /// How many samples a packet holds.
    pub fn samples(&self) -> usize {
        self.frame.samples()
    }

    /// The Opus packets of `samples`, exactly [`Self::samples`] of them.
    pub fn encode(&mut self, samples: &[i16]) -> Result<Vec<Vec<u8>>, String> {
        let plane = self.frame.plane_mut::<i16>(0);
        if samples.len() != plane.len() {
            return Err(format!("{} samples, not {}", samples.len(), plane.len()));
        }
        plane.copy_from_slice(samples);
        self.frame.set_pts(Some(self.pts));
        self.pts += samples.len() as i64;
        self.encoder
            .send_frame(&self.frame)
            .map_err(|e| format!("Opus: {e}"))?;
        let mut packets = Vec::new();
        while self.encoder.receive_packet(&mut self.packet).is_ok() {
            if let Some(data) = self.packet.data() {
                packets.push(data.to_vec());
            }
        }
        Ok(packets)
    }
}

/// What became of the microphone's sound.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Sent {
    pub packets: u64,
    pub bytes: u64,
    /// The microphone's sound came faster than it was read, and some was
    /// lost.
    pub overruns: u64,
    /// Packets the network did not take.
    pub unsent: u64,
    /// The loudest sample, to tell a silent microphone.
    pub peak: u16,
}

/// How the sound is coded: Opus, or PCM in packets of so many samples.
enum Coder {
    Opus(OpusEncoder),
    Pcm(usize),
}

impl Coder {
    fn samples(&self) -> usize {
        match self {
            Coder::Opus(encoder) => encoder.samples(),
            Coder::Pcm(samples) => *samples,
        }
    }

    fn code(&mut self, samples: &[i16]) -> Result<Vec<Vec<u8>>, String> {
        match self {
            Coder::Opus(encoder) => encoder.encode(samples),
            Coder::Pcm(_) => Ok(vec![samples
                .iter()
                .flat_map(|sample| sample.to_be_bytes())
                .collect()]),
        }
    }
}

/// Sends the car's microphone on ALSA's `device` to the iPhone at `to`, for
/// `stream`, whose microphone key seals it, until `on` clears.
pub fn send_microphone(
    stream: &AudioStream,
    key: [u8; 32],
    to: SocketAddr,
    device: &str,
    on: &AtomicBool,
) -> Sent {
    let (kind, audio_type) = (stream.kind, stream.audio_type.as_str());
    let mut sent = Sent::default();
    let Some(format) = microphone_format(stream.format) else {
        warn!(
            kind,
            audio_type,
            format = stream.format,
            "CarPlay: a microphone format the car does not send"
        );
        return sent;
    };
    let coder = match format.coding {
        Coding::Opus => OpusEncoder::new(format.rate).map(Coder::Opus),
        _ => Ok(Coder::Pcm(
            (format.rate as usize * PACKET.as_millis() as usize / 1000) * format.channels as usize,
        )),
    };
    let mut coder = match coder {
        Ok(coder) => coder,
        Err(e) => {
            warn!(%e, kind, audio_type, "CarPlay: the car's microphone cannot be coded");
            return sent;
        }
    };
    let socket = match UdpSocket::bind(match to {
        SocketAddr::V4(_) => SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0)),
        SocketAddr::V6(_) => SocketAddr::from((Ipv6Addr::UNSPECIFIED, 0)),
    }) {
        Ok(socket) => socket,
        Err(e) => {
            warn!(%e, kind, audio_type, "CarPlay: no socket for the car's microphone");
            return sent;
        }
    };
    let per_packet = coder.samples() / format.channels as usize;
    let mut block = vec![0i16; coder.samples()];
    let mut filled = 0;
    let (mut sequence, mut sample, mut nonce) = (0u16, 0u32, 0u64);
    let mut input: Option<PCM> = None;
    let mut retry = Instant::now();
    let mut failed = false;
    while on.load(Ordering::Relaxed) {
        let Some(pcm) = input.as_ref() else {
            if Instant::now() < retry {
                thread::sleep(RETRY_STEP);
                continue;
            }
            let fmt = AudioFormat {
                rate: format.rate,
                channels: format.channels,
            };
            match open_buffered_pcm(device, Direction::Capture, fmt, ALSA_BUFFER, PACKET)
                .and_then(|pcm| pcm.start().map(|()| pcm))
            {
                Ok(pcm) => {
                    info!(kind, audio_type, ?format, %to, "CarPlay: the car's microphone opened");
                    input = Some(pcm);
                    filled = 0;
                }
                Err(e) => {
                    if !failed {
                        warn!(%e, kind, audio_type, device, "CarPlay: no microphone for the iPhone");
                        failed = true;
                    }
                    retry = Instant::now() + RETRY;
                }
            }
            continue;
        };
        let read = match pcm.wait(Some(WAIT_MS)) {
            Ok(false) => continue,
            Ok(true) => pcm.io_i16().and_then(|io| io.readi(&mut block[filled..])),
            Err(e) => Err(e),
        };
        let frames = match read {
            Ok(frames) => frames,
            Err(e) => {
                sent.overruns += 1;
                if pcm.try_recover(e, true).and_then(|()| pcm.start()).is_err() {
                    input = None;
                }
                continue;
            }
        };
        filled += frames * format.channels as usize;
        if filled < block.len() {
            continue;
        }
        filled = 0;
        let loudest = block.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
        sent.peak = sent.peak.max(loudest);
        let payloads = match coder.code(&block) {
            Ok(payloads) => payloads,
            Err(e) => {
                warn!(%e, kind, audio_type, "CarPlay: the car's microphone was not coded");
                break;
            }
        };
        for payload in payloads {
            let packet = match seal_packet(&key, kind as u8, sequence, sample, nonce, &payload) {
                Ok(packet) => packet,
                Err(e) => {
                    warn!(%e, kind, audio_type, "CarPlay: the car's microphone was not sealed");
                    return sent;
                }
            };
            sequence = sequence.wrapping_add(1);
            sample = sample.wrapping_add(per_packet as u32);
            nonce += 1;
            match socket.send_to(&packet, to) {
                Ok(_) => {
                    sent.packets += 1;
                    sent.bytes += packet.len() as u64;
                    if sent.packets == 1 {
                        info!(
                            kind,
                            audio_type,
                            %to,
                            payload = payload.len(),
                            "CarPlay: the car's microphone reaches the iPhone"
                        );
                    }
                }
                Err(e) => {
                    sent.unsent += 1;
                    if sent.unsent == 1 {
                        warn!(%e, kind, audio_type, %to, "CarPlay: the car's microphone was not sent");
                    }
                }
            }
        }
    }
    info!(
        kind,
        audio_type,
        packets = sent.packets,
        bytes = sent.bytes,
        overruns = sent.overruns,
        unsent = sent.unsent,
        peak = sent.peak,
        "CarPlay: the car's microphone's count"
    );
    sent
}
