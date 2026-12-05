//! The iPhone's sound: each audio stream SETUP takes, played through the
//! car's speakers.
//!
//! The stream's data port carries RTP, as LIVI receives it: a 12-byte header
//! (the packet's number at 2 and its first sample's at 4, each big-endian,
//! then its source), the payload sealed with ChaCha20-Poly1305 under the
//! stream's key, its 16-byte tag, and the 8-byte nonce, little-endian. The
//! header's last eight bytes are the associated data. The payload is in the
//! format SETUP chose from GET /info's audioFormats (`session`): 16-bit PCM,
//! big-endian and interleaved; one AAC-LC frame of 1024 samples, which
//! FFmpeg decodes behind an ADTS header of its own; or one Opus packet, mono,
//! as the car offers for speech, calls and prompts, which FFmpeg decodes at
//! 48 kHz whatever rate it was coded at, as LIVI's opusdec does.
//!
//! The samples go to ALSA's playback device, as Android Auto's do (dmix
//! mixes them), through a queue: playback starts once a little waits, and
//! again after it runs dry, so Wi-Fi's uneven delivery does not break it up.

use std::collections::VecDeque;
use std::net::UdpSocket;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, TrySendError};
use std::thread;
use std::time::{Duration, Instant};

use alsa::pcm::PCM;
use alsa::Direction;
use ffmpeg_next as ffmpeg;
use tracing::{debug, info, warn};

use super::crypto::{counter_nonce, open, TAG};
use super::keys::hex;
use super::session::{AudioStream, MAIN_HIGH_AUDIO};
use crate::services::audio::{open_buffered_pcm, AudioFormat};

pub const RTP_HEADER: usize = 12;

/// ALSA's devices: the iPhone's sound plays on the first, and the car's
/// microphone is captured from the second.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Devices {
    pub playback: String,
    pub capture: String,
}
/// The nonce, after the tag.
const NONCE: usize = 8;

// Some of audioFormats' bits (`session` offers them all).
pub const PCM_48K_MONO: i128 = 0x4000;
pub const PCM_48K_STEREO: i128 = 0x8000;
pub const AAC_LC_44K_STEREO: i128 = 0x40_0000;
pub const AAC_LC_48K_STEREO: i128 = 0x80_0000;
pub const OPUS_16K_MONO: i128 = 0x1000_0000;
pub const OPUS_24K_MONO: i128 = 0x2000_0000;
pub const OPUS_48K_MONO: i128 = 0x4000_0000;
/// The rate an Opus decoder gives, whatever the packets were coded at.
const OPUS_RATE: u32 = 48000;

/// How much sound waits before it plays: enough to ride out Wi-Fi. The main
/// high audio stream (media) is buffered: the iPhone allows it a second.
const PREFILL: Duration = Duration::from_millis(120);
const PREFILL_BUFFERED: Duration = Duration::from_millis(400);
/// At most this much waits; older sound is dropped.
const MOST_QUEUED: Duration = Duration::from_secs(3);
/// ALSA's buffer, and how much of it fills before it plays.
const ALSA_BUFFER: Duration = Duration::from_millis(200);
const ALSA_START: Duration = Duration::from_millis(40);
/// How long a full ALSA buffer is waited on at a time.
const ALSA_WAIT_MS: u32 = 20;
/// How long the player waits for sound before it looks again.
const POLL: Duration = Duration::from_millis(250);
/// Wait before opening ALSA's device again after it failed.
const RETRY: Duration = Duration::from_secs(2);
/// Decoded packets waiting for the player, at most.
const DECODED_QUEUE: usize = 256;
/// How often a stream's counts are logged.
const TALLY_EVERY: Duration = Duration::from_secs(10);

/// An audio packet, opened.
#[derive(Debug, PartialEq, Eq)]
pub struct Packet {
    pub sequence: u16,
    /// The number of its first sample, which counts at the stream's rate.
    pub sample: u32,
    pub payload: Vec<u8>,
}

