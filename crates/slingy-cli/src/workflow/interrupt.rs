//! This CLI processes one command. While we own the session marker, let the
//! supervising thread collect the worker instead of abandoning the marker on
//! Ctrl-C, hangup or termination. Restore normal behaviour before prompting.
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
use signal_hook::flag;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

pub(crate) struct Interrupt {
    pub(crate) cancelled: Arc<AtomicBool>,
    default: Arc<AtomicBool>,
}

impl Interrupt {
    pub(crate) fn install() -> Result<Self, &'static str> {
        let interrupt = Self {
            cancelled: Arc::new(AtomicBool::new(false)),
            default: Arc::new(AtomicBool::new(true)),
        };
        for signal in [SIGINT, SIGHUP, SIGTERM] {
            flag::register_conditional_default(signal, interrupt.default.clone())
                .and_then(|_| flag::register(signal, interrupt.cancelled.clone()))
                .map_err(|_| "Cannot arrange cancellation for this run")?;
        }
        interrupt.default.store(false, Ordering::SeqCst);
        Ok(interrupt)
    }

    pub(super) fn resume_default(&self) {
        self.default.store(true, Ordering::SeqCst);
    }
}

impl Drop for Interrupt {
    fn drop(&mut self) {
        self.resume_default();
    }
}
