//! A dashboard can run multiple commands in one process. Install the
//! process-wide default action once and retire each command's flag on drop.
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
use signal_hook::{SigId, flag, low_level};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

pub(crate) struct Interrupt {
    pub(crate) cancelled: Arc<AtomicBool>,
    default: &'static AtomicBool,
    handlers: Vec<SigId>,
    _owner: MutexGuard<'static, ()>,
}

const SIGNALS: [i32; 3] = [SIGINT, SIGHUP, SIGTERM];
const FAILED: &str = "Cannot arrange cancellation for this run";

impl Interrupt {
    pub(crate) fn install() -> Result<Self, &'static str> {
        static OWNER: Mutex<()> = Mutex::new(());
        static DEFAULT: OnceLock<Result<Arc<AtomicBool>, &'static str>> = OnceLock::new();
        let owner = OWNER.try_lock().map_err(|_| FAILED)?;
        let default = DEFAULT
            .get_or_init(|| {
                let default = Arc::new(AtomicBool::new(true));
                for signal in SIGNALS {
                    flag::register_conditional_default(signal, default.clone())
                        .map_err(|_| FAILED)?;
                }
                Ok(default)
            })
            .as_ref()
            .map_err(|_| FAILED)?;
        let mut interrupt = Self {
            cancelled: Arc::new(AtomicBool::new(false)),
            default,
            handlers: Vec::with_capacity(SIGNALS.len()),
            _owner: owner,
        };
        for signal in SIGNALS {
            let id = flag::register(signal, interrupt.cancelled.clone()).map_err(|_| FAILED)?;
            interrupt.handlers.push(id);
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
        for id in self.handlers.drain(..) {
            low_level::unregister(id);
        }
    }
}

#[test]
fn separate_operations_can_each_collect_an_interrupted_worker() {
    // Never signal the test harness or a real terminal. Exercise three
    // successive commands in a dedicated copy of this one test.
    const CHILD: &str = "SLINGY_TEST_INTERRUPT_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "workflow::interrupt::separate_operations_can_each_collect_an_interrupted_worker",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
        return;
    }
    for signal in SIGNALS {
        let interrupt = Interrupt::install().unwrap();
        assert!(Interrupt::install().is_err());
        assert!(!interrupt.cancelled.load(Ordering::Acquire));
        low_level::raise(signal).unwrap();
        assert!(interrupt.cancelled.load(Ordering::Acquire));
    }
}
