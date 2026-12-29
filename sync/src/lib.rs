//! Mutex locking that keeps working after a thread panicked while holding
//! the lock.
//!
//! `Mutex::lock` fails once the lock is poisoned, and `.lock().unwrap()`
//! turns one panicked worker into a crash of every later caller. The app's
//! shared state is plain data that stays readable, so callers take it anyway.

use std::sync::{Mutex, MutexGuard, PoisonError};

/// [`Mutex::lock`] that ignores poisoning.
pub trait LockExt<T: ?Sized> {
    /// Locks the mutex, also when a thread panicked while holding it.
    ///
    /// ```
    /// use std::sync::Mutex;
    /// use korupsi_sync::LockExt;
    ///
    /// let count = Mutex::new(1);
    /// *count.locked() += 1;
    /// assert_eq!(*count.locked(), 2);
    /// ```
    fn locked(&self) -> MutexGuard<'_, T>;
}

impl<T: ?Sized> LockExt<T> for Mutex<T> {
    fn locked(&self) -> MutexGuard<'_, T> {
        self.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn locked_returns_the_data_after_a_holder_panicked() {
        let shared = Arc::new(Mutex::new(vec![1]));
        let held = Arc::clone(&shared);
        let _ = std::thread::spawn(move || {
            let _guard = held.lock();
            panic!("worker failed");
        })
        .join();
        assert!(shared.is_poisoned());
        assert_eq!(*shared.locked(), [1]);
    }
}
