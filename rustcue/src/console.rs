//! Console handling for people who start rustcue by double-clicking it.

/// Waits for Enter if rustcue has a console window of its own, which would otherwise close before
/// anything can be read. Returns at once when run from a terminal or a script.
#[cfg(windows)]
pub fn wait_if_double_clicked() {
    use std::io::{IsTerminal, Write};

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetConsoleProcessList(process_list: *mut u32, process_count: u32) -> u32;
    }

    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        return;
    }

    let mut process_ids = [0_u32; 1];
    // SAFETY: the pointer is valid for writes of the one value that `process_count` allows.
    let attached_processes = unsafe { GetConsoleProcessList(process_ids.as_mut_ptr(), 1) };

    // A shell that started rustcue is attached to the same console, so the count is higher then.
    if attached_processes == 1 {
        let _ = writeln!(std::io::stdout().lock(), "\nPress Enter to close this window.");
        // The window is about to close either way, so a read error needs no handling.
        let _ = std::io::stdin().read_line(&mut String::new());
    }
}

#[cfg(not(windows))]
pub fn wait_if_double_clicked() {}
