//! The window: the same scripts, checks and steps as the command line,
//! with lists and buttons instead of options.
//!
//! [`model`] and [`worker`] hold everything that is not about windows and
//! are tested on their own; `window` is the Win32 side.

mod document;
mod fetch;
pub mod model;
mod win32;
mod window;
pub mod worker;

use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_ICONINFORMATION, MB_OK};

/// Run the program with the given command line arguments (without the
/// program name). Returns the exit code.
pub fn main(args: Vec<String>) -> i32 {
    if args.iter().any(|arg| matches!(arg.as_str(), "--help" | "-h" | "/?")) {
        win32::message_box(win32::Window::NONE, "WOA Deployer", model::USAGE, MB_OK | MB_ICONINFORMATION);
        return 0;
    }
    match model::Launch::parse(&args) {
        Ok(launch) => window::run(launch),
        Err(message) => {
            win32::message_box(win32::Window::NONE, "WOA Deployer", &format!("{message}\n\n{}", model::USAGE), MB_OK | MB_ICONERROR);
            2
        }
    }
}
