//! A thread of its own for a capture or a decoder, and the flag that tells it to stop.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// A named thread handed a stop flag to watch. Dropped, it is told to stop and not waited for: a
/// thread stuck in a driver must not hold up whoever let go of it.
pub struct Worker {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl Worker {
    /// Starts `body` on a thread called `name`, with the flag it is to stop at. A system that
    /// will give no thread is the caller's to tell about: whatever it was for will never run.
    pub fn spawn(name: &str, body: impl FnOnce(&AtomicBool) + Send + 'static) -> std::io::Result<Worker> {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let handle = std::thread::Builder::new().name(name.into()).spawn(move || body(&flag))?;
        Ok(Worker { stop, handle: Some(handle) })
    }

    /// Tells the thread to stop; true for the call that did, false when it already had been.
    pub fn stop(&self) -> bool {
        !self.stop.swap(true, Ordering::Relaxed)
    }

    /// Tells the thread to stop and gives it up to `limit` to finish; false if it is still going,
    /// in which case it is left to finish by itself.
    pub fn join_for(&mut self, limit: Duration) -> bool {
        self.stop();
        let Some(handle) = self.handle.take() else { return true };
        let until = Instant::now() + limit;
        while !handle.is_finished() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        handle.is_finished()
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_worker_stops_when_told_and_when_dropped() {
        let mut w = Worker::spawn("ciranda-test", |stop| {
            while !stop.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(1));
            }
        })
        .unwrap();
        assert!(w.join_for(Duration::from_secs(5)), "it saw the flag");
        assert!(!w.stop(), "already stopped");

        let (tx, rx) = std::sync::mpsc::channel();
        let w = Worker::spawn("ciranda-test", move |stop| {
            while !stop.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(1));
            }
            let _ = tx.send(());
        })
        .unwrap();
        drop(w);
        assert!(rx.recv_timeout(Duration::from_secs(5)).is_ok(), "dropping it stopped it");

        let mut stuck = Worker::spawn("ciranda-test", |_| std::thread::sleep(Duration::from_millis(300))).unwrap();
        assert!(!stuck.join_for(Duration::from_millis(20)), "a thread that doesn't look is left behind");
    }
}
