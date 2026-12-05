//! Per-sender reassembly of chunked reliable messages, keyed by
//! msgId. One Reassembler per peer link (a rebuilt link restarts its
//! msgId counter, so the reassembler must be recreated with it).

use std::collections::HashMap;

use super::framing::{Frame, MAX_RELIABLE_MESSAGE};
use crate::platform::warn;

/// Incomplete messages are dropped after this long.
pub const REASSEMBLY_TIMEOUT_MS: f64 = 30_000.0;
/// Incomplete messages kept per peer; their chunks together stay
/// within MAX_RELIABLE_MESSAGE (as the Go, Swift and TS clients do).
pub const MAX_INFLIGHT_MESSAGES: usize = 32;

struct Entry {
    total: u32,
    chunks: Vec<Option<Vec<u8>>>,
    received: u32,
    bytes: usize,
    started_at_ms: f64,
}

#[derive(Default)]
pub struct Reassembler {
    inflight: HashMap<u32, Entry>,
    inflight_bytes: usize,
}

impl Reassembler {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed one frame; returns the full message when it completes.
    /// `now_ms` is any monotonic-enough millisecond clock (used only
    /// for the 30 s incomplete-message timeout).
    pub fn push(&mut self, frame: &Frame<'_>, now_ms: f64) -> Option<Vec<u8>> {
        self.prune(now_ms);
        if self
            .inflight
            .get(&frame.msg_id)
            .is_some_and(|entry| entry.total != frame.total)
        {
            // msgId reuse with different geometry: a new message.
            self.remove(frame.msg_id);
        }
        let room = MAX_RELIABLE_MESSAGE - self.inflight_bytes;
        if !self.inflight.contains_key(&frame.msg_id) {
            // A new message reserves a slot per chunk: only while few
            // are incomplete and their chunks leave room for this one.
            if self.inflight.len() >= MAX_INFLIGHT_MESSAGES || frame.payload.len() > room {
                warn(&format!(
                    "dropping a chunk of reliable message {}: {} incomplete, {} bytes held",
                    frame.msg_id,
                    self.inflight.len(),
                    self.inflight_bytes
                ));
                return None;
            }
            self.inflight.insert(
                frame.msg_id,
                Entry {
                    total: frame.total,
                    chunks: (0..frame.total).map(|_| None).collect(),
                    received: 0,
                    bytes: 0,
                    started_at_ms: now_ms,
                },
            );
        }
        let entry = self.inflight.get_mut(&frame.msg_id).expect("entry present");
        let slot = &mut entry.chunks[frame.seq as usize];
        if slot.is_none() {
            if frame.payload.len() > room {
                warn(&format!(
                    "dropping reliable message {}: more than {MAX_RELIABLE_MESSAGE} bytes held",
                    frame.msg_id
                ));
                self.remove(frame.msg_id);
                return None;
            }
            *slot = Some(frame.payload.to_vec());
            entry.received += 1;
            entry.bytes += frame.payload.len();
            self.inflight_bytes += frame.payload.len();
        }
        if entry.received < entry.total {
            return None;
        }
        let entry = self.remove(frame.msg_id).expect("entry present");
        let mut out = Vec::with_capacity(entry.bytes);
        for chunk in entry.chunks {
            out.extend_from_slice(&chunk.expect("all chunks received"));
        }
        Some(out)
    }

    fn remove(&mut self, msg_id: u32) -> Option<Entry> {
        let entry = self.inflight.remove(&msg_id)?;
        self.inflight_bytes -= entry.bytes;
        Some(entry)
    }

