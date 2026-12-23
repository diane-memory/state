//! `Mutex` and `RwLock` that outlive a panic. With the standard ones a panic while a lock is held
//! makes every later `lock()` fail, so one bad request would silence the whole daemon: hooks
//! answer nothing and locked files become editable. Here the next caller gets the lock and goes
//! on. Same calls as the standard types (`lock()` never returns an error).

use std::convert::Infallible;
use std::sync::{MutexGuard, PoisonError, RwLockReadGuard, RwLockWriteGuard, TryLockError};

#[derive(Default)]
pub struct Mutex<T>(std::sync::Mutex<T>);

impl<T> Mutex<T> {
    pub const fn new(t: T) -> Self {
        Mutex(std::sync::Mutex::new(t))
    }
    pub fn lock(&self) -> Result<MutexGuard<'_, T>, Infallible> {
        Ok(self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }
    /// None while another thread holds it.
    pub fn try_lock(&self) -> Option<MutexGuard<'_, T>> {
        match self.0.try_lock() {
            Ok(g) => Some(g),
            Err(TryLockError::Poisoned(e)) => Some(e.into_inner()),
            Err(TryLockError::WouldBlock) => None,
        }
    }
}

#[derive(Default)]
pub struct RwLock<T>(std::sync::RwLock<T>);

impl<T> RwLock<T> {
    pub const fn new(t: T) -> Self {
        RwLock(std::sync::RwLock::new(t))
    }
    pub fn read(&self) -> Result<RwLockReadGuard<'_, T>, Infallible> {
        Ok(self.0.read().unwrap_or_else(PoisonError::into_inner))
    }
    pub fn write(&self) -> Result<RwLockWriteGuard<'_, T>, Infallible> {
        Ok(self.0.write().unwrap_or_else(PoisonError::into_inner))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_panic_under_the_lock_does_not_take_it_away() {
        let (m, l) = (super::Mutex::new(1), super::RwLock::new(1));
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _g = (m.lock().unwrap(), l.write().unwrap());
            panic!("a bad request");
        }));
        assert!(r.is_err());
        assert_eq!((*m.lock().unwrap(), *l.read().unwrap()), (1, 1));
    }
}
