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
//!
//! A call (telephony) plays at the call volume, as the hands-free calls do
//! (`audio::calls`). Media (the main high audio stream, or audioType media)
//! plays at the level the iPhone asks for while it speaks (duckAudio, then
//! unduckAudio): the fade is made as the samples go to ALSA, not as they
//! come, so it is heard at once rather than after the media waiting to play.

use std::collections::VecDeque;
use std::net::UdpSocket;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use alsa::pcm::PCM;
use alsa::Direction;
use ffmpeg_next as ffmpeg;
use tracing::{debug, info, warn};

use super::crypto::{counter_nonce, open, TAG};
use super::keys::hex;
use super::session::{AudioStream, Duck, MAIN_HIGH_AUDIO};
use crate::services::audio::calls::{CallVolume, Level};
use crate::services::audio::{open_buffered_pcm, AudioFormat};

pub const RTP_HEADER: usize = 12;

/// ALSA's devices: the iPhone's sound plays on the first, and the car's
/// microphone is captured from the second. Calls play at the call volume.
#[derive(Clone, Debug)]
pub struct Devices {
    pub playback: String,
    pub capture: String,
    pub call_volume: CallVolume,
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
/// The shortest fade of the media's level, so that a step does not click.
const SHORTEST_FADE: Duration = Duration::from_millis(10);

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

/// Whether `stream` is a call's: it plays at the call volume.
pub fn is_call(stream: &AudioStream) -> bool {
    stream.audio_type == "telephony"
}

/// Whether `stream` is media: the iPhone ducks it while it speaks.
pub fn is_media(stream: &AudioStream) -> bool {
    stream.kind == MAIN_HIGH_AUDIO || stream.audio_type == "media"
}

/// The level the iPhone last asked its media to play at: the session sets
/// it, from duckAudio and unduckAudio, and its media streams follow it.
#[derive(Clone, Debug, Default)]
pub struct Ducking(Arc<Mutex<(u64, Duck)>>);

impl Ducking {
    pub fn ask(&self, duck: Duck) {
        let mut asked = self.0.lock().unwrap();
        *asked = (asked.0 + 1, duck);
    }

    /// How many levels the iPhone has asked for, and the last: before any,
    /// the full level.
    pub fn latest(&self) -> (u64, Duck) {
        *self.0.lock().unwrap()
    }
}

/// A media stream's level, as the iPhone ducks it: it moves to the level
/// last asked for at an even pace, counted in the frames ALSA takes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fader {
    gain: f32,
    target: f32,
    /// How far the gain moves a frame.
    step: f32,
}

impl Fader {
    /// At `level`, from 0 to 1.
    pub fn at(level: f32) -> Self {
        Self {
            gain: level,
            target: level,
            step: 0.0,
        }
    }

    pub fn gain(&self) -> f32 {
        self.gain
    }

    /// Moves to `level` over `frames`; with none, at once.
    pub fn fade(&mut self, level: f32, frames: usize) {
        self.target = level;
        if frames == 0 {
            self.gain = level;
        }
        self.step = (level - self.gain).abs() / frames.max(1) as f32;
    }

    /// Whether the sound plays as it comes.
    pub fn is_full(&self) -> bool {
        self.gain >= 1.0 && self.target >= 1.0
    }

    /// Moves the gain on by `frames`.
    pub fn advance(&mut self, frames: usize) {
        let moved = self.step * frames as f32;
        self.gain = if self.gain < self.target {
            (self.gain + moved).min(self.target)
        } else {
            (self.gain - moved).max(self.target)
        };
    }

