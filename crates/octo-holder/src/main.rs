//! The holder as a program of its own, for the desktop app (`octo-server` has it built in).
#![cfg_attr(windows, windows_subsystem = "windows")]

fn main() -> std::io::Result<()> {
    match std::env::args_os().nth(1) {
        Some(dir) => octo_holder::run(dir.as_ref()),
        None => Err(std::io::Error::other("usage: octo-holder <run folder>")),
    }
}
