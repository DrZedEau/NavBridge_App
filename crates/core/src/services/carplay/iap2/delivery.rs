//! iAP2's link once packets can be read: the detect marker, the SYN exchange
//! that agrees on the link's limits, then data packets that are numbered,
//! acknowledged, and sent again until they are. It does no I/O: bytes go in
//! through `receive`, out through `output`, and `poll` runs its timers, so the
//! same link runs over Bluetooth's RFCOMM or USB.
//!
//! The accessory sends the detect marker until the iPhone echoes it, or three
//! times, then its SYN. The iPhone answers with a SYN of its own that
//! acknowledges the accessory's: the accessory takes the iPhone's limits,
//! whatever they are, acknowledges its SYN, and the link is up. An iPhone that
//! sends its SYN first gets one back that acknowledges it and repeats its
//! limits. Packets are numbered from 1 after the SYN's 0, modulo 256. The
//! receiver acknowledges every `max_cumulative_acks` packets, or once
//! `cumulative_ack_timeout` has passed; the sender sends a packet again after
//! `retransmission_timeout`, up to `max_retransmissions` times. A message
//! longer than the iPhone's packets goes out in several.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use super::link::{
    Packet, Parser, Received, Synchronization, ACK, DETECT, EAK, HEADER_SIZE, RST, SYN,
};

pub const DETECT_INTERVAL: Duration = Duration::from_millis(1000);
/// Without an echo of the marker, the SYN goes out anyway after this many: an
/// iPhone may skip detection over Bluetooth.
pub const DETECT_TRIES: u32 = 3;
pub const SYN_INTERVAL: Duration = Duration::from_millis(500);
pub const SYN_TRIES: u32 = 20;

/// For an iPhone whose SYN names no timeout.
const RETRANSMISSION_TIMEOUT: Duration = Duration::from_millis(1500);
const CUMULATIVE_ACK_TIMEOUT: Duration = Duration::from_millis(100);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// The link is up, within these limits: the iPhone's.
    Up(Synchronization),
    /// A session's data, in order.
    Data { session: u8, data: Vec<u8> },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Detecting,
    Synchronizing,
    Up,
}

/// A packet sent and not acknowledged yet.
struct Outstanding {
    packet: Packet,
    sent_at: Instant,
    retries: u8,
}

pub struct Link {
    ours: Synchronization,
    /// The limits the link works within: ours until the iPhone's SYN.
    agreed: Synchronization,
    state: State,
    parser: Parser,
    output: Vec<u8>,
    /// Detect markers, then SYNs, sent so far, and when the next goes.
    tries: u32,
    next_try: Instant,
    syn_sent: bool,
    /// The number our SYN carries.
    syn_sequence: u8,
    their_syn: bool,
    /// The number of the last packet sent.
    sent: u8,
    /// The number of the last packet received in order.
    received: u8,
    outstanding: VecDeque<Outstanding>,
    /// Data waiting for the link, or for room among the outstanding packets.
    waiting: VecDeque<(u8, Vec<u8>)>,
    /// Packets received and not acknowledged yet, and by when they must be.
    unacknowledged: u8,
    acknowledge_by: Option<Instant>,
}

impl Link {
    /// Starts with the detect marker in `output`.
    pub fn new(ours: Synchronization, now: Instant) -> Self {
        Self {
            agreed: ours.clone(),
            ours,
            state: State::Detecting,
            parser: Parser::default(),
            output: DETECT.to_vec(),
            tries: 1,
            next_try: now + DETECT_INTERVAL,
            syn_sent: false,
            syn_sequence: 0,
            their_syn: false,
            sent: 0,
            received: 0,
            outstanding: VecDeque::new(),
            waiting: VecDeque::new(),
            unacknowledged: 0,
            acknowledge_by: None,
        }
    }

