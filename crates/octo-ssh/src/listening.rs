//! Which TCP ports a server listens on, from one command's output.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use ts_rs::TS;

/// First line of the output: tells the answer from a login banner.
const MARK: &str = "octo-ports";
const MAX_PORTS: usize = 100;
/// Services that are no web pages: SSH, mail, DNS, file sharing, printing, databases.
const NOT_WEB: [u16; 20] = [
    22, 25, 53, 110, 111, 139, 143, 445, 465, 587, 631, 993, 995, 1433, 3306, 5355, 5432, 6379,
    11211, 27017,
];

/// For `sh`; no single quotes inside (see [`crate::detect::UNIX`]). The tools are often only
/// in the administrator's `PATH`.
pub const UNIX: &str = concat!(
    "sh -c '",
    "PATH=$PATH:/usr/sbin:/sbin; echo octo-ports; ",
    "if command -v ss >/dev/null 2>&1; then ss -ltnp 2>/dev/null; ",
    "elif [ \"$(uname -s)\" = Linux ]; then netstat -ltnp 2>/dev/null || netstat -ltn 2>/dev/null; ",
    "elif command -v lsof >/dev/null 2>&1; then lsof -nP -iTCP -sTCP:LISTEN 2>/dev/null; ",
    // lsof tells only the user's own processes.
    "netstat -an 2>/dev/null | grep LISTEN; ",
    "else netstat -an 2>/dev/null | grep LISTEN; fi",
    "'"
);

/// For `cmd` and PowerShell. Process names would need the administrator.
pub const WINDOWS: &str = "cmd /c \"echo octo-ports& netstat -an\"";

/// A port that answers on the server's loopback address.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct ListeningPort {
    pub port: u16,
    /// `null` when the server does not tell (another user's process).
    pub process: Option<String>,
}

/// The port of an address that is reached through loopback.
fn local_port(addr: &str) -> Option<u16> {
    // `127.0.0.1:80`, `[::]:80`, `*:80`; `*.80` and `127.0.0.1.80` on BSD.
    let (host, port) = addr.rsplit_once([':', '.'])?;
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let host = host.strip_prefix("::ffff:").unwrap_or(host);
    let local = ["127.0.0.1", "0.0.0.0", "*", "::", "::1", ""].contains(&host);
    port.parse().ok().filter(|p| local && *p > 0)
}

/// A name as shown; a server can send anything.
fn name(s: &str) -> Option<String> {
    let n: String = s
        .chars()
        .filter(|c| c.is_ascii_graphic())
        .take(32)
        .collect();
    (!n.is_empty() && n != "-").then_some(n)
}

fn parse_line(l: &str) -> Option<(u16, Option<String>)> {
    let w: Vec<&str> = l.split_whitespace().collect();
    let at = |i: usize| w.get(i).copied().unwrap_or_default();
    // ss: `LISTEN 0 511 127.0.0.1:3000 0.0.0.0:* users:(("node",pid=7,fd=19))`
    if at(0) == "LISTEN" {
        let process = l.split_once("((\"").and_then(|(_, r)| r.split_once('"'));
        return Some((local_port(at(3))?, process.and_then(|(n, _)| name(n))));
    }
    // lsof: `node 7 ann 19u IPv4 0x1 0t0 TCP 127.0.0.1:3000 (LISTEN)`
    if w.last() == Some(&"(LISTEN)") && w.len() > 2 {
        return Some((local_port(at(w.len() - 2))?, name(at(0))));
    }
    // netstat on Windows, where the state is in the system's language: `TCP 0.0.0.0:80 0.0.0.0:0 ...`
    if at(0) == "TCP" && matches!(at(2), "0.0.0.0:0" | "[::]:0") {
        return Some((local_port(at(1))?, None));
    }
    // netstat: `tcp 0 0 127.0.0.1:3000 0.0.0.0:* LISTEN 7/node`
    if at(0).starts_with("tcp") && at(5) == "LISTEN" {
        let process = at(6).split_once('/').and_then(|(_, n)| name(n));
        return Some((
            local_port(at(3))?,
            process.map(|n| n.trim_end_matches(':').into()),
        ));
    }
    None
}

