//! The real machine: running programs and asking who we are.

use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

use crate::error::{Error, Result};
use crate::functions::{ProcessOutput, Shell};

/// Keeps console tools from opening a window of their own.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Runs programs for real.
pub struct SystemShell;

impl Shell for SystemShell {
    fn run(&mut self, program: &Path, arguments: &str, on_line: &mut dyn FnMut(&str)) -> Result<ProcessOutput> {
        let failed = |e| Error::io(format!("cannot run {}", program.display()), e);
        // `raw_arg` passes the command line through untouched: scripts supply
        // bcdedit arguments with their own quoting.
        let mut child = Command::new(program)
            .raw_arg(arguments)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(failed)?;

        // Drain stderr on another thread so a chatty tool cannot block on it.
        let mut stderr = child.stderr.take().expect("stderr was piped");
        let errors = std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = stderr.read_to_end(&mut bytes);
            bytes
        });

        // DISM redraws its progress bar with carriage returns, so a "line"
        // ends at either kind of line break.
        let mut stdout = child.stdout.take().expect("stdout was piped");
        let mut output = String::new();
        let mut pending = Vec::new();
        let mut buffer = [0u8; 4096];
        let mut flush = |pending: &mut Vec<u8>, output: &mut String| {
            let line = String::from_utf8_lossy(pending).trim().to_string();
            if !line.is_empty() {
                on_line(&line);
                output.push_str(&line);
                output.push('\n');
            }
            pending.clear();
        };
        loop {
            let read = stdout.read(&mut buffer).map_err(failed)?;
            if read == 0 {
                break;
            }
            for byte in &buffer[..read] {
                if matches!(byte, b'\r' | b'\n') {
                    flush(&mut pending, &mut output);
                } else {
                    pending.push(*byte);
                }
            }
        }
        flush(&mut pending, &mut output);

        let status = child.wait().map_err(failed)?;
        let errors = errors.join().unwrap_or_default();
        for line in String::from_utf8_lossy(&errors).lines().map(str::trim).filter(|line| !line.is_empty()) {
            output.push_str(line);
            output.push('\n');
        }
        Ok(ProcessOutput { code: status.code().unwrap_or(-1), output })
    }
}

/// Whether this process runs with administrator rights.
pub fn is_elevated() -> bool {
    let mut token: HANDLE = std::ptr::null_mut();
    // SAFETY: the pseudo-handle from GetCurrentProcess is always valid and `token` is a live output.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return false;
    }
    let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
    let mut size = 0u32;
    // SAFETY: `elevation` is a live output of the stated size and `token` is a live token handle.
    let ok =
        unsafe { GetTokenInformation(token, TokenElevation, (&raw mut elevation).cast(), size_of::<TOKEN_ELEVATION>() as u32, &mut size) };
    // SAFETY: `token` came from OpenProcessToken and is closed exactly once.
    unsafe { CloseHandle(token) };
    ok != 0 && elevation.TokenIsElevated != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmd() -> std::path::PathBuf {
        std::path::PathBuf::from(std::env::var_os("ComSpec").expect("ComSpec is always set on Windows"))
    }

    #[test]
    fn output_lines_and_exit_code_are_captured() {
        let mut seen = Vec::new();
        let result =
            SystemShell.run(&cmd(), "/d /c \"echo first& echo second 1>&2& exit 3\"", &mut |line| seen.push(line.to_string())).unwrap();
        assert_eq!(result.code, 3);
        assert_eq!(seen, ["first"]);
        assert_eq!(result.output, "first\nsecond\n");
    }

    #[test]
    fn arguments_reach_the_program_verbatim() {
        let result = SystemShell.run(&cmd(), r#"/d /c echo /set {default} description "Dummy, please ignore""#, &mut |_| {}).unwrap();
        assert_eq!(result.output.trim(), r#"/set {default} description "Dummy, please ignore""#);
    }

    #[test]
    fn a_missing_program_is_an_error() {
        assert!(SystemShell.run(Path::new(r"C:\no\such\tool.exe"), "", &mut |_| {}).is_err());
    }
}
