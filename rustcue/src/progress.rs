//! Progress bars and the log on stderr.

use std::io::{IsTerminal, Write};

use indicatif::{ProgressBar, ProgressDrawTarget, ProgressStyle};

use crate::video_decoder;

pub struct NoProgressInfo {}

impl rustcue_core::ProgressHandler for NoProgressInfo {}
impl video_decoder::ProgressHandler for NoProgressInfo {}

pub struct ProgressInfo {
    init_msg: Option<String>,
    prescaler: i64,
    counter: i64,
    progress_bar: Option<ProgressBar>,
    pipe_progress: Option<PipeProgress>,
}

impl ProgressInfo {
    pub fn new(prescaler: i64, init_msg: Option<String>) -> ProgressInfo {
        ProgressInfo {
            init_msg,
            prescaler,
            counter: 0,
            progress_bar: None,
            pipe_progress: None,
        }
    }

    fn init(&mut self, steps: i64) {
        if let Some(init_msg) = &self.init_msg {
            log_stderr(format_args!("{init_msg}"));
        }
        // A buffered job runs next to others, so it must not draw on the shared terminal.
        if is_buffering_diagnostics() {
            return;
        }
        let target = ProgressDrawTarget::stderr();
        if target.is_hidden() {
            if steps > 0 && writes_progress_lines() {
                let progress = PipeProgress {
                    position: 0,
                    total: steps as u64,
                    interval: (steps as u64).div_ceil(10),
                };
                progress.report();
                self.pipe_progress = Some(progress);
            }
            return;
        }
        let style = ProgressStyle::with_template("{pos} / {len} [{wide_bar}] {percent}% {per_sec} {eta}")
            .expect("valid progress template");
        self.progress_bar =
            Some(ProgressBar::with_draw_target(Some((steps / self.prescaler) as u64), target).with_style(style));
    }

    fn inc(&mut self) {
        if let Some(bar) = &self.progress_bar {
            self.counter += 1;
            if self.counter == self.prescaler {
                bar.inc(1);
                self.counter = 0;
            }
        } else if let Some(progress) = &mut self.pipe_progress {
            progress.inc();
        }
    }

    fn finish(&mut self) {
        if let Some(bar) = &self.progress_bar {
            bar.finish();
        }
        if let Some(mut progress) = self.pipe_progress.take() {
            progress.position = progress.total;
            progress.report();
        }
    }
}

struct PipeProgress {
    position: u64,
    total: u64,
    interval: u64,
}

impl PipeProgress {
    fn inc(&mut self) {
        if self.position >= self.total {
            return;
        }
        self.position += 1;
        if self.position < self.total && self.position.is_multiple_of(self.interval) {
            self.report();
        }
    }

    fn report(&self) {
        let percent = (u128::from(self.position) * 100 / u128::from(self.total)) as usize;
        let filled = percent / 10;
        let done = &"=========="[..filled];
        let remaining = &"----------"[filled..];
        log_stderr(format_args!(
            "{} / {} [{done}{remaining}] {percent}%",
            self.position, self.total
        ));
    }
}

/// The aligner and the decoder each have their own handler trait with the same methods.
macro_rules! forward_progress {
    ($($handler:path),*) => {$(
        impl $handler for ProgressInfo {
            fn init(&mut self, steps: i64) {
                self.init(steps)
            }
            fn inc(&mut self) {
                self.inc()
            }
            fn finish(&mut self) {
                self.finish()
            }
        }
    )*};
}
forward_progress!(rustcue_core::ProgressHandler, video_decoder::ProgressHandler);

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

/// Whether decoding shows its progress while it runs, in a terminal or as opt-in lines.
#[doc(hidden)]
pub fn shows_progress() -> bool {
    !is_buffering_diagnostics() && (!ProgressDrawTarget::stderr().is_hidden() || writes_progress_lines())
}

/// Whether progress was requested as lines on a redirected stderr.
#[doc(hidden)]
pub fn writes_progress_lines() -> bool {
    std::env::var_os("RUSTCUE_ALASS_PROGRESS").is_some_and(|value| value == "1") && !std::io::stderr().is_terminal()
}

fn is_buffering_diagnostics() -> bool {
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

/// Write messages collected by `buffer_diagnostics`.
#[doc(hidden)]
pub fn write_diagnostics(messages: &[u8]) {
    let captured = DIAGNOSTICS.with_borrow_mut(|buffer| {
        let Some(bytes) = buffer else { return false };
        bytes.extend_from_slice(messages);
        true
    });
    if !captured {
        let _ = std::io::stderr().lock().write_all(messages);
    }
}

pub fn print_error_chain(error: anyhow::Error) {
    log_stderr(format_args!("error: {error}"));
    for cause in error.chain().skip(1) {
        log_stderr(format_args!("caused by: {cause}"));
    }
    if error.backtrace().status() == std::backtrace::BacktraceStatus::Captured {
        log_stderr(format_args!("stack trace: {}", error.backtrace()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
