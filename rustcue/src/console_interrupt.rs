//! Give active Windows publications and process launches time to finish before the default Ctrl+C
//! exit.

use std::io;
use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::time::Duration;

static INTERRUPTED: AtomicBool = AtomicBool::new(false);
static ACTIVE: AtomicUsize = AtomicUsize::new(0);

#[link(name = "kernel32")]
unsafe extern "system" {
    fn SetConsoleCtrlHandler(handler: unsafe extern "system" fn(u32) -> i32, add: i32) -> i32;
}

pub fn register_console_interrupt_handler() {
    // SAFETY: the callback has a static lifetime and the signature expected by Windows. The CLI
    // can still run without this handler if registration is unavailable.
    unsafe { SetConsoleCtrlHandler(on_interrupt, 1) };
}

unsafe extern "system" fn on_interrupt(event: u32) -> i32 {
    const CTRL_C_EVENT: u32 = 0;
    const CTRL_BREAK_EVENT: u32 = 1;
    if matches!(event, CTRL_C_EVENT | CTRL_BREAK_EVENT) {
        INTERRUPTED.store(true, SeqCst);
        // Windows runs this on a separate thread. Let the writers close their own handles and
        // finish any backup/install already in progress. The handler never touches a path.
        while ACTIVE.load(SeqCst) != 0 {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    0 // Continue to the default handler, which terminates the process.
}

pub fn exit_if_console_interrupted() {
    if check_interrupted().is_err() {
        // The main thread can get here before the console thread calls the default handler.
        std::process::exit(0xc000_013a_u32 as i32);
    }
}

/// Starts a child process, unless rustcue is being interrupted. The caller then waits for the
/// handler to end the process. A new child would miss the signal.
///
/// Windows creates a process suspended. If its parent exits before `CreateProcess` returns, the
/// child stays suspended forever, so the handler has to wait for this too.
pub fn spawn_child(command: &mut Command) -> io::Result<Child> {
    loop {
        if let Ok(_delay) = ExitDelay::start() {
            return command.spawn();
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

pub(crate) fn check_interrupted() -> io::Result<()> {
    if INTERRUPTED.load(SeqCst) {
        Err(io::ErrorKind::Interrupted.into())
    } else {
        Ok(())
    }
}

/// Work that the Ctrl+C handler waits for.
pub(crate) struct ExitDelay;

impl ExitDelay {
    pub(crate) fn start() -> io::Result<Self> {
        // Count first, then check for interruption. The sequentially consistent ordering
        // ensures either the handler sees this guard or this guard sees the signal.
        ACTIVE.fetch_add(1, SeqCst);
        let guard = Self;
        check_interrupted()?;
        Ok(guard)
    }
}

impl Drop for ExitDelay {
    fn drop(&mut self) {
        ACTIVE.fetch_sub(1, SeqCst);
    }
}