/// The ports a browser may want, in order; `None` when the output is no answer.
pub fn parse(out: &str) -> Option<Vec<ListeningPort>> {
    // The last line may be cut short, and with it the port.
    let whole = out.rfind('\n').map_or("", |i| &out[..i]);
    let mut lines = whole.lines().map(str::trim);
    lines.by_ref().find(|l| *l == MARK)?;
    let mut found: BTreeMap<u16, Option<String>> = BTreeMap::new();
    for (port, process) in lines.filter_map(parse_line) {
        if !NOT_WEB.contains(&port) {
            let known = found.entry(port).or_default();
            *known = known.take().or(process);
        }
    }
    let ports = found.into_iter().take(MAX_PORTS);
    Some(
        ports
            .map(|(port, process)| ListeningPort { port, process })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ports(out: &str) -> Vec<(u16, Option<String>)> {
        let all = parse(&format!("Welcome!\nocto-ports\n{out}")).unwrap();
        all.into_iter().map(|p| (p.port, p.process)).collect()
    }

    fn named(port: u16, n: &str) -> (u16, Option<String>) {
        (port, Some(n.into()))
    }

    #[test]
    fn ss() {
        let out = r#"State  Recv-Q Send-Q Local Address:Port Peer Address:PortProcess
LISTEN 0      4096   127.0.0.53%lo:53        0.0.0.0:*
LISTEN 0      511        127.0.0.1:3000      0.0.0.0:*    users:(("node",pid=71,fd=19),("node",pid=72,fd=19))
LISTEN 0      128          0.0.0.0:22        0.0.0.0:*
LISTEN 0      511                *:8080            *:*
LISTEN 0      5              [::1]:5173         [::]:*    users:(("vite dev",pid=9,fd=3))
LISTEN 0      5       203.0.113.10:9000      0.0.0.0:*
LISTEN 0      5      [::ffff:127.0.0.1]:8888       *:*
LISTEN 0      511          0.0.0.0:80        0.0.0.0:*
LISTEN 0      511             [::]:80           [::]:*    users:(("nginx",pid=5,fd=6))
"#;
        let want = [
            named(80, "nginx"),
            named(3000, "node"),
            named(5173, "vitedev"),
            (8080, None),
            (8888, None),
        ];
        assert_eq!(ports(out), want);
    }

    #[test]
    fn netstat_on_linux() {
        let out = "Active Internet connections (only servers)
Proto Recv-Q Send-Q Local Address  Foreign Address  State  PID/Program name
tcp        0      0 0.0.0.0:22     0.0.0.0:*        LISTEN      -
tcp        0      0 127.0.0.1:3000 0.0.0.0:*        LISTEN      71/node
tcp        0      0 0.0.0.0:80     0.0.0.0:*        LISTEN      5/nginx: master pro
tcp6       0      0 :::8080        :::*             LISTEN      -
";
        let want = [named(80, "nginx"), named(3000, "node"), (8080, None)];
        assert_eq!(ports(out), want);
    }

    #[test]
    fn lsof_and_netstat_on_macos() {
        let out = "COMMAND PID USER   FD   TYPE DEVICE SIZE/OFF NODE NAME
node     71  ann   19u  IPv4 0x1f      0t0  TCP 127.0.0.1:3000 (LISTEN)
Python   72  ann    4u  IPv6 0x2f      0t0  TCP *:8000 (LISTEN)
rapportd 73  ann    4u  IPv4 0x3f      0t0  TCP 192.0.2.7:49152 (LISTEN)
";
        assert_eq!(ports(out), [named(3000, "node"), named(8000, "Python")]);
        let out = "Proto Recv-Q Send-Q  Local Address  Foreign Address  (state)
tcp4       0      0  127.0.0.1.3000 *.*              LISTEN
tcp46      0      0  *.8000         *.*              LISTEN
tcp4       0      0  192.0.2.7.5000 192.0.2.8.443    ESTABLISHED
";
        assert_eq!(ports(out), [(3000, None), (8000, None)]);
    }

    #[test]
    fn netstat_on_windows_in_any_language() {
        let out = "\r\nAktive Verbindungen\r\n\r\n  Proto  Lokale Adresse  Remoteadresse  Status\r\n  \
TCP    0.0.0.0:445            0.0.0.0:0              ABH\u{fffd}REN\r\n  \
TCP    127.0.0.1:3000         0.0.0.0:0              ABH\u{fffd}REN\r\n  \
TCP    127.0.0.1:3000         127.0.0.1:50111        HERGESTELLT\r\n  \
TCP    [::1]:5173             [::]:0                 ABH\u{fffd}REN\r\n";
        assert_eq!(ports(out), [(3000, None), (5173, None)]);
    }

    #[test]
    fn a_line_cut_short_is_left_out() {
        assert_eq!(
            ports("LISTEN 0 5 127.0.0.1:80\nLISTEN 0 5 127.0.0.1:300").len(),
            1
        );
    }

    #[test]
    fn anything_else_is_not_an_answer() {
        assert_eq!(parse("sh: not found\n"), None);
        assert_eq!(parse("octo-ports\n"), Some(vec![]));
        assert_eq!(ports("LISTEN\nTCP\ntcp\n(LISTEN)\n"), []);
    }
}
