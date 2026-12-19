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
}

pub enum Cmd {
    Link(String),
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
        Shared { view: Arc::new(Mutex::new(v)), repaint: Arc::new(Mutex::new(None)) }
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
