//! The Octo node on a server: what is there, and the steps that install, update and remove it.
//!
//! All of it is one shell file (`install.sh`) that runs as the user who is signed in. It touches
//! only that user's home and user services: never SSH settings, users or the firewall.
use crate::client::{Connection, Running, Said, Stay, Timeouts, sign_in_to};
use crate::{CheckResult, Secret, Target};
use serde::Deserialize;
use std::time::Duration;
use tokio::time::{Instant, timeout_at};

const FUNCTIONS: &str = include_str!("install.sh");
pub(crate) const RELAY: &str = include_str!("relay.sh");
/// Marks the line in which a script says why it stopped.
const FAIL: &str = "octo-fail: ";
/// Longest line of output that is kept.
const MAX_LINE: usize = 2000;
/// Most output of one command, over all its lines.
const MAX_OUTPUT: usize = 1 << 20;
pub(crate) const QUICK: Duration = Duration::from_secs(60);
pub(crate) const DOWNLOAD: Duration = Duration::from_secs(15 * 60);

#[derive(Debug, thiserror::Error)]
pub enum InstallError {
    #[error("the connection to the server was lost")]
    Lost,
    #[error("the server took too long")]
    TooLong,
    /// In words for the user.
    #[error("{0}")]
    Failed(String),
}

/// `s` as one word of `sh`, whatever is in it.
fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// The functions, the variables and one call. It is a function itself, so that `sh` has read all
/// of it before it starts: a connection cut short runs nothing. Standard input is the script; a
/// call that reads what comes after it finds that as 3.
fn script(more: &str, call: &str, vars: &[(&str, &str)]) -> String {
    let vars: String = vars
        .iter()
        .map(|(k, v)| format!("{k}={}\n", quote(v)))
        .collect();
    format!(
        "octo_main() {{\n{vars}{FUNCTIONS}\n{more}\n{call}\n}}\nocto_main 3<&0 </dev/null; exit $?\n"
    )
}

/// What `look` found, as the server says it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Look {
    pub os: String,
    pub arch: String,
    /// `Ubuntu 24.04.1 LTS`
    pub system: String,
    /// User services work.
    pub services: bool,
    pub fetch: bool,
    pub sum: bool,
    /// The user's services run without a session, so after a reboot too.
    pub linger: bool,
    pub version: Option<String>,
    /// The service this installer makes is there.
    pub unit: bool,
    /// Octo is there in some other way: a container, or started by hand.
    pub other: bool,
    pub port: u16,
    pub busy: bool,
    /// Data of a node, of one removed earlier too.
    pub data: bool,
    pub running: bool,
    pub status: Option<Status>,
}

/// The answer of `octo-server status`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Status {
    #[serde(default)]
    pub id: String,
    pub network: Network,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Network {
    pub devices: u32,
    pub relay_host: Option<String>,
}

/// Text to show; a server can send anything.
fn plain(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control())
        .take(MAX_LINE)
        .collect()
}

pub(crate) fn parse(out: &[String]) -> Option<Look> {
    let start = out.iter().position(|l| l == "octo-look")?;
    out.iter().rposition(|l| l == "octo-end")?;
    let mut f = Look::default();
    for l in &out[start..] {
        let Some((k, v)) = l.split_once('=') else {
            continue;
        };
        let v = v.trim();
        let yes = v == "1";
        match k {
            "os" => f.os = v.into(),
            "arch" => {
                f.arch = match v {
                    "amd64" => "x86_64".into(),
                    "arm64" => "aarch64".into(),
                    _ => v.into(),
                }
            }
            "system" => f.system = v.chars().take(80).collect(),
            "services" => f.services = yes,
            "fetch" => f.fetch = yes,
            "sum" => f.sum = yes,
            "linger" => f.linger = yes,
            "version" => f.version = version(v),
            "unit" => f.unit = yes,
            "other" => f.other = yes,
            "port" => f.port = v.parse().ok()?,
            "busy" => f.busy = yes,
            "data" => f.data = yes,
            "running" => f.running = yes,
            "status" => f.status = serde_json::from_str(v).ok(),
            _ => {}
        }
    }
    Some(f)
}

/// `octo-server 1.2.3`
pub(crate) fn version(s: &str) -> Option<String> {
    let v = s.strip_prefix("octo-server ")?;
    numbers(v).map(|_| v.to_owned())
}

