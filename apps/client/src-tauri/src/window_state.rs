//! Pure window-lifecycle policy for the Windows “cold tray”.
//!
//! The WebView can be destroyed while the Rust core (engine, WebSocket, SQLite)
//! keeps running. Keeping the decisions here — and not in the Tauri event
//! handlers — makes them unit-testable without a window server and keeps the
//! shell code a thin translation of these rules.
//!
//! Rules:
//! * a close request hides the window while “close to tray” is on;
//! * the window is really destroyed only in cold-tray mode **and** outside a
//!   call — a live WebRTC call needs its WebView;
//! * the process never exits on `ExitRequested` unless the user chose “Выйти”
//!   in the tray menu;
//! * events that only make sense in a live UI (an incoming call, a chat to
//!   open) are buffered until the recreated frontend asks for them exactly once.
//!
//! Only `PendingWakeup` exists on mobile/web; the window rules are desktop-only
//! and would otherwise be flagged as dead code there.
#![cfg_attr(not(desktop), allow(dead_code))]

use std::sync::Mutex;

/// What the close button should do to the main window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseAction {
    /// Unload the WebView (`WebviewWindow::destroy`); Rust keeps running.
    DestroyWindow,
    /// Keep the WebView alive (`WebviewWindow::hide`).
    HideWindow,
}

impl CloseAction {
    /// Whether the hidden `toast` overlay is unloaded together with the main
    /// WebView. One live WebView2 window keeps the whole `msedgewebview2.exe`
    /// renderer set resident (~100–200 MB), which is exactly the footprint the
    /// cold tray is meant to avoid, so a real destroy takes the overlay too.
    /// Hiding keeps it warm: the main WebView (and its call) is still there.
    pub fn unloads_overlay(self) -> bool {
        matches!(self, CloseAction::DestroyWindow)
    }
}

/// Cold tray is allowed only outside an active call: destroying the WebView
/// would tear down WebRTC and drop the call.
pub fn close_action(cold_tray: bool, call_active: bool) -> CloseAction {
    if cold_tray && !call_active {
        CloseAction::DestroyWindow
    } else {
        CloseAction::HideWindow
    }
}

/// Whether the window event handler may swallow a `CloseRequested`.
///
/// Swallowing a close while `app.exit()` is running leaves the hidden window
/// alive, the event loop unfinished and the tray icon on screen — the “Выйти”
/// zombie. Only the main window of a *running* app may be intercepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseDecision {
    /// Hide/destroy the main window instead of closing it (tray mode).
    Intercept,
    /// Let the close through: a quit is in progress or this is a helper window.
    PassThrough,
}

pub fn close_decision(window_is_main: bool, quitting: bool) -> CloseDecision {
    if window_is_main && !quitting {
        CloseDecision::Intercept
    } else {
        CloseDecision::PassThrough
    }
}

/// What an `ExitRequested` run event should do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitAction {
    /// Swallow the request: closing the last WebView must not kill the engine.
    PreventExit,
    /// Let the process finish (the tray “Выйти” item sets the explicit flag).
    AllowExit,
}

pub fn exit_action(explicit_quit: bool) -> ExitAction {
    if explicit_quit {
        ExitAction::AllowExit
    } else {
        ExitAction::PreventExit
    }
}

/// Queue of frontend events produced while the main window did not exist.
///
/// The UI is gone in cold-tray mode, so an incoming call would otherwise be
/// lost between the engine event and the next mount. The queue hands every
/// event to the new frontend exactly once.
#[derive(Default)]
pub struct PendingWakeup {
    events: Mutex<Vec<serde_json::Value>>,
}

