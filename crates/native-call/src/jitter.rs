//! Jitter buffer for incoming call packets.
//!
//! Every remote track feeds its decoded packets here before the mixer turns
//! them back into 20 ms frames. The buffer solves three problems the raw socket
//! cannot:
//!
//! * **Network reordering** — packets are ordered by their 16-bit RTP/sequence
//!   number, so a packet that overtakes its neighbour is played in the right
//!   place (the sequence number wraps at `65535 -> 0`, which is handled by
//!   extending it against the highest sequence seen so far).
//! * **Duplicates and stale packets** — a packet that is already queued or
//!   already played is dropped instead of being played twice.
//! * **Loss** — a missing sequence number is reported as [`JitterPop::Lost`],
//!   and [`fade_to_silence`] turns the last decoded frame into a short decay so
//!   the listener hears a soft drop instead of a click.
//!
//! The buffer also absorbs startup jitter: playback does not begin until
//! [`TARGET_BUFFER_PACKETS`] packets are queued (60 ms at 20 ms per packet),
//! with a bounded escape hatch for a sender that stops after a single packet.

use std::collections::BTreeMap;

/// One canonical call frame: 20 ms of 48 kHz mono audio.
pub const CALL_FRAME_SAMPLES: usize = 960;

/// Packets queued before playback starts: 3 × 20 ms = 60 ms.
pub const TARGET_BUFFER_PACKETS: usize = 3;

/// Hard ceiling of queued packets. A burst above this is refused rather than
/// growing memory without bound.
pub const MAX_BUFFER_PACKETS: usize = 64;

/// Starved [`JitterBuffer::pop`] calls tolerated while priming (5 × 20 ms)
/// before playback starts with whatever is available. Without this a sender
/// that delivers a single packet once would never be heard.
pub const PRIMING_STARVED_POPS: u32 = 5;

/// Longest run of lost packets played out one by one. A bigger gap is treated
/// as a stream restart and the buffer jumps to the next packet it actually has.
pub const MAX_LOSS_RUN: u32 = 8;

/// Consecutive [`JitterPush::TooOld`] packets after which the cursor is moved
/// to the new sequence number. A sender restart (new encoder/SSRC reusing the
/// same track) appears as a large backwards jump; without this the buffer would
/// reject every packet forever.
pub const TOO_OLD_RECOVERY: u32 = 5;

/// Result of [`JitterBuffer::push`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JitterPush {
    /// Queued for playback.
    Accepted,
    /// The same sequence number is already queued (or was already played).
    Duplicate,
    /// Older than the next packet to play: the receiver is already past it.
    TooOld,
    /// The queue is full; the packet is dropped instead of growing memory.
    Overflow,
}

/// Result of [`JitterBuffer::pop`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JitterPop {
    /// The next packet in order.
    Packet(Vec<u8>),
    /// One sequence number is missing. The caller should fade to silence for
    /// this frame; the buffer moves on to the following packet.
    Lost,
    /// Nothing to play yet (priming, or the sender is silent).
    Starved,
}

/// Ordering buffer for one incoming track.
#[derive(Debug, Default)]
pub struct JitterBuffer {
    /// Queued packets keyed by the wrap-extended sequence number.
    packets: BTreeMap<u64, Vec<u8>>,
    /// Extended sequence number of the packet that plays next.
    next_seq: Option<u64>,
    /// Highest extended sequence number accepted so far.
    highest: u64,
    /// Playback has started; priming only happens once.
    playing: bool,
    /// Consecutive [`JitterPop::Starved`] results while priming.
    starved_pops: u32,
    /// Consecutive [`JitterPush::TooOld`] results, used to detect a restart.
    too_old: u32,
}

