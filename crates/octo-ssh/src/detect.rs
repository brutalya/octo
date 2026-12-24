//! What runs on a server, from one command's output. Nothing is changed there.
use crate::Detected;

/// First line of the output: tells the answer from a login banner.
const MARK: &str = "octo-probe";

/// For `sh` on Linux, macOS and the like. No single quotes inside: the whole script is one
/// argument of `sh -c`, whatever the user's login shell is.
pub const UNIX: &str = concat!(
    "sh -c '",
    "echo octo-probe; ",
    "echo os=$(uname -s); ",
    "echo arch=$(uname -m); ",
    "p=$(command -v octo-server); ",
    "if [ -z \"$p\" ] && [ -x \"$HOME/.local/bin/octo-server\" ]; then p=\"$HOME/.local/bin/octo-server\"; fi; ",
    "if [ -n \"$p\" ]; then echo installed=1; echo version=$(\"$p\" --version 2>/dev/null | head -n 1); fi; ",
    "if command -v pgrep >/dev/null 2>&1; then ",
    "if pgrep -x octo-server >/dev/null 2>&1; then echo running=1; else echo running=0; fi; fi",
    "'"
);

/// For `cmd` and PowerShell as the login shell: no quotes inside, PowerShell would end the
/// argument there.
pub const WINDOWS: &str = "cmd /c \"echo octo-probe& echo arch=%PROCESSOR_ARCHITECTURE%& \
where octo-server 2>nul& tasklist /nh | findstr /b /i octo-server.exe& echo octo-done\"";

fn body(out: &str) -> Option<impl Iterator<Item = &str>> {
    let mut lines = out.lines().map(str::trim);
    lines.by_ref().find(|l| *l == MARK)?;
    Some(lines)
}

/// One word of display text; a server can send anything.
fn word(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_graphic())
        .take(64)
        .collect()
}

fn arch(s: &str) -> String {
    match s.to_ascii_lowercase().as_str() {
        "amd64" | "x86_64" => "x86_64".into(),
        "arm64" | "aarch64" => "aarch64".into(),
        _ => word(s),
    }
}

pub fn parse_unix(out: &str) -> Option<Detected> {
    let mut d = Detected::default();
    for l in body(out)? {
        let Some((k, v)) = l.split_once('=') else {
            continue;
        };
        match k {
            "os" => d.os = word(v),
            "arch" => d.arch = arch(v),
            "installed" => d.octo_installed = v == "1",
            "running" => d.octo_running = Some(v == "1"),
            // `octo-server 1.2.3`
            "version" => {
                d.octo_version = v
                    .split_whitespace()
                    .last()
                    .map(word)
                    .filter(|v| !v.is_empty())
            }
            _ => {}
        }
    }
    (!d.os.is_empty()).then_some(d)
}

pub fn parse_windows(out: &str) -> Option<Detected> {
    let mut d = Detected {
        os: "Windows".into(),
        ..Default::default()
    };
    let mut running = false;
    for l in body(out)? {
        let low = l.to_ascii_lowercase();
        if let Some(a) = low.strip_prefix("arch=") {
            d.arch = arch(a);
        } else if low.starts_with("octo-server.exe ") {
            running = true;
        } else if low == "octo-done" {
            d.octo_running = Some(running);
        } else if low.contains("\\octo-server") {
            d.octo_installed = true;
        }
    }
    Some(d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unix_output_after_a_banner() {
        let d = parse_unix(
            "Welcome!\nos=lies\nocto-probe\nos=Darwin\narch=arm64\ninstalled=1\nversion=octo-server 0.3.0\nrunning=1\n",
        )
        .unwrap();
        assert_eq!((d.os.as_str(), d.arch.as_str()), ("Darwin", "aarch64"));
        assert!(d.octo_installed && d.octo_running == Some(true));
        assert_eq!(d.octo_version.as_deref(), Some("0.3.0"));
    }

    #[test]
    fn no_pgrep_and_no_version_are_unknown() {
        let d = parse_unix("octo-probe\nos=Linux\narch=riscv64\ninstalled=1\nversion=\n").unwrap();
        assert_eq!(d.octo_running, None);
        assert_eq!(d.octo_version, None);
        assert_eq!(d.arch, "riscv64");
    }

    #[test]
    fn anything_else_is_not_an_answer() {
        assert_eq!(parse_unix("'sh' is not recognized"), None);
        assert_eq!(parse_unix("octo-probe\n"), None);
        assert_eq!(parse_windows("sh: cmd: not found"), None);
    }

    #[test]
    fn output_is_cut_to_plain_words() {
        let d = parse_unix(&format!("octo-probe\nos=\u{1b}[31mX{}\n", "y".repeat(500))).unwrap();
        assert!(d.os.len() <= 64 && !d.os.contains('\u{1b}'));
    }

    #[test]
    fn windows_without_octo() {
        let d = parse_windows(
            "octo-probe\r\narch=ARM64\r\nINFO: No tasks are running which match the specified criteria.\r\nocto-done\r\n",
        )
        .unwrap();
        assert_eq!(d.arch, "aarch64");
        assert!(!d.octo_installed && d.octo_running == Some(false));
    }

    #[test]
    fn windows_probe_cut_short_does_not_know_what_runs() {
        let d = parse_windows("octo-probe\r\narch=AMD64\r\n").unwrap();
        assert_eq!(d.octo_running, None);
    }

    /// The probe as OpenSSH for Windows starts it, with either default shell.
    #[cfg(windows)]
    #[test]
    fn the_windows_probe_runs_in_cmd_and_powershell() {
        use std::os::windows::process::CommandExt;
        use std::process::Command;
        let cmd = Command::new("cmd.exe")
            .raw_arg(format!("/c \"{WINDOWS}\""))
            .output()
            .unwrap();
        let ps = Command::new("powershell.exe")
            .args(["-NoProfile", "-Command", WINDOWS])
            .output()
            .unwrap();
        for (shell, o) in [("cmd", cmd), ("powershell", ps)] {
            let out = String::from_utf8_lossy(&o.stdout);
            let d = parse_windows(&out).unwrap_or_else(|| panic!("{shell}: {out}"));
            assert!(!d.arch.is_empty(), "{shell}: {out}");
            assert_eq!(d.octo_running, Some(false), "{shell}: {out}");
        }
    }
}