    /// `samples`, frames of `channels` samples, each frame at the gain it
    /// will have: the fader itself moves on only by [`Self::advance`], as
    /// ALSA takes them.
    pub fn applied(&self, samples: &[i16], channels: usize) -> Vec<i16> {
        let mut fader = *self;
        let mut faded = Vec::with_capacity(samples.len());
        for frame in samples.chunks(channels) {
            fader.advance(1);
            let gain = fader.gain;
            faded.extend(
                frame
                    .iter()
                    .map(|&sample| (f32::from(sample) * gain).round() as i16),
            );
        }
        faded
    }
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

/// Plays `stream`'s sound from `socket`, opened with `key`, on `sound`'s
/// playback device until `on` clears: a call at the call volume, media at
/// the level `ducking` has. Without devices, or in a format the car does not
/// play, the packets are opened and counted.
pub fn follow_audio(
    socket: &UdpSocket,
    stream: &AudioStream,
    key: [u8; 32],
    sound: Option<&Devices>,
    ducking: &Ducking,
    on: &AtomicBool,
) -> Tally {
    let (kind, audio_type) = (stream.kind, stream.audio_type.as_str());
    let device = sound.map(|sound| sound.playback.as_str());
    let mut call = sound
        .filter(|_| is_call(stream))
        .map(|sound| (sound.call_volume.clone(), Level::default()));
    if let Some((volume, _)) = &call {
        info!(
            kind,
            volume_db = volume.db(),
            "CarPlay: the call plays at the call volume"
        );
    }
    let ducked = is_media(stream).then(|| ducking.clone());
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
                .spawn(move || {
                    play(
                        &device,
                        format,
                        prefill,
                        blocks,
                        ducked,
                        (kind, &audio_type),
                    )
                })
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
        let mut samples = match (format, decoder.as_mut()) {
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
        if let Some((volume, level)) = call.as_mut() {
            level.apply(volume.db(), &mut samples);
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
/// stream's own, which dmix mixes with the rest; at the level `ducking`
/// has, for media. `stream` is its type and audioType, for the log.
fn play(
    device: &str,
    format: Format,
    prefill: Duration,
    blocks: Receiver<Vec<i16>>,
    ducking: Option<Ducking>,
    (kind, audio_type): (i128, &str),
) {
    let channels = format.channels as usize;
    let per_second = format.rate as usize * channels;
    let samples_in = |time: Duration| per_second * time.as_millis() as usize / 1000;
    let (prefill, most) = (samples_in(prefill), samples_in(MOST_QUEUED));
    let at_once = samples_in(ALSA_BUFFER);
    // The media's level: the one asked for last, from the stream's start.
    let mut faded = ducking.map(|ducking| {
        let (seen, duck) = ducking.latest();
        (ducking, seen, Fader::at(duck.level()))
    });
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
        if let Some((ducking, seen, fader)) = faded.as_mut() {
            let (asked, duck) = ducking.latest();
            if asked != *seen {
                *seen = asked;
                // With nothing waiting to play, the level is reached at once.
                let frames = if queued.is_empty() {
                    0
                } else {
                    samples_in(duck.ramp.max(SHORTEST_FADE)) / channels
                };
                fader.fade(duck.level(), frames);
            }
        }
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
        let fader = faded.as_mut().map(|(_, _, fader)| fader);
        match write(output, &mut queued, channels, at_once, fader) {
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

/// Writes what ALSA takes of `queued` now, at most `at_once` samples, at
/// `fader`'s level if it has one.
fn write(
    pcm: &PCM,
    queued: &mut VecDeque<i16>,
    channels: usize,
    at_once: usize,
    mut fader: Option<&mut Fader>,
) -> Result<Wrote, alsa::Error> {
    let io = pcm.io_i16()?;
    let samples = queued.make_contiguous();
    let whole = samples.len().min(at_once.max(channels));
    let whole = whole - whole % channels;
    if whole == 0 {
        return Ok(Wrote::Some);
    }
    let faded;
    let data = match fader.as_deref() {
        Some(fader) if !fader.is_full() => {
            faded = fader.applied(&samples[..whole], channels);
            &faded[..]
        }
        _ => &samples[..whole],
    };
    match io.writei(data) {
        Ok(0) => Ok(Wrote::Full),
        Ok(frames) => {
            queued.drain(..frames * channels);
            if let Some(fader) = fader.as_mut() {
                fader.advance(frames);
            }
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
