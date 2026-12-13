//! Windows “away from keyboard” detector and the missed-message summary state
//! machine.
//!
//! Only the Win32 idle query is platform-specific; the thresholds and the
//! tracker are pure Rust so the tricky cases (a message arriving while the user
//! is still at the keyboard, the return, a read receipt from the phone) are
//! unit-testable without moving a real mouse.
//!
//! The tracker only starts collecting once the machine has been idle for
//! [`AFK_THRESHOLD_MS`]. Collection stops the moment the user is back
//! ([`RETURN_THRESHOLD_MS`]); the shell stops the 2 s polling thread as soon as
//! `missed == 0`, so an idle desktop costs no CPU.
//!
//! The same Win32 idle query also drives the presence watchdog: a running PC
//! reports `away` after five minutes without input while staying `online` for
//! 0.6.0 peers, and returns to `online` on the next tick after any mouse or
//! keyboard event.

use std::collections::{HashSet, VecDeque};

use messeger_shared::PresenceStatus;

/// No keyboard/mouse input for this long means the user has walked away.
pub const AFK_THRESHOLD_MS: u64 = 45_000;
/// Input this recent means the user is back in front of the screen.
pub const RETURN_THRESHOLD_MS: u64 = 3_000;

/// Default desktop idle window before presence flips to `away` (5 minutes).
pub const DEFAULT_AWAY_AFTER_SECS: u64 = 300;
/// QA can lower the window, but never below a few seconds.
pub const MIN_AWAY_AFTER_SECS: u64 = 3;

/// Parse `MESSEGER_IDLE_AWAY_SECS`. Unset, malformed or too small values fall
/// back to the default so a typo cannot keep a PC permanently “away”.
pub fn away_after_secs(raw: Option<&str>) -> u64 {
    raw.and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|secs| *secs >= MIN_AWAY_AFTER_SECS)
        .unwrap_or(DEFAULT_AWAY_AFTER_SECS)
}

/// Presence for one idle reading. Only the PC ever produces `away`; mobile and
/// PWA report `offline` when hidden and never use this helper.
pub fn presence_for_idle(idle_ms: u64, away_after_ms: u64) -> PresenceStatus {
    if idle_ms >= away_after_ms {
        PresenceStatus::Away
    } else {
        PresenceStatus::Online
    }
}

/// Remembered message ids, so a re-delivered relay row or a reaction update is
/// not counted as another missed message. Small and bounded: only the tail of
/// the AFK window matters.
const SEEN_LIMIT: usize = 64;

/// Idle milliseconds from two 32-bit `GetTickCount` readings.
///
/// `GetTickCount` wraps every ~49.7 days; `wrapping_sub` keeps the difference
/// correct across the `u32::MAX → 0` transition instead of producing a huge
/// value that would never count as “returned”.
pub fn idle_ms_from_ticks(now: u32, last_input: u32) -> u64 {
    now.wrapping_sub(last_input) as u64
}

/// Current system idle time. `None` on non-Windows targets (and when the Win32
/// call fails), which simply disables AFK summaries without affecting badges.
#[cfg(windows)]
pub fn system_idle_ms() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::GetTickCount;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};

    let mut info = LASTINPUTINFO {
        cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    // SAFETY: `info` is a valid, correctly sized LASTINPUTINFO for the whole
    // call and `cbSize` is filled in above.
    let ok = unsafe { GetLastInputInfo(&mut info) };
    if ok == 0 {
        return None;
    }
    // SAFETY: GetTickCount has no preconditions.
    let now = unsafe { GetTickCount() };
    Some(idle_ms_from_ticks(now, info.dwTime))
}

#[cfg(not(windows))]
pub fn system_idle_ms() -> Option<u64> {
    None
}

/// Compact description of what the user missed, produced exactly once when
/// they come back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AfkSummary {
    /// How many fresh messages arrived while the user was away.
    pub count: u32,
    /// How many distinct chats they landed in.
    pub chats: usize,
    /// Chat of the last missed message (the notification click target).
    pub chat_id: Option<String>,
    /// Title of that chat; for a direct chat it is the sender's name.
    pub chat_title: Option<String>,
    /// Whether the last chat is one-to-one (used for “от <имя>”).
    pub direct: bool,
}

