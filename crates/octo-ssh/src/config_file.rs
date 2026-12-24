//! Hosts of an OpenSSH client config: only `Host`, `HostName`, `User`, `Port` and
//! `IdentityFile` are read. Patterns and `Match` blocks are not hosts and are skipped.
use crate::Suggestion;

const MAX_FILE: u64 = 1024 * 1024;

/// The hosts of `~/.ssh/config`; none when there is no such file.
pub fn suggestions() -> Vec<Suggestion> {
    let Some(path) = crate::client::expand("~/.ssh/config") else {
        return Vec::new();
    };
    match std::fs::metadata(&path) {
        Ok(m) if m.is_file() && m.len() <= MAX_FILE => {}
        _ => return Vec::new(),
    }
    std::fs::read_to_string(path)
        .map(|t| parse(&t))
        .unwrap_or_default()
}

/// `Key value` or `Key=value`, the value possibly in double quotes.
fn split(line: &str) -> Option<(String, &str)> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let end = line.find(|c: char| c.is_whitespace() || c == '=')?;
    let (key, rest) = line.split_at(end);
    let rest = rest.trim_start();
    let rest = rest.strip_prefix('=').unwrap_or(rest).trim();
    Some((key.to_ascii_lowercase(), rest))
}

fn unquote(v: &str) -> String {
    v.trim_matches('"').to_string()
}

pub fn parse(text: &str) -> Vec<Suggestion> {
    let mut out: Vec<Suggestion> = Vec::new();
    // Where the hosts of the current block start; `None` outside a usable block.
    let mut block: Option<usize> = None;
    let mut port_set = false;
    for (key, value) in text.lines().filter_map(split) {
        match key.as_str() {
            "match" => block = None,
            "host" => {
                port_set = false;
                block = Some(out.len());
                for name in value.split_whitespace().map(unquote) {
                    let plain = !name.is_empty() && !name.contains(['*', '?', '!']);
                    if plain && !out.iter().any(|s| s.name == name) {
                        out.push(Suggestion {
                            host: name.clone(),
                            name,
                            user: None,
                            port: 22,
                            key: None,
                        });
                    }
                }
            }
            _ => {
                let Some(hosts) = block.and_then(|b| out.get_mut(b..)) else {
                    continue;
                };
                let value = unquote(value);
                // As in OpenSSH, the first value of a key counts.
                let port = value.parse::<u16>().ok().filter(|p| *p > 0);
                for s in hosts {
                    match key.as_str() {
                        "hostname" if s.host == s.name => s.host = value.replace("%h", &s.name),
                        "user" if s.user.is_none() => s.user = Some(value.clone()),
                        "identityfile" if s.key.is_none() => s.key = Some(value.clone()),
                        "port" if !port_set => s.port = port.unwrap_or(22),
                        _ => {}
                    }
                }
                port_set |= key == "port";
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_hosts_and_skips_patterns_and_match() {
        let got = parse(
            r#"
# work
Host build ci
  HostName %h.example.com
  User ann
  Port 2222
  Port 1
  IdentityFile "~/.ssh/work key"
  ProxyCommand nc %h %p

Host *
  User nobody
Host=plain
Host web *.example.org !old
	hostname=10.0.0.5
Match host x
  User root
"#,
        );
        let s = |name: &str, host: &str, user: Option<&str>, port, key: Option<&str>| Suggestion {
            name: name.into(),
            host: host.into(),
            user: user.map(Into::into),
            port,
            key: key.map(Into::into),
        };
        let key = Some("~/.ssh/work key");
        assert_eq!(
            got,
            vec![
                s("build", "build.example.com", Some("ann"), 2222, key),
                s("ci", "ci.example.com", Some("ann"), 2222, key),
                s("plain", "plain", None, 22, None),
                s("web", "10.0.0.5", None, 22, None),
            ]
        );
    }

    #[test]
    fn odd_files_do_not_panic() {
        for t in ["", "Host", "User x", "=", "Host \"\"", "Host a\nPort 99999"] {
            parse(t);
        }
    }
}