pub(crate) fn numbers(v: &str) -> Option<[u32; 3]> {
    let mut p = v.split('.').map(|n| n.parse().ok());
    let v = [p.next()??, p.next()??, p.next()??];
    p.next().is_none().then_some(v)
}

/// Whether `to` is a later release than `from`.
pub fn newer(to: &str, from: &str) -> bool {
    matches!((numbers(to), numbers(from)), (Some(t), Some(f)) if t > f)
}

/// What an installation will do that depends on the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub arch: String,
    pub port: u16,
    /// Services of this user must be allowed to run without a session (`loginctl enable-linger`).
    pub linger: bool,
}

/// What an installation will do there, or why it cannot be done.
pub fn plan(f: &Look) -> Result<Plan, &'static str> {
    if f.os != "Linux" {
        return Err("Octo can be installed over SSH on Linux only");
    }
    if !matches!(f.arch.as_str(), "x86_64" | "aarch64") {
        return Err("There is no Octo for the processor of this server");
    }
    if !f.services {
        return Err("This user has no systemd services on the server");
    }
    if !f.fetch {
        return Err("The server has neither curl nor wget");
    }
    if !f.sum {
        return Err("The server has no sha256sum to check the download with");
    }
    if f.other && !f.unit {
        return Err("Octo already runs on this server in another way");
    }
    if f.busy && !f.unit {
        return Err("The port Octo uses (7878) is taken on this server");
    }
    Ok(Plan {
        arch: f.arch.clone(),
        port: f.port,
        linger: !f.linger,
    })
}

/// The program to put there.
#[derive(Debug, Clone)]
pub struct Program {
    pub url: String,
    /// SHA-256 in hex.
    pub sum: String,
}

/// Where lines of output go as they come.
pub type Log<'a> = &'a mut (dyn FnMut(String) + Send);

/// A server signed in to for as long as this lives.
pub struct Server {
    conn: Connection,
    /// Functions that come after those of the node.
    more: &'static str,
}

impl Server {
    pub async fn connect(target: Target, given: Option<Secret>) -> Result<Self, CheckResult> {
        let conn = sign_in_to(target, given, Timeouts::default(), Stay::Ports).await?;
        Ok(Self { conn, more: "" })
    }

    /// From here on it is about the relay there, not the node.
    pub fn of_relay(self) -> Self {
        Self {
            more: RELAY,
            ..self
        }
    }

    /// Runs one call of the script; what it prints goes to `log`.
    pub(crate) async fn call(
        &self,
        call: &str,
        vars: &[(&str, &str)],
        limit: Duration,
        log: Log<'_>,
    ) -> Result<(), InstallError> {
        let end = Instant::now() + limit;
        let mut talk = match timeout_at(end, self.talk(call, vars)).await {
            Ok(t) => t?,
            Err(_) => return Err(InstallError::TooLong),
        };
        let _ = timeout_at(end, talk.running.end()).await;
        loop {
            match timeout_at(end, talk.line()).await {
                Ok(Ok(Some(l))) => log(l),
                Ok(Ok(None)) => return Ok(()),
                Ok(Err(e)) => return Err(e),
                Err(_) => return Err(InstallError::TooLong),
            }
        }
    }

    async fn talk(&self, call: &str, vars: &[(&str, &str)]) -> Result<Talk, InstallError> {
        let running = self.conn.start("sh -s").await.ok_or(InstallError::Lost)?;
        let mut talk = Talk {
            running,
            rest: Vec::new(),
            why: None,
            code: None,
            read: 0,
        };
        talk.send(&script(self.more, call, vars)).await?;
        Ok(talk)
    }

    /// What is there now. `port`: the one a new node would get.
    pub async fn look(&self, port: u16) -> Result<Look, InstallError> {
        let mut out = Vec::new();
        let port = port.to_string();
        let done = self
            .call("look", &[("port", &port)], QUICK, &mut |l| out.push(l))
            .await;
        match (parse(&out), done) {
            (Some(l), _) => Ok(l),
            (None, Err(InstallError::Lost)) => Err(InstallError::Lost),
            _ => Err(InstallError::Failed(
                "Octo can be installed over SSH on Linux only".into(),
            )),
        }
    }

