//! Poison-tolerant locking.
//!
//! A worker thread that panics poisons its mutex, and the old code reacted in
//! three different ways: some call sites recovered (`unwrap_or_else`), others
//! silently skipped the update (`.ok()`), and one returned an error. Skipping
//! was the worst of the three: a subagent approval or a status update vanished
//! without a trace. Every guarded value here is either whole-value assigned or
//! field-updated, so recovering the contents is safe, and recovery is what
//! keeps the REPL alive after a worker panics.

use std::sync::{Mutex, MutexGuard, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

/// Locks `mutex`, recovering the data when a previous holder panicked.
pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Reads `lock`, recovering the data when a writer panicked.
pub fn read<T>(lock: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(PoisonError::into_inner)
}

/// Writes `lock`, recovering the data when a previous writer panicked.
pub fn write<T>(lock: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    lock.write().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn a_poisoned_mutex_still_yields_its_data() {
        let mutex = Arc::new(Mutex::new(7));
        let poisoner = Arc::clone(&mutex);
        // Panicking while holding the lock is what poisons it.
        let _ = std::thread::spawn(move || {
            let mut guard = lock(&poisoner);
            *guard += 1;
            panic!("worker died holding the lock");
        })
        .join();
        assert!(mutex.is_poisoned());
        assert_eq!(*lock(&mutex), 8);
    }

    #[test]
    fn a_poisoned_rwlock_still_yields_its_data() {
        let lockable = Arc::new(RwLock::new(String::from("kept")));
        let poisoner = Arc::clone(&lockable);
        let _ = std::thread::spawn(move || {
            let mut guard = write(&poisoner);
            guard.push('!');
            panic!("worker died holding the write lock");
        })
        .join();
        assert_eq!(*read(&lockable), "kept!");
    }
}