impl JitterBuffer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Queue one packet. `seq` is the raw 16-bit sequence number from the wire.
    pub fn push(&mut self, seq: u16, packet: Vec<u8>) -> JitterPush {
        let push = self.push_inner(seq, packet);
        if !matches!(push, JitterPush::TooOld) {
            // Only a run of consecutive stale packets signals a restart.
            self.too_old = 0;
        }
        push
    }

    fn push_inner(&mut self, seq: u16, packet: Vec<u8>) -> JitterPush {
        let Some(next) = self.next_seq else {
            let first = u64::from(seq);
            self.next_seq = Some(first);
            self.highest = first;
            self.packets.insert(first, packet);
            return JitterPush::Accepted;
        };

        let extended = extend_seq(self.highest, seq);
        if self.packets.contains_key(&extended) {
            return JitterPush::Duplicate;
        }
        if extended < next {
            if self.playing {
                self.too_old += 1;
                if self.too_old >= TOO_OLD_RECOVERY {
                    // The sender restarted with a lower sequence number: throw
                    // away the old stream and continue from the new cursor.
                    self.packets.clear();
                    self.packets.insert(extended, packet);
                    self.next_seq = Some(extended);
                    self.highest = extended;
                    self.playing = true;
                    self.starved_pops = 0;
                    return JitterPush::Accepted;
                }
                return JitterPush::TooOld;
            }
            // Before playback starts a packet that merely arrived late must
            // still be heard: move the playback window back to it.
            if self.packets.len() >= MAX_BUFFER_PACKETS {
                return JitterPush::Overflow;
            }
            self.packets.insert(extended, packet);
            self.next_seq = Some(extended);
            return JitterPush::Accepted;
        }
        if self.packets.len() >= MAX_BUFFER_PACKETS {
            return JitterPush::Overflow;
        }
        self.packets.insert(extended, packet);
        self.highest = self.highest.max(extended);
        JitterPush::Accepted
    }

    /// Take the next packet in sequence order, or report a gap/underrun.
    pub fn pop(&mut self) -> JitterPop {
        let Some(next) = self.next_seq else {
            return JitterPop::Starved;
        };

        if !self.playing {
            if self.packets.len() >= TARGET_BUFFER_PACKETS {
                self.playing = true;
            } else if self.starved_pops + 1 >= PRIMING_STARVED_POPS && !self.packets.is_empty() {
                // The sender is not going to fill the target window; start
                // with what we have instead of staying silent forever.
                self.playing = true;
            } else {
                self.starved_pops += 1;
                return JitterPop::Starved;
            }
            self.starved_pops = 0;
        }

        if let Some(packet) = self.packets.remove(&next) {
            self.next_seq = Some(next + 1);
            return JitterPop::Packet(packet);
        }

        // A gap: the sequence number we expected never arrived, but later
        // packets prove the stream is still alive.
        if next <= self.highest {
            self.next_seq = Some(next + 1);
            if self.highest.saturating_sub(next) > u64::from(MAX_LOSS_RUN) {
                if let Some(&lowest) = self.packets.keys().next() {
                    self.next_seq = Some(lowest);
                }
            }
            return JitterPop::Lost;
        }

        // Underrun: keep waiting for the next packet at the same position.
        JitterPop::Starved
    }

    /// Number of packets currently queued.
    pub fn buffered(&self) -> usize {
        self.packets.len()
    }

    /// Next sequence number that will be played (wrap-extended), if primed.
    pub fn next_seq(&self) -> Option<u64> {
        self.next_seq
    }

    /// Whether playback has begun.
    pub fn is_playing(&self) -> bool {
        self.playing
    }

    /// Forget everything (stream restart, track removal).
    pub fn reset(&mut self) {
        self.packets.clear();
        self.next_seq = None;
        self.highest = 0;
        self.playing = false;
        self.starved_pops = 0;
        self.too_old = 0;
    }
}

/// Extend a 16-bit sequence number to 64 bits relative to `reference`.
///
/// The difference is computed in wrapping 16-bit arithmetic and read as a
/// signed distance, so `65535 -> 0` advances by one instead of jumping back
/// 65 535 packets.
fn extend_seq(reference: u64, seq: u16) -> u64 {
    let delta = i64::from(seq.wrapping_sub(reference as u16) as i16);
    let extended = reference as i64 + delta;
    extended.max(0) as u64
}

