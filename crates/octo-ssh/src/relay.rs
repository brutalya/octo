//! The Octo relay on a server: what is there, and what an installation writes.
//!
//! Like the node (`install.rs`) it runs as the user who is signed in and leaves SSH settings,
//! users and the firewall alone.

use crate::Secret;
use crate::install::{
    DOWNLOAD, InstallError, Log, Look, QUICK, Server, numbers, parse, plan, version,
};

/// The port the relay listens on, on the server's loopback or in its container.
pub const PORT: u16 = 7443;
/// First line of a compose file that Octo may change.
pub const MARK: &str = "# Written by Octo. Update and remove the relay in Octo.";

/// Who answers HTTPS in front of a relay in Docker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Front {
    /// A proxy in this Docker network; it reaches the relay by its name.
    Network(String),
    /// A proxy on the server itself; it reaches the relay on loopback.
    Loopback,
    /// Caddy next to the relay, which gets the certificate.
    Caddy,
}

/// The domain in what the user typed: no port, no path but the relay's own, no IP address, as
/// no certificate is given for one.
pub fn address(typed: &str) -> Option<String> {
    let t = typed.trim();
    let t = t
        .strip_prefix("https://")
        .or_else(|| t.strip_prefix("wss://"))
        .unwrap_or(t);
    let t = t.strip_suffix("/relay").unwrap_or(t);
    let t = t.strip_suffix('/').unwrap_or(t);
    let t = t.strip_suffix('.').unwrap_or(t).to_ascii_lowercase();
    let label = |l: &str| {
        (1..=63).contains(&l.len())
            && !l.starts_with('-')
            && !l.ends_with('-')
            && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    };
    let last = t.rsplit('.').next().unwrap_or_default();
    let is = t.len() <= 253
        && t.contains('.')
        && t.split('.').all(label)
        && !last.bytes().all(|b| b.is_ascii_digit());
    is.then_some(t)
}

/// A name Docker gives a network; it is written into a file.
fn network_name(n: &str) -> bool {
    !n.is_empty()
        && n.len() <= 128
        && n.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

/// The container that answers HTTPS when Octo set that up.
const CADDY: &str = "octo-relay-caddy";
const IMAGE: &str = "    image: ghcr.io/brutalya/octo-relay:";

/// The `docker-compose.yml` of a relay; none when a part of it is not what it should be.
pub fn compose(domain: &str, version: &str, front: &Front) -> Option<String> {
    if address(domain).as_deref() != Some(domain) || numbers(version).is_none() {
        return None;
    }
    let mut c = format!(
        r#"{MARK}
name: octo-relay-by-octo
services:
  octo-relay:
{IMAGE}{version}
    container_name: octo-relay
    restart: unless-stopped
    command: ["--relay-secret-file", "/data/relay-secret", "--relay-public-url", "wss://{domain}/relay"]
    volumes:
      - relay-data:/data
"#
    );
    match front {
        Front::Network(n) => {
            if !network_name(n) {
                return None;
            }
            c += &format!(
                "    networks:\n      - proxy\n\nvolumes:\n  relay-data:\n\nnetworks:\n  proxy:\n    name: \"{n}\"\n    external: true\n"
            );
        }
        Front::Loopback => {
            c += &format!(
                "    ports:\n      - \"127.0.0.1:{PORT}:{PORT}\"\n\nvolumes:\n  relay-data:\n"
            );
        }
        Front::Caddy => {
            c += &format!(
                r#"
  caddy:
    image: caddy:2-alpine
    container_name: {CADDY}
    restart: unless-stopped
    command: ["caddy", "reverse-proxy", "--from", "{domain}", "--to", "octo-relay:{PORT}"]
    ports:
      - "80:80"
      - "443:443"
    volumes:
      - caddy-data:/data

volumes:
  relay-data:
  caddy-data:
"#
            );
        }
    }
    Some(c)
}

/// The same file with another version of the relay; none for a file that is not Octo's.
pub fn with_version(file: &str, version: &str) -> Option<String> {
    numbers(version)?;
    if file.lines().next() != Some(MARK) {
        return None;
    }
    let mut found = 0;
    let mut out = String::with_capacity(file.len());
    for l in file.lines() {
        if l.starts_with(IMAGE) {
            found += 1;
            out += &format!("{IMAGE}{version}");
        } else {
            out += l;
        }
        out.push('\n');
    }
    (found == 1).then_some(out)
}

/// A line of `docker ps -a --format '{{.Names}}|{{.Image}}|{{.State}}|{{.Ports}}|{{.Networks}}'`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Container {
    pub name: String,
    pub image: String,
    pub running: bool,
    ports: String,
    networks: Vec<String>,
}

