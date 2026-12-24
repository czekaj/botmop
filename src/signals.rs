//! Closing the window, Ctrl-C and a shutdown end Botmop at once. While it moves
//! someone's files, they only ask it to end once those have arrived.
use signal_hook::{
    consts::{SIGHUP, SIGINT, SIGTERM},
    flag,
};
use std::{
    os::unix::process::CommandExt,
    process::Command,
    sync::{Arc, Mutex, OnceLock, PoisonError, atomic::AtomicBool, atomic::Ordering::SeqCst},
};

#[derive(Default)]
struct Watch {
    /// Whether a signal may end the program.
    free: Arc<AtomicBool>,
    asked: Arc<AtomicBool>,
    holds: Mutex<usize>,
}
static WATCH: OnceLock<Watch> = OnceLock::new();

/// Until this goes, a signal doesn't end the program.
pub struct Hold(());
pub fn hold() -> Hold {
    let watch = WATCH.get_or_init(|| {
        let watch = Watch::default();
        for signal in [SIGHUP, SIGINT, SIGTERM] {
            // Without these, a signal ends the program as it always did.
            flag::register_conditional_default(signal, watch.free.clone()).ok();
            flag::register(signal, watch.asked.clone()).ok();
        }
        watch
    });
    let mut holds = watch.holds.lock().unwrap_or_else(PoisonError::into_inner);
    *holds += 1;
    watch.free.store(false, SeqCst);
    Hold(())
}
impl Drop for Hold {
    fn drop(&mut self) {
        let Some(watch) = WATCH.get() else { return };
        let mut holds = watch.holds.lock().unwrap_or_else(PoisonError::into_inner);
        *holds -= 1;
        watch.free.store(*holds == 0, SeqCst);
    }
}
/// Whether a signal came that the program still has to follow.
pub fn asked() -> bool {
    WATCH.get().is_some_and(|w| w.asked.load(SeqCst))
}

/// Let a program that Botmop starts finish when the window closes or someone
/// presses Ctrl-C. Git must not stop halfway through a move.
pub(crate) fn apart(c: &mut Command) -> &mut Command {
    c.process_group(0)
}
