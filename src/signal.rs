use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

/// Locks a mutex even if another thread panicked while holding it. All data
/// behind the locks of this crate stays valid at every step.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Wakes one waiting thread. A signal sent before the wait is not lost.
#[derive(Debug, Default)]
pub(crate) struct Signal {
    raised: Mutex<bool>,
    changed: Condvar,
}

impl Signal {
    pub(crate) fn raise(&self) {
        *lock(&self.raised) = true;
        self.changed.notify_one();
    }

    pub(crate) fn wait(&self) {
        let mut raised = self
            .changed
            .wait_while(lock(&self.raised), |raised| !*raised)
            .unwrap_or_else(PoisonError::into_inner);
        *raised = false;
    }

    pub(crate) fn wait_timeout(&self, timeout: Duration) {
        let (mut raised, _) = self
            .changed
            .wait_timeout_while(lock(&self.raised), timeout, |raised| !*raised)
            .unwrap_or_else(PoisonError::into_inner);
        *raised = false;
    }
}
