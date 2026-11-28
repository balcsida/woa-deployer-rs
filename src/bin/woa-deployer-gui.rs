//! The window. `woa-deployer.exe` is the same tool for the command line.

#![windows_subsystem = "windows"]

fn main() {
    std::process::exit(woa_deployer::gui::main(std::env::args().skip(1).collect()));
}