/// Opens `packet`, of a stream sealed with `key`.
pub fn open_packet(key: &[u8; 32], packet: &[u8]) -> Result<Packet, String> {
    if packet.len() < RTP_HEADER + TAG + NONCE {
        return Err(format!("a packet of {} bytes", packet.len()));
    }
    let end = packet.len() - NONCE;
    let mut nonce = [0u8; NONCE];
    nonce.copy_from_slice(&packet[end..]);
    let payload = open(
        key,
        &counter_nonce(u64::from_le_bytes(nonce)),
        &packet[4..RTP_HEADER],
        &packet[RTP_HEADER..end],
    )?;
    Ok(Packet {
        sequence: u16::from_be_bytes([packet[2], packet[3]]),
        sample: u32::from_be_bytes([packet[4], packet[5], packet[6], packet[7]]),
        payload,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Coding {
    Pcm,
    AacLc,
    Opus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Format {
    pub coding: Coding,
    pub rate: u32,
    pub channels: u32,
}

/// The format audioFormats' bit `bits` stands for; None for one the car
/// does not play.
pub fn format(bits: i128) -> Option<Format> {
    let pcm = |rate, channels| Format {
        coding: Coding::Pcm,
        rate,
        channels,
    };
    let aac = |rate| Format {
        coding: Coding::AacLc,
        rate,
        channels: 2,
    };
    Some(match bits {
        0x4 => pcm(8000, 1),
        0x8 => pcm(8000, 2),
        0x10 => pcm(16000, 1),
        0x20 => pcm(16000, 2),
        0x40 => pcm(24000, 1),
        0x80 => pcm(24000, 2),
        0x100 => pcm(32000, 1),
        0x200 => pcm(32000, 2),
        PCM_48K_MONO => pcm(48000, 1),
        PCM_48K_STEREO => pcm(48000, 2),
        AAC_LC_44K_STEREO => aac(44100),
        AAC_LC_48K_STEREO => aac(48000),
        OPUS_16K_MONO | OPUS_24K_MONO | OPUS_48K_MONO => Format {
            coding: Coding::Opus,
            rate: OPUS_RATE,
            channels: 1,
        },
        _ => return None,
    })
}

/// PCM's samples: 16 bits each, big-endian.
pub fn pcm_samples(payload: &[u8]) -> Vec<i16> {
    payload
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&bytes| i16::from_be_bytes(bytes))
        .collect()
}

/// `frame` behind an ADTS header, which FFmpeg's AAC decoder reads with no
/// configuration of its own: AAC-LC at `format`'s rate and channels.
pub fn adts(frame: &[u8], format: Format) -> Vec<u8> {
    // The rate's place in MPEG-4's table.
    let rate: u8 = match format.rate {
        96000 => 0,
        88200 => 1,
        64000 => 2,
        44100 => 4,
        32000 => 5,
        24000 => 6,
        22050 => 7,
        16000 => 8,
        _ => 3,
    };
    let channels = format.channels as u8;
    let length = frame.len() + 7;
    let mut framed = Vec::with_capacity(length);
    framed.extend([
        // The sync word, MPEG-4, no CRC.
        0xFF,
        0xF1,
        // AAC-LC (object type 2, less 1), the rate, the channels' high bit.
        (1 << 6) | (rate << 2) | (channels >> 2),
        ((channels & 3) << 6) | ((length >> 11) as u8 & 3),
        (length >> 3) as u8,
        ((length as u8 & 7) << 5) | 0x1F,
        // The buffer's fullness unknown; one frame.
        0xFC,
    ]);
    framed.extend_from_slice(frame);
    framed
}

/// FFmpeg's decoder for AAC-LC or Opus, giving 16-bit samples interleaved
/// at the stream's [`Format`].
pub struct Decoder {
    decoder: ffmpeg::decoder::Audio,
    format: Format,
    frame: ffmpeg::frame::Audio,
}

impl Decoder {
    pub fn new(format: Format) -> Result<Self, String> {
        let (id, name) = match format.coding {
            Coding::AacLc => (ffmpeg::codec::Id::AAC, "AAC"),
            Coding::Opus => (ffmpeg::codec::Id::OPUS, "Opus"),
            Coding::Pcm => return Err("PCM needs no decoder".into()),
        };
        ffmpeg::init().map_err(|e| format!("initialize FFmpeg: {e}"))?;
        let codec = ffmpeg::decoder::find(id).ok_or(format!("FFmpeg has no {name} decoder"))?;
        let decoder = ffmpeg::codec::context::Context::new_with_codec(codec)
            .decoder()
            .audio()
            .map_err(|e| format!("open the {name} decoder: {e}"))?;
        Ok(Self {
            decoder,
            format,
            frame: ffmpeg::frame::Audio::empty(),
        })
    }

    /// The samples of `payload`: an AAC frame, or an Opus packet.
    pub fn decode(&mut self, payload: &[u8]) -> Result<Vec<i16>, String> {
        // An empty packet would tell FFmpeg the stream has ended.
        if payload.is_empty() {
            return Ok(Vec::new());
        }
        let packet = match self.format.coding {
            Coding::AacLc => ffmpeg::Packet::copy(&adts(payload, self.format)),
            _ => ffmpeg::Packet::copy(payload),
        };
        self.decoder
            .send_packet(&packet)
            .map_err(|e| format!("{:?}: {e}", self.format.coding))?;
        let mut samples = Vec::new();
        while self.decoder.receive_frame(&mut self.frame).is_ok() {
            if self.frame.rate() != self.format.rate {
                return Err(format!(
                    "decoded at {} Hz, not {} Hz",
                    self.frame.rate(),
                    self.format.rate
                ));
            }
            interleave(&self.frame, self.format.channels as usize, &mut samples)?;
        }
        Ok(samples)
    }
}

/// `frame`'s samples, interleaved in `channels` channels, onto `samples`:
/// a mono stream's decoder may give two channels of the same sound, and
/// they are averaged; one channel is doubled for two.
fn interleave(
    frame: &ffmpeg::frame::Audio,
    channels: usize,
    samples: &mut Vec<i16>,
) -> Result<(), String> {
    use ffmpeg::format::sample::Type;
    use ffmpeg::format::Sample;
    let (has, count) = (usize::from(frame.channels()), frame.samples());
    if frame.planes() == 0 || has == 0 {
        return Ok(());
    }
    let float = |s: f32| (s.clamp(-1.0, 1.0) * f32::from(i16::MAX)) as i32;
    // Each channel's sample at `at` and `channel`, whatever the layout.
    let sample: Box<dyn Fn(usize, usize) -> i32 + '_> = match frame.format() {
        Sample::F32(Type::Planar) => {
            let planes: Vec<&[f32]> = (0..has).map(|c| frame.plane::<f32>(c)).collect();
            Box::new(move |at, channel| float(planes[channel][at]))
        }
        Sample::F32(Type::Packed) => {
            let plane = frame.plane::<f32>(0);
            Box::new(move |at, channel| float(plane[at * has + channel]))
        }
        Sample::I16(Type::Planar) => {
            let planes: Vec<&[i16]> = (0..has).map(|c| frame.plane::<i16>(c)).collect();
            Box::new(move |at, channel| i32::from(planes[channel][at]))
        }
        Sample::I16(Type::Packed) => {
            let plane = frame.plane::<i16>(0);
            Box::new(move |at, channel| i32::from(plane[at * has + channel]))
        }
        other => return Err(format!("decoded as {other:?}")),
    };
    samples.reserve(count * channels);
    for at in 0..count {
        if has == channels {
            samples.extend((0..has).map(|channel| sample(at, channel) as i16));
        } else if channels == 1 {
            let sum: i32 = (0..has).map(|channel| sample(at, channel)).sum();
            samples.push((sum / has as i32) as i16);
        } else {
            let mono = sample(at, 0) as i16;
            samples.extend(std::iter::repeat_n(mono, channels));
        }
    }
    Ok(())
}

/// What became of a stream's packets.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tally {
    /// Opened with the stream's key.
    pub packets: u64,
    /// Not opened: another key, or tampered with.
    pub refused: u64,
    /// Opened, but not decoded.
    pub undecoded: u64,
    /// Never came, by their numbers.
    pub lost: u64,
    /// Decoded, but the player was too far behind to take them.
    pub dropped: u64,
}

/// Plays `stream`'s sound from `socket`, opened with `key`, on ALSA's
/// `device` until `on` clears. Without a device, or in a format the car
/// does not play, the packets are opened and counted.
pub fn follow_audio(
    socket: &UdpSocket,
    stream: &AudioStream,
    key: [u8; 32],
    device: Option<&str>,
    on: &AtomicBool,
) -> Tally {
    let (kind, audio_type) = (stream.kind, stream.audio_type.as_str());
    let format = format(stream.format);
    let mut decoder = None;
    match format {
        Some(Format {
            coding: Coding::Pcm,
            ..
        }) => {}
        Some(format) => match Decoder::new(format) {
            Ok(opened) => decoder = Some(opened),
            Err(e) => warn!(%e, kind, audio_type, "CarPlay: the iPhone's sound cannot be decoded"),
        },
        None => warn!(
            kind,
            audio_type,
            format = stream.format,
            "CarPlay: a sound format the car does not play yet"
        ),
    }
    let (to_player, blocks) = mpsc::sync_channel(DECODED_QUEUE);
    let player = match (device, format) {
        (Some(device), Some(format)) => {
            let device = device.to_owned();
            let audio_type = audio_type.to_owned();
            let prefill = if kind == MAIN_HIGH_AUDIO {
                PREFILL_BUFFERED
            } else {
                PREFILL
            };
            thread::Builder::new()
                .name("carplay-sound".into())
                .spawn(move || play(&device, format, prefill, blocks, kind, &audio_type))
                .map_err(|e| warn!(%e, "CarPlay: no thread to play the iPhone's sound"))
                .ok()
        }
        _ => None,
    };
    let mut buffer = vec![0u8; 64 * 1024];
    let mut tally = Tally::default();
    let mut next_sequence: Option<u16> = None;
    let mut logged = Instant::now();
    while on.load(Ordering::Relaxed) {
        let (length, from) = match socket.recv_from(&mut buffer) {
            Ok(got) => got,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                continue
            }
            Err(e) => {
                warn!(%e, kind, audio_type, "CarPlay: the iPhone's sound ended");
                break;
            }
        };
        let packet = match open_packet(&key, &buffer[..length]) {
            Ok(packet) => packet,
            Err(e) => {
                tally.refused += 1;
                if tally.refused == 1 {
                    warn!(
                        %e,
                        kind,
                        audio_type,
                        length,
                        start = %hex(&buffer[..length.min(16)]),
                        "CarPlay: a sound packet does not open"
                    );
                }
                continue;
            }
        };
        tally.packets += 1;
        if tally.packets == 1 {
            info!(
                kind,
                audio_type,
                %from,
                ?format,
                payload = packet.payload.len(),
                "CarPlay: the iPhone's sound starts"
            );
        }
        if let Some(next) = next_sequence {
            let gap = packet.sequence.wrapping_sub(next) as i16;
            if gap < 0 {
                // Late, or again: its time has passed.
                continue;
            }
            tally.lost += gap as u64;
        }
        next_sequence = Some(packet.sequence.wrapping_add(1));
        let samples = match (format, decoder.as_mut()) {
            (
                Some(Format {
                    coding: Coding::Pcm,
                    ..
                }),
                _,
            ) => pcm_samples(&packet.payload),
            (Some(_), Some(decoder)) => match decoder.decode(&packet.payload) {
                Ok(samples) => samples,
                Err(e) => {
                    tally.undecoded += 1;
                    if tally.undecoded == 1 {
                        warn!(%e, kind, audio_type, "CarPlay: a sound packet does not decode");
                    }
                    continue;
                }
            },
            _ => continue,
        };
        if samples.is_empty() || player.is_none() {
            continue;
        }
        match to_player.try_send(samples) {
            Ok(()) | Err(TrySendError::Disconnected(_)) => {}
            Err(TrySendError::Full(_)) => tally.dropped += 1,
        }
        if logged.elapsed() >= TALLY_EVERY {
            debug!(
                kind,
                audio_type,
                ?tally,
                "CarPlay: the iPhone's sound so far"
            );
            logged = Instant::now();
        }
    }
    drop(to_player);
    if let Some(player) = player {
        let _ = player.join();
    }
    info!(
        kind,
        audio_type,
        packets = tally.packets,
        refused = tally.refused,
        undecoded = tally.undecoded,
        lost = tally.lost,
        dropped = tally.dropped,
        "CarPlay: the iPhone's sound's count"
    );
    tally
}