pub fn containers(lines: &[String]) -> Vec<Container> {
    let one = |l: &String| {
        let mut p = l.split('|');
        let (name, image, state) = (p.next()?, p.next()?, p.next()?);
        let (ports, networks) = (p.next()?, p.next()?);
        Some(Container {
            name: name.into(),
            image: image.into(),
            running: state == "running",
            ports: ports.into(),
            networks: networks.split(',').map(String::from).collect(),
        })
    };
    lines.iter().filter_map(one).collect()
}

/// A proxy that runs in Docker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proxy {
    /// To show.
    pub name: String,
    /// Where it finds other containers by name.
    pub network: Option<String>,
}

pub fn proxy(all: &[Container]) -> Option<Proxy> {
    let holds = |c: &&Container| {
        c.running && c.name != CADDY && c.ports.split(", ").any(|p| p.contains(":443->"))
    };
    let c = all.iter().find(holds)?;
    let name = match c.image.contains("nginx-proxy-manager") {
        true => "Nginx Proxy Manager".into(),
        false => c.name.clone(),
    };
    // Docker's own networks know no names.
    let named = |n: &&String| !matches!(n.as_str(), "bridge" | "host" | "none") && network_name(n);
    Some(Proxy {
        name,
        network: c.networks.iter().find(named).cloned(),
    })
}

/// What runs a relay that Octo installed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Way {
    Docker,
    Service,
}

/// A relay on the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    None,
    Ours {
        way: Way,
        version: Option<String>,
        domain: String,
        running: bool,
    },
    /// Set up by hand: Octo leaves it alone.
    ByHand {
        version: Option<String>,
    },
}

/// What `look` found of a relay, next to what it says of the server itself.
#[derive(Debug, Clone)]
pub struct RelayLook {
    pub server: Look,
    pub found: Found,
    /// Docker with Compose, which this user may use.
    pub docker: bool,
    pub proxy: Option<Proxy>,
    /// The Docker network of a proxy that the relay of Octo is in.
    pub network: Option<String>,
    /// Octo set up HTTPS for the relay that is there.
    pub caddy: bool,
    /// Something holds port 80 or 443.
    pub web: bool,
    /// A folder is where the compose file would go.
    in_the_way: bool,
}

fn parse_relay(out: &[String]) -> Option<RelayLook> {
    let server = parse(out)?;
    let of = |k: &str| {
        let mut all = out.iter().filter_map(|l| l.split_once('='));
        all.find(|(key, _)| *key == k).map(|(_, v)| v.trim())
    };
    let yes = |k: &str| of(k) == Some("1");
    let domain = of("domain").and_then(address);
    let tag = |v: &str| numbers(v).map(|_| v.to_owned());
    let found = if yes("in_docker") {
        Found::Ours {
            way: Way::Docker,
            version: of("tag").and_then(tag),
            domain: domain.unwrap_or_default(),
            running: server.running,
        }
    } else if server.unit {
        Found::Ours {
            way: Way::Service,
            version: server.version.clone(),
            domain: domain.unwrap_or_default(),
            running: server.running,
        }
    } else if let Some(v) = of("hand") {
        Found::ByHand {
            version: version(v),
        }
    } else {
        Found::None
    };
    let boxes: Vec<String> = out
        .iter()
        .filter_map(|l| l.strip_prefix("box=").map(String::from))
        .collect();
    let boxes = containers(&boxes);
    Some(RelayLook {
        found,
        docker: yes("docker"),
        proxy: proxy(&boxes),
        network: of("network").filter(|n| network_name(n)).map(String::from),
        caddy: boxes.iter().any(|c| c.name == CADDY),
        web: yes("web"),
        in_the_way: yes("in_the_way"),
        server,
    })
}

/// The ways a relay can be installed there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ways {
    pub docker: bool,
    /// Octo can also set up HTTPS: nothing holds its ports.
    pub https: bool,
    /// And whether the user's services must be allowed to run without a session.
    pub service: Option<bool>,
}