#[derive(Default)]
pub struct AfkTracker {
    missed: u32,
    chats: HashSet<String>,
    last_chat: Option<(String, String, bool)>,
    seen: VecDeque<String>,
}

impl AfkTracker {
    /// Account for one incoming message. Returns `true` when the message was
    /// added to the summary, i.e. the caller should make sure the polling
    /// thread is running.
    pub fn note(
        &mut self,
        idle_ms: u64,
        message_id: &str,
        chat_id: &str,
        chat_title: &str,
        direct: bool,
    ) -> bool {
        if idle_ms < AFK_THRESHOLD_MS {
            return false;
        }
        if !self.remember(message_id) {
            return false;
        }
        self.missed += 1;
        self.chats.insert(chat_id.to_string());
        self.last_chat = Some((chat_id.to_string(), chat_title.to_string(), direct));
        true
    }

    #[cfg(test)]
    pub fn missed(&self) -> u32 {
        self.missed
    }

    pub fn has_missed(&self) -> bool {
        self.missed > 0
    }

    /// Decide whether the user has just returned. A summary is handed out only
    /// if there is still something unread, and the state is reset either way —
    /// a stale streak must never resurface later.
    pub fn take_summary(&mut self, idle_ms: u64, unread_total: i64) -> Option<AfkSummary> {
        if self.missed == 0 {
            return None;
        }
        if idle_ms >= RETURN_THRESHOLD_MS {
            return None;
        }
        let summary = if unread_total > 0 {
            let (chat_id, chat_title, direct) = match &self.last_chat {
                Some((id, title, direct)) => (Some(id.clone()), Some(title.clone()), *direct),
                None => (None, None, false),
            };
            Some(AfkSummary {
                count: self.missed,
                chats: self.chats.len(),
                chat_id,
                chat_title,
                direct,
            })
        } else {
            None
        };
        self.reset();
        summary
    }

    /// The user focused the window or read everything elsewhere: drop the
    /// pending summary so a late return cannot produce a false reminder.
    pub fn reset(&mut self) {
        self.missed = 0;
        self.chats.clear();
        self.last_chat = None;
        self.seen.clear();
    }