    fn prune(&mut self, now_ms: f64) {
        let mut freed = 0;
        self.inflight.retain(|msg_id, entry| {
            let keep = now_ms - entry.started_at_ms <= REASSEMBLY_TIMEOUT_MS;
            if !keep {
                warn(&format!(
                    "dropping incomplete reliable message {msg_id} (timeout)"
                ));
                freed += entry.bytes;
            }
            keep
        });
        self.inflight_bytes -= freed;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::framing::{make_frame, parse_frame};

    fn push(r: &mut Reassembler, bytes: &[u8], now: f64) -> Option<Vec<u8>> {
        let frame = parse_frame(bytes).unwrap();
        r.push(&frame, now)
    }

    #[test]
    fn single_frame_message() {
        let mut r = Reassembler::new();
        let out = push(&mut r, &make_frame(0, 0, 1, b"hi"), 0.0).unwrap();
        assert_eq!(out, b"hi");
    }

    #[test]
    fn out_of_order_and_duplicates() {
        let mut r = Reassembler::new();
        assert!(push(&mut r, &make_frame(5, 2, 3, b"c"), 0.0).is_none());
        assert!(push(&mut r, &make_frame(5, 0, 3, b"a"), 1.0).is_none());
        // duplicate seq is ignored
        assert!(push(&mut r, &make_frame(5, 0, 3, b"X"), 2.0).is_none());
        let out = push(&mut r, &make_frame(5, 1, 3, b"b"), 3.0).unwrap();
        assert_eq!(out, b"abc");
    }

    #[test]
    fn interleaved_messages() {
        let mut r = Reassembler::new();
        assert!(push(&mut r, &make_frame(1, 0, 2, b"a"), 0.0).is_none());
        assert!(push(&mut r, &make_frame(2, 0, 2, b"x"), 0.0).is_none());
        assert_eq!(push(&mut r, &make_frame(2, 1, 2, b"y"), 0.0).unwrap(), b"xy");
        assert_eq!(push(&mut r, &make_frame(1, 1, 2, b"b"), 0.0).unwrap(), b"ab");
    }

    #[test]
    fn msg_id_reuse_with_new_geometry_restarts() {
        let mut r = Reassembler::new();
        assert!(push(&mut r, &make_frame(9, 0, 3, b"a"), 0.0).is_none());
        // Same msgId, different total: treated as a fresh message.
        assert!(push(&mut r, &make_frame(9, 0, 2, b"x"), 1.0).is_none());
        assert_eq!(push(&mut r, &make_frame(9, 1, 2, b"y"), 2.0).unwrap(), b"xy");
    }

    #[test]
    fn incomplete_times_out() {
        let mut r = Reassembler::new();
        assert!(push(&mut r, &make_frame(3, 0, 2, b"a"), 0.0).is_none());
        // Past the 30 s window the half-built message is pruned, so
        // the second chunk starts a new (incomplete) entry.
        assert!(push(&mut r, &make_frame(3, 1, 2, b"b"), 40_000.0).is_none());
        assert!(push(&mut r, &make_frame(3, 0, 2, b"a"), 40_001.0).is_some());
    }

    #[test]
    fn incomplete_messages_are_capped() {
        let mut r = Reassembler::new();
        assert!(push(&mut r, &make_frame(0, 0, 2, b"a"), 0.0).is_none());
        for id in 1..MAX_INFLIGHT_MESSAGES as u32 {
            assert!(push(&mut r, &make_frame(id, 0, 4096, b"a"), 0.0).is_none());
        }
        // A further new message is refused, not given 4096 more slots.
        assert!(push(&mut r, &make_frame(1000, 0, 4096, b"a"), 0.0).is_none());
        assert!(!r.inflight.contains_key(&1000));
        // A message under way still completes, and its place is free again.
        assert_eq!(push(&mut r, &make_frame(0, 1, 2, b"b"), 0.0).unwrap(), b"ab");
        assert_eq!(push(&mut r, &make_frame(1000, 0, 1, b"c"), 0.0).unwrap(), b"c");
    }

    #[test]
    fn bytes_held_are_capped() {
        let mut r = Reassembler::new();
        let chunk = vec![0u8; 60 * 1024];
        let fit = MAX_RELIABLE_MESSAGE / chunk.len();
        for seq in 0..fit as u32 {
            assert!(push(&mut r, &make_frame(1, seq, 4096, &chunk), 0.0).is_none());
        }
        assert_eq!(r.inflight_bytes, fit * chunk.len());
        // One chunk more than 16 MiB held drops the message it belongs to.
        assert!(push(&mut r, &make_frame(1, fit as u32, 4096, &chunk), 0.0).is_none());
        assert!(r.inflight.is_empty());
        assert_eq!(r.inflight_bytes, 0);
    }

    #[test]
    fn timeouts_free_their_bytes() {
        let mut r = Reassembler::new();
        assert!(push(&mut r, &make_frame(3, 0, 2, b"abc"), 0.0).is_none());
        assert_eq!(r.inflight_bytes, 3);
        assert!(push(&mut r, &make_frame(4, 0, 1, b""), 40_000.0).is_some());
        assert_eq!(r.inflight_bytes, 0);
    }

    #[test]
    fn zero_byte_message() {
        let mut r = Reassembler::new();
        let out = push(&mut r, &make_frame(0, 0, 1, b""), 0.0).unwrap();
        assert!(out.is_empty());
    }
}