    /// Before the first change. `by` names this run as `device:program:number`; `prev` is the
    /// one before it, which has ended. What an earlier run left half done is taken back first.
    pub async fn begin(
        &self,
        by: &str,
        prev: Option<&str>,
        log: Log<'_>,
    ) -> Result<(), InstallError> {
        let vars = [("by", by), ("prev", prev.unwrap_or_default())];
        self.call("begin", &vars, QUICK * 2, log).await
    }

    pub async fn download(&self, p: &Program, log: Log<'_>) -> Result<(), InstallError> {
        let vars = [("url", p.url.as_str()), ("sum", p.sum.as_str())];
        self.call("download", &vars, DOWNLOAD, log).await
    }

    /// Puts the downloaded program in place and (re)starts the service.
    pub async fn service(&self, port: u16, linger: bool, log: Log<'_>) -> Result<(), InstallError> {
        let port = port.to_string();
        let linger = if linger { "1" } else { "0" };
        let vars = [("port", port.as_str()), ("linger", linger)];
        self.call("service", &vars, QUICK * 2, log).await
    }

    /// Takes back what the run `by` did; what another one did stays.
    pub async fn undo(&self, by: &str, log: Log<'_>) -> Result<(), InstallError> {
        self.call("undo", &[("by", by)], QUICK * 2, log).await
    }

    /// The run `by` is complete: there is nothing to take back any more.
    pub async fn finish(&self, by: &str) -> Result<(), InstallError> {
        self.call("finish", &[("by", by)], QUICK, &mut |_| {}).await
    }

    /// Also starts a service that is stopped.
    pub async fn restart(&self, log: Log<'_>) -> Result<(), InstallError> {
        self.call("restart", &[], QUICK * 2, log).await
    }

    pub async fn leave(&self, log: Log<'_>) -> Result<(), InstallError> {
        self.call("leave", &[], QUICK, log).await
    }

    /// Removes the program and its service; the data stays.
    pub async fn uninstall(&self, log: Log<'_>) -> Result<(), InstallError> {
        self.call("uninstall", &[], QUICK * 2, log).await
    }

    /// The end of the service's log.
    pub async fn log(&self) -> Result<Vec<String>, InstallError> {
        let mut out = Vec::new();
        self.call("log", &[], QUICK, &mut |l| out.push(l)).await?;
        Ok(out)
    }

    /// Port and token of the node's own page.
    pub async fn page(&self) -> Result<(u16, Secret), InstallError> {
        let mut out = Vec::new();
        self.call("page", &[], QUICK, &mut |l| out.push(l)).await?;
        let of = |k: &str| out.iter().find_map(|l| l.strip_prefix(k));
        let port = of("port=").and_then(|p| p.parse().ok());
        match (port, of("token=").filter(|t| !t.is_empty())) {
            (Some(p), Some(t)) => Ok((p, Secret::new(t))),
            _ => Err(InstallError::Failed("the node has no token".into())),
        }
    }

    /// `octo-server join` on the server, ready for the pairing code.
    pub async fn join(&self, name: &str) -> Result<Talk, InstallError> {
        let ready = async {
            let mut talk = self.talk("join", &[("name", name)]).await?;
            while let Some(l) = talk.line().await? {
                if l == "octo-ready" {
                    return Ok(talk);
                }
            }
            Err(InstallError::Lost)
        };
        let done = timeout_at(Instant::now() + QUICK, ready).await;
        done.unwrap_or(Err(InstallError::TooLong))
    }
}

/// A command that is talked with, line by line.
pub struct Talk {
    running: Running,
    rest: Vec<u8>,
    why: Option<String>,
    code: Option<u32>,
    /// Bytes so far.
    read: usize,
}

impl Talk {
    pub async fn send(&mut self, text: &str) -> Result<(), InstallError> {
        let sent = self.running.write(text.as_bytes()).await;
        sent.ok_or(InstallError::Lost)
    }