impl PendingWakeup {
    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<serde_json::Value>> {
        self.events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Store one frontend event (an engine event or an open-chat request).
    pub fn push(&self, event: serde_json::Value) {
        self.lock().push(event);
    }

    /// Store an “open this chat” request.
    pub fn push_open_chat(&self, chat_id: &str) {
        self.push(serde_json::json!({
            "type": "open_chat",
            "data": { "chat_id": chat_id },
        }));
    }

    /// Store an accept/decline pressed on a notification while the UI was gone.
    /// The recreated frontend replays it through the same handler as the corner
    /// card, so the call room changes state even if the browser was unloaded.
    pub fn push_call_action(&self, call_id: &str, chat_id: &str, action: &str) {
        self.push(serde_json::json!({
            "type": "desktop_toast_call_action",
            "data": { "call_id": call_id, "chat_id": chat_id, "action": action },
        }));
    }

    /// Hand out everything exactly once; the queue is empty afterwards.
    pub fn drain(&self) -> Vec<serde_json::Value> {
        std::mem::take(&mut *self.lock())
    }

    pub fn len(&self) -> usize {
        self.lock().len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn close_without_a_call_destroys_the_webview_in_cold_tray() {
        assert_eq!(close_action(true, false), CloseAction::DestroyWindow);
    }

    #[test]
    fn only_a_real_destroy_unloads_the_toast_overlay() {
        // Cold tray: both WebViews go, so no renderer process stays behind.
        assert!(close_action(true, false).unloads_overlay());
        // During a call the WebView is hidden, and the overlay stays warm.
        assert!(!close_action(true, true).unloads_overlay());
        assert!(!close_action(false, false).unloads_overlay());
    }

    #[test]
    fn close_during_a_call_always_keeps_the_webview() {
        assert_eq!(close_action(true, true), CloseAction::HideWindow);
    }

    #[test]
    fn close_with_cold_tray_off_keeps_the_webview() {
        assert_eq!(close_action(false, false), CloseAction::HideWindow);
        assert_eq!(close_action(false, true), CloseAction::HideWindow);
    }

    #[test]
    fn exit_is_prevented_until_the_tray_quit_item_is_used() {
        assert_eq!(exit_action(false), ExitAction::PreventExit);
        assert_eq!(exit_action(true), ExitAction::AllowExit);
    }

    #[test]
    fn a_running_main_window_intercepts_its_close() {
        assert_eq!(close_decision(true, false), CloseDecision::Intercept);
    }

    #[test]
    fn a_quit_in_progress_never_intercepts_a_close() {
        // `IS_QUITTING` is set before `app.exit(0)`: a second prevent_close()
        // here would cancel the exit and leave the zombie process + tray icon.
        assert_eq!(close_decision(true, true), CloseDecision::PassThrough);
    }

    #[test]
    fn helper_windows_always_close() {
        assert_eq!(close_decision(false, false), CloseDecision::PassThrough);
        assert_eq!(close_decision(false, true), CloseDecision::PassThrough);
    }

    #[test]
    fn wakeup_buffer_survives_a_missing_window_and_drains_once() {
        let queue = PendingWakeup::default();
        assert_eq!(queue.len(), 0);

        // The window is gone: an incoming call and a notification-click chat
        // are both produced without any UI listening.
        queue.push(json!({
            "type": "call_incoming",
            "data": { "call": { "call_id": "call-1", "chat_id": "chat-1" } },
        }));
        queue.push_open_chat("chat-2");
        assert_eq!(queue.len(), 2);

        // The recreated window asks for pending work: it gets both events…
        let first = queue.drain();
        assert_eq!(first.len(), 2);
        assert_eq!(first[0]["type"], "call_incoming");
        assert_eq!(first[1]["type"], "open_chat");
        assert_eq!(first[1]["data"]["chat_id"], "chat-2");

        // …and a second mount must not see them again.
        assert!(queue.drain().is_empty());
        assert_eq!(queue.len(), 0);
    }

    #[test]
    fn multiple_calls_are_all_buffered_in_order() {
        let queue = PendingWakeup::default();
        queue.push(json!({ "type": "call_incoming", "data": { "n": 1 } }));
        queue.push(json!({ "type": "call_incoming", "data": { "n": 2 } }));
        let events = queue.drain();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0]["data"]["n"], 1);
        assert_eq!(events[1]["data"]["n"], 2);
    }
}
