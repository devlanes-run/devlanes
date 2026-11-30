//! A high-resolution waitable timer: it fires within about a millisecond
//! of its due time, where a sleep of the system's default 15.6 ms tick
//! would not, without raising that tick for the whole system as
//! `timeBeginPeriod` does.

use std::io;
use std::os::windows::io::OwnedHandle;
use std::time::Duration;

use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
use windows_sys::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, INFINITE, SetWaitableTimer,
    TIMER_ALL_ACCESS, WaitForSingleObject,
};

use crate::util::{owned, raw};

/// A high-resolution timer that one thread waits on and any thread sets.
#[derive(Debug)]
pub struct HighResolutionTimer(OwnedHandle);

impl HighResolutionTimer {
    /// A timer that is not set. Fails on Windows before 10 version 1803,
    /// which has no high-resolution timers.
    pub fn new() -> io::Result<Self> {
        // SAFETY: no attributes and no name; the handle is checked by `owned`.
        let handle = unsafe {
            CreateWaitableTimerExW(
                std::ptr::null(),
                std::ptr::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS,
            )
        };
        owned(handle).map(Self)
    }

    /// Sets the timer to fire `after` from now, replacing any earlier
    /// setting; zero fires it at once.
    pub fn set(&self, after: Duration) -> io::Result<()> {
        // Negative: relative, in 100 ns units.
        let due = -i64::try_from(after.as_nanos() / 100).unwrap_or(i64::MAX);
        // SAFETY: the handle is a timer this value owns; no completion routine.
        let ok =
            unsafe { SetWaitableTimer(raw(&self.0), &raw const due, 0, None, std::ptr::null(), 0) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Blocks until the timer fires, which also resets it.
    pub fn wait(&self) -> io::Result<()> {
        // SAFETY: the handle is a timer this value owns.
        let waited = unsafe { WaitForSingleObject(raw(&self.0), INFINITE) };
        if waited != WAIT_OBJECT_0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    /// A timer set to 2 ms fires after it, and one set to zero at once.
    #[test]
    fn the_timer_fires_when_due() {
        let timer = HighResolutionTimer::new().expect("a timer");
        let at = Instant::now();
        timer.set(Duration::from_millis(2)).expect("set");
        timer.wait().expect("fires");
        assert!(
            at.elapsed() >= Duration::from_millis(2),
            "{:?}",
            at.elapsed()
        );
        timer.set(Duration::ZERO).expect("set");
        timer.wait().expect("fires at once");
    }
}