    fn remember(&mut self, message_id: &str) -> bool {
        if self.seen.iter().any(|seen| seen == message_id) {
            return false;
        }
        if self.seen.len() >= SEEN_LIMIT {
            self.seen.pop_front();
        }
        self.seen.push_back(message_id.to_string());
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_uses_wrapping_tick_arithmetic() {
        assert_eq!(idle_ms_from_ticks(10_000, 9_500), 500);
        // Wrap exactly at the 49.7-day boundary.
        assert_eq!(idle_ms_from_ticks(0, u32::MAX), 1);
        // A last-input stamp from before the wrap.
        assert_eq!(idle_ms_from_ticks(100, u32::MAX - 50), 151);
    }

    #[test]
    fn presence_flips_to_away_at_the_threshold_and_back() {
        let away_after = DEFAULT_AWAY_AFTER_SECS * 1_000;
        assert_eq!(presence_for_idle(0, away_after), PresenceStatus::Online);
        assert_eq!(
            presence_for_idle(away_after - 1, away_after),
            PresenceStatus::Online
        );
        assert_eq!(
            presence_for_idle(away_after, away_after),
            PresenceStatus::Away
        );
        assert_eq!(
            presence_for_idle(away_after + 30_000, away_after),
            PresenceStatus::Away
        );
        // The next reading after real input returns to online.
        assert_eq!(presence_for_idle(10, away_after), PresenceStatus::Online);
    }

    #[test]
    fn the_away_window_is_configurable_but_bounded() {
        assert_eq!(away_after_secs(None), DEFAULT_AWAY_AFTER_SECS);
        assert_eq!(away_after_secs(Some("8")), 8);
        assert_eq!(away_after_secs(Some(" 120 ")), 120);
        assert_eq!(away_after_secs(Some("0")), DEFAULT_AWAY_AFTER_SECS);
        assert_eq!(away_after_secs(Some("2")), DEFAULT_AWAY_AFTER_SECS);
        assert_eq!(away_after_secs(Some("nope")), DEFAULT_AWAY_AFTER_SECS);
    }

    #[test]
    fn messages_while_active_are_not_counted() {
        let mut tracker = AfkTracker::default();
        assert!(!tracker.note(AFK_THRESHOLD_MS - 1, "m1", "c1", "Аня", true));
        assert_eq!(tracker.missed(), 0);
        assert!(!tracker.has_missed());
    }

    #[test]
    fn messages_while_away_accumulate_and_return_yields_one_summary() {
        let mut tracker = AfkTracker::default();
        assert!(tracker.note(AFK_THRESHOLD_MS, "m1", "c1", "Аня", true));
        assert!(tracker.note(AFK_THRESHOLD_MS + 5_000, "m2", "c1", "Аня", true));
        assert!(tracker.note(90_000, "m3", "c2", "Работа", false));
        assert_eq!(tracker.missed(), 3);

        // Still away: no summary yet, streak preserved.
        assert_eq!(tracker.take_summary(AFK_THRESHOLD_MS, 3), None);
        assert_eq!(tracker.missed(), 3);

        let summary = tracker
            .take_summary(RETURN_THRESHOLD_MS - 1, 3)
            .expect("user returned with unread messages");
        assert_eq!(summary.count, 3);
        assert_eq!(summary.chats, 2);
        assert_eq!(summary.chat_id.as_deref(), Some("c2"));
        assert_eq!(summary.chat_title.as_deref(), Some("Работа"));
        assert!(!summary.direct);

        // Exactly one summary: the state is empty afterwards.
        assert!(!tracker.has_missed());
        assert_eq!(tracker.take_summary(0, 3), None);
    }

    #[test]
    fn a_single_direct_chat_keeps_the_sender_name() {
        let mut tracker = AfkTracker::default();
        tracker.note(AFK_THRESHOLD_MS, "m1", "c1", "Аня", true);
        let summary = tracker.take_summary(0, 1).expect("summary");
        assert!(summary.direct);
        assert_eq!(summary.chats, 1);
        assert_eq!(summary.chat_title.as_deref(), Some("Аня"));
    }

    #[test]
    fn focusing_the_window_cancels_the_summary() {
        let mut tracker = AfkTracker::default();
        tracker.note(AFK_THRESHOLD_MS, "m1", "c1", "Аня", true);
        tracker.reset();
        assert!(!tracker.has_missed());
        assert_eq!(tracker.take_summary(0, 1), None);
    }

    #[test]
    fn reading_everything_elsewhere_cancels_the_summary() {
        let mut tracker = AfkTracker::default();
        tracker.note(AFK_THRESHOLD_MS, "m1", "c1", "Аня", true);
        // The phone read it: unread is zero by the time the user is back.
        assert_eq!(tracker.take_summary(0, 0), None);
        assert!(!tracker.has_missed());
    }

    #[test]
    fn duplicate_deliveries_are_not_counted_twice() {
        let mut tracker = AfkTracker::default();
        assert!(tracker.note(AFK_THRESHOLD_MS, "m1", "c1", "Аня", true));
        assert!(!tracker.note(AFK_THRESHOLD_MS + 1_000, "m1", "c1", "Аня", true));
        assert_eq!(tracker.missed(), 1);
    }

    #[test]
    fn the_seen_ring_is_bounded() {
        let mut tracker = AfkTracker::default();
        for index in 0..(SEEN_LIMIT + 10) {
            tracker.note(AFK_THRESHOLD_MS, &format!("m{index}"), "c1", "Аня", true);
        }
        assert_eq!(tracker.missed(), (SEEN_LIMIT + 10) as u32);
        // The very first id has rolled out of the ring and may be seen again.
        assert!(tracker.note(AFK_THRESHOLD_MS, "m0", "c1", "Аня", true));
    }
}
