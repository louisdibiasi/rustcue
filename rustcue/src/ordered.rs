//! One work queue for batch and folder jobs. Items finish in any order and are reported in plan
//! order, each as soon as everything before it is done.

use std::io::Write;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;

use indicatif::{ProgressBar, ProgressDrawTarget, ProgressStyle};

/// Calls `work` for every index below `count` on up to `workers` threads, and `ready` with each
/// result in index order. `ready` runs on the calling thread, between items when there is only
/// one worker.
#[doc(hidden)]
pub fn run_ordered<T: Send>(
    count: usize,
    workers: usize,
    work: impl Fn(usize) -> T + Sync,
    mut ready: impl FnMut(usize, T),
) {
    let workers = workers.min(count);
    if workers <= 1 {
        for index in 0..count {
            ready(index, work(index));
        }
        return;
    }
    let next = AtomicUsize::new(0);
    let (sender, results) = mpsc::channel();
    std::thread::scope(|scope| {
        for _ in 0..workers {
            let sender = sender.clone();
            let (next, work) = (&next, &work);
            scope.spawn(move || {
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    if index >= count || sender.send((index, work(index))).is_err() {
                        break;
                    }
                }
            });
        }
        // The channel closes when the last worker stops, even if a worker panics.
        drop(sender);
        let mut waiting: Vec<Option<T>> = (0..count).map(|_| None).collect();
        let mut first_waiting = 0;
        for (index, result) in results {
            waiting[index] = Some(result);
            while let Some(result) = waiting.get_mut(first_waiting).and_then(Option::take) {
                ready(first_waiting, result);
                first_waiting += 1;
            }
        }
    });
}

/// Writes the buffered log of finished items. In a terminal it also shows one `n / total` line,
/// which replaces the progress bars of the single files.
#[doc(hidden)]
pub struct OrderedLog {
    bar: ProgressBar,
}

impl OrderedLog {
    /// `total` is the number of items, or `None` if the items write their own log.
    pub fn new(total: Option<usize>) -> Self {
        let Some(total) = total else {
            return Self {
                bar: ProgressBar::hidden(),
            };
        };
        let style = ProgressStyle::with_template("{pos} / {len} [{wide_bar}] {elapsed}").expect("valid template");
        let bar = ProgressBar::with_draw_target(Some(total as u64), ProgressDrawTarget::stderr()).with_style(style);
        bar.tick();
        Self { bar }
    }

    pub fn write(&self, messages: &[u8]) {
        if !messages.is_empty() {
            self.bar.suspend(|| write_diagnostics(messages));
        }
    }

    pub fn item_done(&self) {
        self.bar.inc(1);
    }
}

impl Drop for OrderedLog {
    fn drop(&mut self) {
        self.bar.finish_and_clear();
    }
}

thread_local! {
    static DIAGNOSTICS: std::cell::RefCell<Option<Vec<u8>>> = const { std::cell::RefCell::new(None) };
}

/// Collect the log messages of `work` so the caller can write them in plan order. Calls can be
/// nested: the inner messages go to the inner caller only.
#[doc(hidden)]
pub fn buffer_diagnostics<T>(work: impl FnOnce() -> T) -> (T, Vec<u8>) {
    let outer = DIAGNOSTICS.replace(Some(Vec::new()));
    let result = work();
    let messages = DIAGNOSTICS.replace(outer).unwrap_or_default();
    (result, messages)
}

pub(crate) fn is_buffering_diagnostics() -> bool {
    DIAGNOSTICS.with_borrow(Option::is_some)
}

/// Write diagnostics without changing the operation's outcome if stderr is closed.
pub fn log_stderr(message: std::fmt::Arguments<'_>) {
    let captured = DIAGNOSTICS.with_borrow_mut(|buffer| {
        let Some(bytes) = buffer else { return false };
        let _ = writeln!(bytes, "{message}");
        true
    });
    if !captured {
        let _ = writeln!(std::io::stderr().lock(), "{message}");
    }
}

fn write_diagnostics(messages: &[u8]) {
    let captured = DIAGNOSTICS.with_borrow_mut(|buffer| {
        let Some(bytes) = buffer else { return false };
        bytes.extend_from_slice(messages);
        true
    });
    if !captured {
        let _ = std::io::stderr().lock().write_all(messages);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::time::Duration;

    #[test]
    fn reports_every_result_in_order_for_any_worker_count() {
        for workers in [0, 1, 3, 8, 50] {
            let mut seen = Vec::new();
            run_ordered(
                20,
                workers,
                |index| index * 2,
                |index, result| seen.push((index, result)),
            );
            assert_eq!(
                seen,
                (0..20).map(|index| (index, index * 2)).collect::<Vec<_>>(),
                "{workers}"
            );
        }
        run_ordered(0, 4, |_| unreachable!(), |_, ()| unreachable!());
    }

    #[test]
    fn reports_a_finished_item_while_later_items_still_run() {
        let (sender, receiver) = mpsc::channel();
        let receiver = Mutex::new(receiver);
        let first_was_reported = |index| {
            // The second item cannot finish before the first has been reported.
            index == 0 || receiver.lock().unwrap().recv_timeout(Duration::from_secs(20)).is_ok()
        };
        run_ordered(2, 2, first_was_reported, |index, in_time| {
            assert!(in_time, "item {index} was not reported until all items were done");
            let _ = sender.send(());
        });
    }

    #[test]
    fn a_panicking_item_does_not_hang_the_queue() {
        let run = || run_ordered(9, 3, |index| assert_ne!(index, 4), |_, ()| {});
        assert!(std::panic::catch_unwind(run).is_err());
    }

    #[test]
    fn nested_buffers_keep_their_messages_apart() {
        let ((inner, outer_rest), outer) = buffer_diagnostics(|| {
            log_stderr(format_args!("a"));
            let ((), inner) = buffer_diagnostics(|| log_stderr(format_args!("b")));
            log_stderr(format_args!("c"));
            (inner, ())
        });
        let () = outer_rest;
        assert_eq!((inner.as_slice(), outer.as_slice()), (&b"b\n"[..], &b"a\nc\n"[..]));
        assert!(!is_buffering_diagnostics());
    }
}