/// How a relay can be installed there, or why it cannot.
pub fn ways(l: &RelayLook) -> Result<Ways, &'static str> {
    if l.server.os != "Linux" {
        return Err("Octo can be installed over SSH on Linux only");
    }
    if l.server.busy {
        return Err("The port the relay uses (7443) is taken on this server");
    }
    // The image is for this processor only.
    let docker = l.docker && l.server.arch == "x86_64" && !l.in_the_way;
    let service = plan(&l.server);
    match (docker, service) {
        (false, Err(why)) => Err(why),
        (docker, service) => Ok(Ways {
            docker,
            https: docker && !l.web && l.proxy.is_none(),
            service: service.ok().map(|p| p.linger),
        }),
    }
}

impl RelayLook {
    /// Where the relay in Docker is reached by the proxy that is there.
    pub fn front(&self) -> Front {
        match self.proxy.as_ref().and_then(|p| p.network.clone()) {
            Some(n) => Front::Network(n),
            None => Front::Loopback,
        }
    }
}

/// The calls of `relay.sh`, for a [`Server`] that is `of_relay`.
impl Server {
    pub async fn look_relay(&self, port: u16) -> Result<RelayLook, InstallError> {
        let mut out = Vec::new();
        let port = port.to_string();
        let vars = [("port", port.as_str())];
        let done = self.call("look", &vars, QUICK, &mut |l| out.push(l)).await;
        match (parse_relay(&out), done) {
            (Some(l), _) => Ok(l),
            (None, Err(InstallError::Lost)) => Err(InstallError::Lost),
            _ => Err(InstallError::Failed(
                "Octo can be installed over SSH on Linux only".into(),
            )),
        }
    }

    /// Writes the compose file and downloads what it names.
    pub async fn pull(&self, text: &str, log: Log<'_>) -> Result<(), InstallError> {
        self.call("pull", &[("text", text)], DOWNLOAD, log).await
    }

    pub async fn up(&self, log: Log<'_>) -> Result<(), InstallError> {
        let port = PORT.to_string();
        self.call("up", &[("port", &port)], QUICK * 2, log).await
    }

    /// Like `service`, for the relay of this domain.
    pub async fn relay_service(
        &self,
        port: u16,
        domain: &str,
        linger: bool,
        log: Log<'_>,
    ) -> Result<(), InstallError> {
        let port = port.to_string();
        let linger = if linger { "1" } else { "0" };
        let vars = [
            ("port", port.as_str()),
            ("domain", domain),
            ("linger", linger),
        ];
        self.call("service", &vars, QUICK * 2, log).await
    }

    /// The compose file as it is there.
    pub async fn compose_file(&self) -> Result<String, InstallError> {
        let mut out = Vec::new();
        self.call("compose_file", &[], QUICK, &mut |l| out.push(l))
            .await?;
        let at = out.iter().position(|l| l == "octo-file");
        let lines = at.map(|i| out.split_off(i + 1)).unwrap_or_default();
        Ok(lines.join("\n") + "\n")
    }

    /// Also starts one that is stopped.
    pub async fn restart_relay(&self, log: Log<'_>) -> Result<(), InstallError> {
        let port = PORT.to_string();
        let vars = [("port", port.as_str())];
        self.call("restart_relay", &vars, QUICK * 2, log).await
    }

    pub async fn remove_relay(&self, log: Log<'_>) -> Result<(), InstallError> {
        self.call("remove", &[], QUICK * 2, log).await
    }

    pub async fn log_relay(&self) -> Result<Vec<String>, InstallError> {
        let mut out = Vec::new();
        self.call("log_relay", &[], QUICK, &mut |l| out.push(l))
            .await?;
        Ok(out)
    }

