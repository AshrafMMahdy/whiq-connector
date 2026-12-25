//! What the window shows, and what it asks the link to do.

use crate::config::AllowedApp;
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

#[derive(Default, Clone)]
pub struct View {
    pub platform: String,
    pub linked: bool,
    pub email: String,
    /// The link's state in words ("Connected", "Reconnecting: …", "Not linked").
    pub status: String,
    pub connected: bool,
    /// The pairing code to type on the platform's page, while linking.
    pub code: Option<String>,
    /// The page to type it on.
    pub code_page: String,
    /// The channels an agent has open now: while any is, an agent is working on this computer.
    pub working: BTreeSet<String>,
    /// The app the agent last acted in (its name), for the working bar.
    pub acting_in: String,
    /// Several of the person's computers are connected and none is chosen: "Use this computer?".
    pub ask: bool,
    pub always: Vec<AllowedApp>,
    pub start_with_windows: bool,
    /// The last thing that went wrong, in words, until the next change.
    pub problem: String,
    /// A platform the chat's "Open the connector" asked to link to: the window asks the person first (handoff.rs).
    pub offer: Option<String>,
    /// The code is typed in the chat's "Link your computer" card (no page is opened for it).
    pub code_in_chat: bool,
    /// Counts the times the window was asked to come to the front (the chat's link reached it).
    pub raise: u64,
}

pub enum Cmd {
    Link(String),
    /// The chat's link handed over a platform's address (checked again here: it came from outside the window).
    Offer(String),
    /// The platform the person saw on the card and pressed Link for: taken only while it is still the card's (a newer link handed over
    /// meanwhile replaces the card, and the press is not carried over to it).
    AcceptOffer(String),
    DeclineOffer,
    CancelLink,
    OpenCodePage,
    Stop,
    Choose,
    Unlink,
    RemoveAlways(String),
    StartWithWindows(bool),
    ReconnectNow,
}

/// The view, shared with the window; `repaint` wakes the window when the link changes it.
#[derive(Clone)]
pub struct Shared {
    pub view: Arc<Mutex<View>>,
    pub repaint: Arc<Mutex<Option<Box<dyn Fn() + Send + Sync>>>>,
}

impl Shared {
    pub fn new(v: View) -> Shared {
        Shared {
            view: Arc::new(Mutex::new(v)),
            repaint: Arc::new(Mutex::new(None)),
        }
    }
    pub fn update(&self, f: impl FnOnce(&mut View)) {
        if let Ok(mut v) = self.view.lock() {
            f(&mut v);
        }
        if let Ok(r) = self.repaint.lock() {
            if let Some(r) = r.as_ref() {
                r();
            }
        }
    }
    pub fn get(&self) -> View {
        self.view.lock().map(|v| v.clone()).unwrap_or_default()
    }
}
