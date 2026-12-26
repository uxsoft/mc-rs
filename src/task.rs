//! Worker threads whose failures always reach the UI, including panics.
use crate::vfs::Context;
use anyhow::{Result, anyhow};
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{atomic::Ordering, mpsc},
};

/// Turn a panic (usually a decoder given malformed input) into an ordinary error.
pub fn guard<T>(f: impl FnOnce() -> Result<T>) -> Result<T> {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|panic| {
        let reason = panic
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| panic.downcast_ref::<String>().cloned())
            .unwrap_or_default();
        Err(anyhow!("Internal error in a background worker: {reason}"))
    })
}

/// A cancellable one-shot worker. Dropping an unfinished task cancels it, so the
/// UI never has to wait for a worker stuck in an operating system or network call.
pub struct Task<T> {
    receiver: mpsc::Receiver<Result<T>>,
    ctx: Context,
    finished: bool,
}
impl<T: Send + 'static> Task<T> {
    pub fn spawn(ctx: Context, f: impl FnOnce(&Context) -> Result<T> + Send + 'static) -> Self {
        let (tx, receiver) = mpsc::channel();
        let worker = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(guard(|| f(&worker)));
        });
        Self {
            receiver,
            ctx,
            finished: false,
        }
    }
}
impl<T> Task<T> {
    /// The result once available. A vanished worker is an error, not "still running".
    pub fn poll(&mut self) -> Option<Result<T>> {
        let result = match self.receiver.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return None,
            Err(mpsc::TryRecvError::Disconnected) => {
                Err(anyhow!("The background worker stopped unexpectedly"))
            }
        };
        self.finished = true;
        Some(result)
    }
}
impl<T> Drop for Task<T> {
    fn drop(&mut self) {
        if !self.finished {
            self.ctx.cancel.store(true, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};
    fn wait<T>(task: &mut Task<T>) -> Result<T> {
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(result) = task.poll() {
                return result;
            }
            assert!(Instant::now() < until, "task never finished");
            std::thread::yield_now();
        }
    }
    #[test]
    fn panics_become_errors_and_only_unfinished_tasks_are_cancelled() {
        let mut task: Task<()> = Task::spawn(Context::default(), |_| panic!("bad archive"));
        let error = wait(&mut task).unwrap_err().to_string();
        assert!(error.contains("bad archive"), "{error}");

        let ctx = Context::default();
        let mut task = Task::spawn(ctx.clone(), |_| Ok(7));
        assert_eq!(wait(&mut task).unwrap(), 7);
        drop(task);
        assert!(
            ctx.check().is_ok(),
            "a finished task must not cancel its result"
        );

        let task = Task::spawn(ctx.clone(), |ctx| {
            while ctx.check().is_ok() {
                std::thread::yield_now();
            }
            Ok(())
        });
        drop(task);
        assert!(ctx.check().is_err());
    }
}