/// What a write to ALSA did.
enum Wrote {
    Some,
    /// ALSA's buffer is full.
    Full,
    /// It had run dry, and starts again.
    Underrun,
}

/// Plays the decoded `blocks` on `device` until they end, on a PCM of the
/// stream's own, which dmix mixes with the rest.
fn play(
    device: &str,
    format: Format,
    prefill: Duration,
    blocks: Receiver<Vec<i16>>,
    kind: i128,
    audio_type: &str,
) {
    let channels = format.channels as usize;
    let per_second = format.rate as usize * channels;
    let samples_in = |time: Duration| per_second * time.as_millis() as usize / 1000;
    let (prefill, most) = (samples_in(prefill), samples_in(MOST_QUEUED));
    let mut queued: VecDeque<i16> = VecDeque::new();
    let mut pcm: Option<PCM> = None;
    let mut retry = Instant::now();
    let mut playing = false;
    let (mut underruns, mut dropped) = (0u64, 0u64);
    loop {
        // Waits for sound, unless some is ready to play.
        let next = if playing && !queued.is_empty() {
            blocks.try_recv().map_err(|e| match e {
                mpsc::TryRecvError::Empty => RecvTimeoutError::Timeout,
                mpsc::TryRecvError::Disconnected => RecvTimeoutError::Disconnected,
            })
        } else {
            blocks.recv_timeout(POLL)
        };
        match next {
            Ok(block) => queued.extend(block),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        queued.extend(blocks.try_iter().flatten());
        if queued.len() > most {
            let extra = (queued.len() - most).next_multiple_of(channels);
            queued.drain(..extra.min(queued.len()));
            dropped += extra as u64;
        }
        if !playing {
            if queued.len() < prefill {
                continue;
            }
            playing = true;
        }
        if pcm.is_none() {
            if Instant::now() < retry {
                queued.clear();
                playing = false;
                continue;
            }
            let fmt = AudioFormat {
                rate: format.rate,
                channels: format.channels,
            };
            match open_buffered_pcm(device, Direction::Playback, fmt, ALSA_BUFFER, ALSA_START) {
                Ok(opened) => {
                    info!(
                        kind,
                        audio_type,
                        ?format,
                        "CarPlay: the iPhone's sound plays"
                    );
                    pcm = Some(opened);
                }
                Err(e) => {
                    warn!(%e, kind, audio_type, "CarPlay: no playback for the iPhone's sound");
                    retry = Instant::now() + RETRY;
                    queued.clear();
                    playing = false;
                    continue;
                }
            }
        }
        let Some(output) = pcm.as_ref() else {
            continue;
        };
        match write(output, &mut queued, channels) {
            Ok(Wrote::Some) => {}
            Ok(Wrote::Full) => {
                let _ = output.wait(Some(ALSA_WAIT_MS));
            }
            Ok(Wrote::Underrun) => {
                underruns += 1;
                playing = false;
            }
            Err(e) => {
                warn!(%e, kind, audio_type, "CarPlay: the iPhone's sound stopped playing");
                pcm = None;
                retry = Instant::now() + RETRY;
                playing = false;
            }
        }
    }
    info!(
        kind,
        audio_type, underruns, dropped, "CarPlay: the iPhone's sound stopped"
    );
}

/// Writes what ALSA takes of `queued` now.
fn write(pcm: &PCM, queued: &mut VecDeque<i16>, channels: usize) -> Result<Wrote, alsa::Error> {
    let io = pcm.io_i16()?;
    let samples = queued.make_contiguous();
    let whole = samples.len() - samples.len() % channels;
    if whole == 0 {
        return Ok(Wrote::Some);
    }
    match io.writei(&samples[..whole]) {
        Ok(0) => Ok(Wrote::Full),
        Ok(frames) => {
            queued.drain(..frames * channels);
            Ok(Wrote::Some)
        }
        Err(e) if e.errno() == libc::EAGAIN => Ok(Wrote::Full),
        Err(e) if e.errno() == libc::EPIPE => {
            pcm.prepare()?;
            Ok(Wrote::Underrun)
        }
        Err(e) => {
            pcm.try_recover(e, true)?;
            Ok(Wrote::Underrun)
        }
    }
}