    /// The bytes to write to the transport.
    pub fn output(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.output)
    }

    pub fn is_up(&self) -> bool {
        self.state == State::Up
    }

    /// Queues `data` for `session`. It goes out once the link is up.
    pub fn send(&mut self, session: u8, data: Vec<u8>, now: Instant) {
        if !data.is_empty() {
            self.waiting.push_back((session, data));
        }
        self.transmit(now);
    }

    /// What `bytes` from the transport bring. An error ends the link.
    pub fn receive(&mut self, bytes: &[u8], now: Instant) -> Result<Vec<Event>, String> {
        let mut events = Vec::new();
        for received in self.parser.push(bytes) {
            match received {
                Received::Detected => {
                    if self.state == State::Detecting {
                        self.state = State::Synchronizing;
                        self.start_syn(now);
                    }
                }
                Received::Packet(packet) => self.packet(packet, now, &mut events)?,
            }
        }
        self.transmit(now);
        Ok(events)
    }

    /// Runs the timers: markers and SYNs sent again, acknowledgements due, and
    /// packets sent again. An error ends the link.
    pub fn poll(&mut self, now: Instant) -> Result<(), String> {
        match self.state {
            State::Detecting if now >= self.next_try => {
                if self.tries >= DETECT_TRIES {
                    self.state = State::Synchronizing;
                    self.start_syn(now);
                } else {
                    self.output.extend_from_slice(&DETECT);
                    self.tries += 1;
                    self.next_try = now + DETECT_INTERVAL;
                }
            }
            State::Synchronizing if now >= self.next_try => {
                if self.tries >= SYN_TRIES {
                    return Err(format!("no answer to the link's SYN in {SYN_TRIES} tries"));
                }
                self.write_syn();
                self.tries += 1;
                self.next_try = now + SYN_INTERVAL;
            }
            State::Up => {
                if self.acknowledge_by.is_some_and(|by| now >= by) {
                    self.write_ack();
                }
                let timeout = self.retransmission_timeout();
                let limit = self.agreed.max_retransmissions;
                for outstanding in &mut self.outstanding {
                    if now < outstanding.sent_at + timeout {
                        continue;
                    }
                    if outstanding.retries >= limit {
                        return Err(format!(
                            "packet {} not acknowledged after {limit} retransmissions",
                            outstanding.packet.sequence
                        ));
                    }
                    outstanding.retries += 1;
                    outstanding.sent_at = now;
                    outstanding.packet.acknowledged = self.received;
                    self.output.extend_from_slice(&outstanding.packet.encode());
                }
                self.transmit(now);
            }
            _ => {}
        }
        Ok(())
    }

    fn retransmission_timeout(&self) -> Duration {
        match self.agreed.retransmission_timeout {
            0 => RETRANSMISSION_TIMEOUT,
            ms => Duration::from_millis(ms.into()),
        }
    }

    fn cumulative_ack_timeout(&self) -> Duration {
        match self.agreed.cumulative_ack_timeout {
            0 => CUMULATIVE_ACK_TIMEOUT,
            ms => Duration::from_millis(ms.into()),
        }
    }

    fn start_syn(&mut self, now: Instant) {
        self.syn_sent = true;
        self.syn_sequence = self.sent;
        self.write_syn();
        self.tries = 1;
        self.next_try = now + SYN_INTERVAL;
    }

    /// Our SYN: our limits, or, once the iPhone's SYN has come, an
    /// acknowledgement of it that repeats its limits.
    fn write_syn(&mut self) {
        let (control, acknowledged, limits) = if self.their_syn {
            (SYN | ACK, self.received, &self.agreed)
        } else {
            (SYN, 0, &self.ours)
        };
        let packet = Packet {
            control,
            sequence: self.syn_sequence,
            acknowledged,
            session: 0,
            data: limits.encode(),
        };
        self.output.extend_from_slice(&packet.encode());
    }

    fn write_ack(&mut self) {
        let packet = Packet {
            control: ACK,
            sequence: self.sent,
            acknowledged: self.received,
            session: 0,
            data: Vec::new(),
        };
        self.output.extend_from_slice(&packet.encode());
        self.unacknowledged = 0;
        self.acknowledge_by = None;
    }

    fn packet(
        &mut self,
        packet: Packet,
        now: Instant,
        events: &mut Vec<Event>,
    ) -> Result<(), String> {
        if packet.control & RST != 0 {
            return Err("the iPhone reset the link".into());
        }
        if packet.control & SYN != 0 {
            return self.synchronization(packet, now, events);
        }
        if self.state != State::Up {
            // Only the acknowledgement of our SYN matters before the link is up.
            if packet.control & ACK != 0
                && self.syn_sent
                && self.their_syn
                && packet.acknowledged == self.syn_sequence
            {
                self.come_up(events);
            }
            return Ok(());
        }
        if packet.control & ACK != 0 {
            self.acknowledged(packet.acknowledged);
        }
        if packet.control & EAK != 0 {
            // The packets it lists did not arrive: they go again now.
            for outstanding in &mut self.outstanding {
                if packet.data.contains(&outstanding.packet.sequence) {
                    outstanding.sent_at = now;
                    outstanding.packet.acknowledged = self.received;
                    self.output.extend_from_slice(&outstanding.packet.encode());
                }
            }
            return Ok(());
        }
        if packet.data.is_empty() {
            return Ok(());
        }
        if packet.sequence == self.received.wrapping_add(1) {
            self.received = packet.sequence;
            events.push(Event::Data {
                session: packet.session,
                data: packet.data,
            });
            self.unacknowledged += 1;
            if self.unacknowledged >= self.agreed.max_cumulative_acks.max(1) {
                self.write_ack();
            } else if self.acknowledge_by.is_none() {
                self.acknowledge_by = Some(now + self.cumulative_ack_timeout());
            }
        } else {
            // Sent again, or after a gap: the acknowledgement says what came.
            self.write_ack();
        }
        Ok(())
    }

    fn synchronization(
        &mut self,
        packet: Packet,
        now: Instant,
        events: &mut Vec<Event>,
    ) -> Result<(), String> {
        let theirs = Synchronization::decode(&packet.data)
            .ok_or_else(|| "the iPhone's SYN cannot be read".to_string())?;
        let acknowledges_ours =
            packet.control & ACK != 0 && self.syn_sent && packet.acknowledged == self.syn_sequence;
        if self.state == State::Up {
            if acknowledges_ours && packet.sequence == self.received && theirs == self.agreed {
                // Our acknowledgement of it was lost.
                self.write_ack();
                return Ok(());
            }
            // The iPhone starts the link over.
            self.state = State::Synchronizing;
            self.syn_sent = false;
            self.outstanding.clear();
            self.unacknowledged = 0;
            self.acknowledge_by = None;
        }
        self.state = State::Synchronizing;
        self.agreed = Synchronization {
            max_outstanding: theirs.max_outstanding.clamp(1, 127),
            ..theirs
        };
        self.received = packet.sequence;
        self.their_syn = true;
        if acknowledges_ours && self.syn_sent {
            self.write_ack();
            self.come_up(events);
        } else {
            self.start_syn(now);
        }
        Ok(())
    }

    fn come_up(&mut self, events: &mut Vec<Event>) {
        if self.state != State::Up {
            self.state = State::Up;
            events.push(Event::Up(self.agreed.clone()));
        }
    }

    /// Every packet up to `acknowledged` arrived.
    fn acknowledged(&mut self, acknowledged: u8) {
        while let Some(front) = self.outstanding.front() {
            if acknowledged.wrapping_sub(front.packet.sequence) < 128 {
                self.outstanding.pop_front();
            } else {
                break;
            }
        }
    }

    /// Sends waiting data while the iPhone has room for more packets.
    fn transmit(&mut self, now: Instant) {
        if self.state != State::Up {
            return;
        }
        let room = usize::from(self.agreed.max_packet_length)
            .saturating_sub(HEADER_SIZE + 1)
            .max(1);
        while self.outstanding.len() < usize::from(self.agreed.max_outstanding) {
            let Some((session, mut data)) = self.waiting.pop_front() else {
                break;
            };
            if data.len() > room {
                let rest = data.split_off(room);
                self.waiting.push_front((session, rest));
            }
            self.sent = self.sent.wrapping_add(1);
            let packet = Packet {
                control: ACK,
                sequence: self.sent,
                acknowledged: self.received,
                session,
                data,
            };
            self.output.extend_from_slice(&packet.encode());
            self.outstanding.push_back(Outstanding {
                packet,
                sent_at: now,
                retries: 0,
            });
            // It carries the acknowledgement.
            self.unacknowledged = 0;
            self.acknowledge_by = None;
        }
    }
}