/// Turn the last decoded frame into a linear decay to silence.
///
/// A lost packet must not replay `last` at full volume (that would repeat a
/// syllable) and must not cut to zero (that clicks). The frame is copied with
/// a gain that reaches zero at the end, so the ear hears a short drop.
pub fn fade_to_silence(last: &[f32], out: &mut [f32]) {
    let len = out.len();
    if len == 0 {
        return;
    }
    let tail = last.last().copied().unwrap_or(0.0);
    for (index, slot) in out.iter_mut().enumerate() {
        let gain = 1.0 - index as f32 / len as f32;
        let sample = last.get(index).copied().unwrap_or(tail);
        *slot = if sample.is_finite() {
            sample * gain
        } else {
            0.0
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payload(seq: u16) -> Vec<u8> {
        vec![seq as u8, (seq >> 8) as u8]
    }

    fn seq_of(packet: &[u8]) -> u16 {
        u16::from(packet[0]) | (u16::from(packet[1]) << 8)
    }

    fn prime(buffer: &mut JitterBuffer, seqs: &[u16]) {
        for &seq in seqs {
            assert_eq!(buffer.push(seq, payload(seq)), JitterPush::Accepted);
        }
    }

    fn packet(buffer: &mut JitterBuffer) -> u16 {
        match buffer.pop() {
            JitterPop::Packet(packet) => seq_of(&packet),
            other => panic!("expected a packet, got {other:?}"),
        }
    }

    #[test]
    fn reordered_packets_are_played_in_sequence_order() {
        let mut buffer = JitterBuffer::new();
        prime(&mut buffer, &[2, 0, 1, 4, 3]);
        assert_eq!(packet(&mut buffer), 0);
        assert_eq!(packet(&mut buffer), 1);
        assert_eq!(packet(&mut buffer), 2);
        assert_eq!(packet(&mut buffer), 3);
        assert_eq!(packet(&mut buffer), 4);
        assert_eq!(buffer.pop(), JitterPop::Starved);
    }

    #[test]
    fn sequence_numbers_wrap_from_65535_to_zero() {
        let mut buffer = JitterBuffer::new();
        // Start just before the wrap and deliver out of order across it.
        prime(&mut buffer, &[65_534, 0, 65_535, 1]);
        assert_eq!(packet(&mut buffer), 65_534);
        assert_eq!(packet(&mut buffer), 65_535);
        assert_eq!(packet(&mut buffer), 0);
        assert_eq!(packet(&mut buffer), 1);
    }

    #[test]
    fn duplicates_and_stale_packets_are_dropped() {
        let mut buffer = JitterBuffer::new();
        prime(&mut buffer, &[0, 1, 2]);
        assert_eq!(buffer.buffered(), 3);
        assert_eq!(buffer.push(1, payload(1)), JitterPush::Duplicate);
        assert_eq!(buffer.buffered(), 3);

        assert_eq!(packet(&mut buffer), 0);
        assert_eq!(buffer.push(0, payload(0)), JitterPush::TooOld);
        assert_eq!(buffer.buffered(), 2);
    }

    #[test]
    fn a_lost_packet_is_reported_once_without_panicking() {
        let mut buffer = JitterBuffer::new();
        prime(&mut buffer, &[0, 1, 3, 4, 5]);
        assert_eq!(packet(&mut buffer), 0);
        assert_eq!(packet(&mut buffer), 1);
        assert_eq!(buffer.pop(), JitterPop::Lost);
        assert_eq!(packet(&mut buffer), 3);
        assert_eq!(packet(&mut buffer), 4);
        assert_eq!(packet(&mut buffer), 5);
        assert_eq!(buffer.pop(), JitterPop::Starved);
    }

    #[test]
    fn a_short_burst_starts_after_the_priming_timeout() {
        let mut buffer = JitterBuffer::new();
        prime(&mut buffer, &[7]);
        for _ in 0..(PRIMING_STARVED_POPS - 1) {
            assert_eq!(buffer.pop(), JitterPop::Starved);
        }
        assert_eq!(packet(&mut buffer), 7);
    }

    #[test]
    fn a_huge_gap_jumps_to_the_next_available_packet() {
        let mut buffer = JitterBuffer::new();
        prime(&mut buffer, &[0, 1, 2, 100, 101, 102]);
        assert_eq!(packet(&mut buffer), 0);
        assert_eq!(packet(&mut buffer), 1);
        assert_eq!(packet(&mut buffer), 2);
        assert_eq!(buffer.pop(), JitterPop::Lost);
        assert_eq!(packet(&mut buffer), 100);
        assert_eq!(packet(&mut buffer), 101);
        assert_eq!(packet(&mut buffer), 102);
    }

    #[test]
    fn fade_ends_at_silence_and_ignores_non_finite_values() {
        let last = [0.5f32; CALL_FRAME_SAMPLES];
        let mut out = [1.0f32; CALL_FRAME_SAMPLES];
        fade_to_silence(&last, &mut out);
        assert!((out[0] - 0.5).abs() < 1e-6);
        assert!(out[CALL_FRAME_SAMPLES - 1].abs() < 0.01);
        assert!(out.iter().all(|sample| sample.is_finite()));

        let mut out = [0.0f32; CALL_FRAME_SAMPLES];
        fade_to_silence(&[f32::NAN, f32::INFINITY], &mut out);
        assert!(out.iter().all(|sample| *sample == 0.0));
    }

    #[test]
    fn recovers_after_a_backwards_sequence_jump() {
        let mut buffer = JitterBuffer::new();
        prime(&mut buffer, &[100, 101, 102, 103]);
        assert_eq!(packet(&mut buffer), 100);

        // The sender restarted at 5. The first four packets are still treated
        // as stale; the fifth moves the cursor to the new stream.
        for seq in 5..9 {
            assert_eq!(buffer.push(seq, payload(seq)), JitterPush::TooOld);
        }
        assert_eq!(buffer.push(9, payload(9)), JitterPush::Accepted);
        assert_eq!(packet(&mut buffer), 9);

        // And the buffer keeps accepting the restarted stream.
        assert_eq!(buffer.push(10, payload(10)), JitterPush::Accepted);
        assert_eq!(packet(&mut buffer), 10);
    }

    #[test]
    fn reset_makes_the_buffer_ready_for_a_new_stream() {
        let mut buffer = JitterBuffer::new();
        prime(&mut buffer, &[40, 41, 42]);
        buffer.reset();
        assert_eq!(buffer.buffered(), 0);
        assert!(!buffer.is_playing());
        prime(&mut buffer, &[10, 11, 12]);
        assert_eq!(packet(&mut buffer), 10);
    }
}
