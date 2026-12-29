//! Progress bars and the log on stderr.

use std::io::Write;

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
}

impl ProgressInfo {
    pub fn new(prescaler: i64, init_msg: Option<String>) -> ProgressInfo {
        ProgressInfo {
            init_msg,
            prescaler,
            counter: 0,
            progress_bar: None,
        }
    }

    fn init(&mut self, steps: i64) {
        if let Some(init_msg) = &self.init_msg {
            log_stderr(format_args!("{init_msg}"));
        }
        let target = ProgressDrawTarget::stderr();
        // A buffered job runs next to others, so it must not draw on the shared terminal.
        if target.is_hidden() || is_buffering_diagnostics() {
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
        }
    }

    fn finish(&mut self) {
        if let Some(bar) = &self.progress_bar {
            bar.finish();
        }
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

pub(crate) fn write_diagnostics(messages: &[u8]) {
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