    /// The next line; none when the command ended well.
    pub async fn line(&mut self) -> Result<Option<String>, InstallError> {
        loop {
            if let Some(end) = self.rest.iter().position(|b| *b == b'\n') {
                let l: Vec<u8> = self.rest.drain(..=end).collect();
                let l = plain(&String::from_utf8_lossy(&l));
                match l.strip_prefix(FAIL) {
                    Some(why) => self.why = Some(why.to_owned()),
                    None => return Ok(Some(l)),
                }
                continue;
            }
            // A line without end is not kept whole.
            self.rest.truncate(MAX_LINE * 4);
            match self.running.next().await {
                Some(Said::Text(t)) => {
                    self.read += t.len();
                    if self.read > MAX_OUTPUT {
                        return Err(InstallError::Failed("the server says too much".into()));
                    }
                    self.rest.extend_from_slice(&t);
                }
                Some(Said::Exit(c)) => self.code = Some(c),
                None if !self.rest.is_empty() => self.rest.push(b'\n'),
                None => break,
            }
        }
        match (self.code, self.why.take()) {
            (Some(0), _) => Ok(None),
            (_, Some(why)) => Err(InstallError::Failed(why)),
            (Some(c), None) => Err(InstallError::Failed(format!("the command ended with {c}"))),
            (None, None) => Err(InstallError::Lost),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found() -> Look {
        Look {
            os: "Linux".into(),
            arch: "x86_64".into(),
            services: true,
            fetch: true,
            sum: true,
            port: 7878,
            ..Default::default()
        }
    }

    #[test]
    fn the_plan_says_what_depends_on_the_server() {
        let p = plan(&found()).unwrap();
        assert_eq!((p.arch.as_str(), p.port, p.linger), ("x86_64", 7878, true));
        let kept = Look {
            linger: true,
            ..found()
        };
        assert!(!plan(&kept).unwrap().linger);
        // Its own service is on the port: an update.
        let own = Look {
            unit: true,
            busy: true,
            ..found()
        };
        assert!(plan(&own).is_ok());
    }

    #[test]
    fn servers_it_cannot_be_installed_on() {
        for (f, says) in [
            (
                Look {
                    os: "Darwin".into(),
                    ..found()
                },
                "Linux",
            ),
            (
                Look {
                    arch: "riscv64".into(),
                    ..found()
                },
                "processor",
            ),
            (
                Look {
                    services: false,
                    ..found()
                },
                "systemd",
            ),
            (
                Look {
                    fetch: false,
                    ..found()
                },
                "curl",
            ),
            (
                Look {
                    sum: false,
                    ..found()
                },
                "sha256sum",
            ),
            (
                Look {
                    other: true,
                    ..found()
                },
                "another way",
            ),
            (
                Look {
                    busy: true,
                    ..found()
                },
                "7878",
            ),
        ] {
            assert!(plan(&f).unwrap_err().contains(says), "{f:?}");
        }
    }

    #[test]
    fn output_is_read_after_a_banner_and_only_whole() {
        let lines = |s: &str| s.lines().map(String::from).collect::<Vec<_>>();
        let l = parse(&lines(
            "os=lies\nocto-look\nos=Linux\narch=arm64\nsystem=Debian 12\nservices=1\nport=7878\nrunning=1\n\
             version=octo-server 0.3.0\nstatus={\"version\":\"0.3.0\",\"id\":\"ab\",\"network\":{\"devices\":2,\"relay_host\":\"r\"}}\nocto-end",
        ))
        .unwrap();
        assert_eq!((l.os.as_str(), l.arch.as_str()), ("Linux", "aarch64"));
        assert_eq!(l.version.as_deref(), Some("0.3.0"));
        assert_eq!(l.status.unwrap().network.devices, 2);
        assert_eq!(parse(&lines("octo-look\nos=Linux\nport=1")), None);
        assert_eq!(parse(&lines("sh: not found")), None);
    }

    #[test]
    fn versions_are_compared_by_number() {
        assert!(newer("0.10.0", "0.9.9") && !newer("0.2.8", "0.2.8") && !newer("0.2.7", "0.2.8"));
        assert!(!newer("1.0", "0.1.0") && !newer("1.0.0", "x"));
        assert_eq!(version("octo-server 1.2.3; rm"), None);
    }

    #[cfg(unix)]
    #[test]
    fn any_text_is_one_word_of_the_shell() {
        for s in [
            "a b",
            "it's",
            "$(touch x)",
            "`id`",
            "a\nb",
            "\\",
            "'; exit 1; '",
        ] {
            let o = std::process::Command::new("sh")
                .args(["-c", &format!("printf %s {}", quote(s))])
                .output()
                .unwrap();
            assert_eq!(String::from_utf8_lossy(&o.stdout), s);
        }
    }
}