    /// The relay code: what devices need to use the relay.
    pub async fn relay_code(&self) -> Result<Secret, InstallError> {
        let mut out = Vec::new();
        self.call("code", &[], QUICK, &mut |l| out.push(l)).await?;
        let of = |k: &str| out.iter().find_map(|l| l.strip_prefix(k));
        let key = of("key=").filter(|k| {
            !k.is_empty()
                && k.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.~".contains(&b))
        });
        match (of("domain=").and_then(address), key) {
            (Some(d), Some(k)) => Ok(Secret::new(format!("wss://{d}/relay?key={k}"))),
            _ => Err(InstallError::Failed("the relay has no key yet".into())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_is_a_domain_and_nothing_else() {
        for (given, is) in [
            ("relay.example.com", "relay.example.com"),
            (" Relay.Example.com. ", "relay.example.com"),
            ("https://relay.example.com/", "relay.example.com"),
            ("wss://relay.example.com/relay", "relay.example.com"),
            ("a-b.example.co", "a-b.example.co"),
        ] {
            assert_eq!(address(given).as_deref(), Some(is), "{given}");
        }
        for bad in [
            "",
            "relay",
            "192.0.2.1",
            "relay.example.com:8443",
            "relay.example.com/other",
            "relay.example.com?key=x",
            "a..b.com",
            "-a.example.com",
            "a.example.com\", \"--relay-max-rate",
            "a.example.com\n",
            "a b.example.com",
            "\u{440}elay.example.com",
        ] {
            let got = address(bad);
            // Space around it, a line end too, is only trimmed.
            if bad == "a.example.com\n" {
                assert_eq!(got.as_deref(), Some("a.example.com"));
            } else {
                assert_eq!(got, None, "{bad:?}");
            }
        }
    }

    #[test]
    fn the_compose_file_joins_the_network_of_the_proxy() {
        let c = compose(
            "relay.example.com",
            "0.2.31",
            &Front::Network("npm_default".into()),
        )
        .unwrap();
        assert!(c.starts_with(MARK));
        assert!(c.contains("image: ghcr.io/brutalya/octo-relay:0.2.31\n"));
        assert!(c.contains(r#""--relay-public-url", "wss://relay.example.com/relay""#));
        assert!(c.contains(r#""--relay-secret-file", "/data/relay-secret""#));
        assert!(c.contains("name: \"npm_default\"\n    external: true"));
        assert!(!c.contains("ports:") && !c.contains("caddy"));
        assert!(!c.contains("docker.sock"), "no updater");
    }

    #[test]
    fn without_a_proxy_network_only_loopback_is_open() {
        let c = compose("relay.example.com", "0.2.31", &Front::Loopback).unwrap();
        assert!(c.contains("\"127.0.0.1:7443:7443\""));
        assert!(!c.contains("external") && !c.contains("caddy"));
    }

    #[test]
    fn caddy_is_the_only_one_open_when_octo_sets_up_https() {
        let c = compose("relay.example.com", "0.2.31", &Front::Caddy).unwrap();
        assert!(c.contains(r#"["caddy", "reverse-proxy", "--from", "relay.example.com", "--to", "octo-relay:7443"]"#));
        assert!(c.contains("\"80:80\"") && c.contains("\"443:443\""));
        assert!(!c.contains("7443:7443"));
        assert!(c.contains("caddy-data:/data"), "the certificate is kept");
    }

    #[test]
    fn nothing_from_a_server_or_a_user_gets_into_the_file_unchecked() {
        let net = |n: &str| compose("relay.example.com", "0.2.31", &Front::Network(n.into()));
        assert_eq!(net("x\"\n    evil: true"), None);
        assert_eq!(net(""), None);
        assert_eq!(compose("a b", "0.2.31", &Front::Loopback), None);
        assert_eq!(
            compose("relay.example.com", "latest", &Front::Loopback),
            None
        );
    }

    #[test]
    fn an_update_changes_the_version_and_nothing_else() {
        let front = Front::Network("npm_default".into());
        let old = compose("relay.example.com", "0.2.30", &front).unwrap();
        let new = compose("relay.example.com", "0.2.31", &front).unwrap();
        assert_eq!(with_version(&old, "0.2.31").as_deref(), Some(new.as_str()));
        // What the user added stays.
        let own = old.replace("restart: unless-stopped", "restart: always");
        assert!(
            with_version(&own, "0.2.31")
                .unwrap()
                .contains("restart: always")
        );
        // One written by hand is not touched.
        assert_eq!(with_version(old.trim_start_matches(MARK), "0.2.31"), None);
    }

    #[test]
    fn the_proxy_is_the_container_that_holds_443() {
        let ps = |s: &str| containers(&s.lines().map(String::from).collect::<Vec<_>>());
        let all = ps("db|postgres:16|running|5432/tcp|app_default\n\
             npm-app-1|jc21/nginx-proxy-manager:latest|running|0.0.0.0:80-81->80-81/tcp, 0.0.0.0:443->443/tcp, [::]:443->443/tcp|npm_default\n");
        assert_eq!(
            proxy(&all),
            Some(Proxy {
                name: "Nginx Proxy Manager".into(),
                network: Some("npm_default".into())
            })
        );
        // Names are not known in Docker's own network.
        let plain = ps("web|nginx:1|running|0.0.0.0:443->443/tcp|bridge");
        assert_eq!(
            proxy(&plain),
            Some(Proxy {
                name: "web".into(),
                network: None
            })
        );
        let stopped = ps("web|nginx:1|exited|0.0.0.0:443->443/tcp|web_default");
        assert_eq!(proxy(&stopped), None);
        assert_eq!(proxy(&ps("x|y|running|0.0.0.0:8443->443/tcp|n")), None);
        let own = "octo-relay-caddy|caddy:2-alpine|running|0.0.0.0:443->443/tcp|octo_default";
        assert_eq!(proxy(&ps(own)), None, "it is part of the relay");
        assert_eq!(proxy(&ps("x|y|running|0.0.0.0:1443->1443/tcp|n")), None);
    }

    fn seen(more: &str) -> RelayLook {
        let base = "octo-look\nos=Linux\narch=x86_64\nservices=1\nfetch=1\nsum=1\nport=7443\n";
        let all: Vec<String> = format!("{base}{more}octo-end")
            .lines()
            .map(String::from)
            .collect();
        parse_relay(&all).unwrap()
    }

    #[test]
    fn relays_of_octo_and_others_are_told_apart() {
        assert_eq!(seen("").found, Found::None);
        let d = seen("docker=1\nin_docker=1\ndomain=relay.example.com\nrunning=1\ntag=0.2.30\n");
        assert_eq!(
            d.found,
            Found::Ours {
                way: Way::Docker,
                version: Some("0.2.30".into()),
                domain: "relay.example.com".into(),
                running: true
            }
        );
        let s = seen("unit=1\nversion=octo-server 0.2.31\ndomain=relay.example.com\n");
        assert!(matches!(
            s.found,
            Found::Ours {
                way: Way::Service,
                running: false,
                ..
            }
        ));
        assert_eq!(
            seen("hand=octo-server 0.2.28\n").found,
            Found::ByHand {
                version: Some("0.2.28".into())
            }
        );
        assert_eq!(seen("hand=\n").found, Found::ByHand { version: None });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_port_held_on_ipv6_is_held() {
        let l = std::net::TcpListener::bind("[::]:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let held = || {
            let text = format!(
                "{}\n{}\nheld {port}",
                include_str!("install.sh"),
                crate::install::RELAY
            );
            let mut c = std::process::Command::new("sh");
            c.args(["-c", &text]).status().unwrap().success()
        };
        assert!(held());
        drop(l);
        assert!(!held());
    }

    #[test]
    fn the_script_knows_the_mark_of_the_file() {
        assert!(crate::install::RELAY.contains(&format!("\nmark='{MARK}'\n")));
    }

    #[test]
    fn the_ways_depend_on_the_server() {
        let w = |m: &str| ways(&seen(m)).unwrap();
        assert_eq!(
            w(""),
            Ways {
                docker: false,
                https: false,
                service: Some(true)
            }
        );
        assert_eq!(
            w("docker=1\nlinger=1\n"),
            Ways {
                docker: true,
                https: true,
                service: Some(false)
            }
        );
        assert!(!w("docker=1\nweb=1\n").https, "someone holds the ports");
        let npm = "docker=1\nbox=npm|x|running|0.0.0.0:443->443/tcp|npm_default\n";
        assert!(!w(npm).https, "however Docker holds them");
        assert!(!w("docker=1\nin_the_way=1\n").docker);
        let mut arm = seen("docker=1\n");
        arm.server.arch = "aarch64".into();
        assert!(!ways(&arm).unwrap().docker, "there is no image for it");
        let mut plain = seen("docker=1\n");
        plain.server.services = false;
        assert_eq!(ways(&plain).unwrap().service, None, "Docker is enough");
        assert!(ways(&seen("busy=1\n")).unwrap_err().contains("7443"));
    }
}
