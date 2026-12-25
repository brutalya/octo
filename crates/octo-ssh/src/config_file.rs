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

/// The line up to a `#` that starts a word outside quotes.
fn without_comment(line: &str) -> &str {
    let (mut quoted, mut word_start) = (false, true);
    for (i, c) in line.char_indices() {
        match c {
            '"' => quoted = !quoted,
            '#' if word_start && !quoted => return &line[..i],
            _ => {}
        }
        word_start = c.is_whitespace();
    }
    line
}

/// An `IdentityFile` as the host store takes it; `None` for other tokens, relative paths and
/// `none`.
fn key_path(v: &str) -> Option<String> {
    let v = match v.strip_prefix("%d/") {
        Some(rest) => format!("~/{rest}"),
        None => v.to_string(),
    };
    if v.replace("%%", "").contains('%') {
        return None;
    }
    let v = v.replace("%%", "%");
    crate::client::expand(&v).map(|_| v)
}

/// `Key value` or `Key=value`, the value possibly in double quotes.
fn split(line: &str) -> Option<(String, &str)> {
    let line = without_comment(line).trim();
    if line.is_empty() {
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
                            other_key: false,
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
                let port = value.parse::<u16>().unwrap_or(0);
                for s in hosts {
                    match key.as_str() {
                        "hostname" if s.host == s.name => s.host = value.replace("%h", &s.name),
                        "user" if s.user.is_none() => s.user = Some(value.clone()),
                        "identityfile" if s.key.is_none() => {
                            s.key = key_path(&value);
                            s.other_key = s.key.is_none();
                        }
                        "port" if !port_set => s.port = port,
                        _ => {}
                    }
                }
                port_set |= key == "port";
            }
        }
    }
    // A port that is none: offering another one could reach another server.
    out.retain(|s| s.port > 0);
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
            other_key: false,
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
    fn comments_end_a_line_and_a_bad_port_offers_nothing() {
        let got = parse(
            "Host build # ci box\n User ann # work\n Port 2222 # behind NAT\n IdentityFile \"~/a #b\" # x\nHost odd\n Port 99999\nHost c#d\n",
        );
        let names: Vec<&str> = got.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["build", "c#d"]);
        assert_eq!((got[0].user.as_deref(), got[0].port), (Some("ann"), 2222));
        assert_eq!(got[0].key.as_deref(), Some("~/a #b"));
    }

    #[test]
    fn only_key_paths_the_store_takes_are_offered() {
        for (file, want) in [
            ("%d/.ssh/work", Some("~/.ssh/work")),
            ("~/.ssh/100%%", Some("~/.ssh/100%")),
            ("~/.ssh/%h", None),
            ("id_rsa", None),
            ("none", None),
        ] {
            let got = parse(&format!("Host a\nIdentityFile {file}"));
            assert_eq!(got[0].key.as_deref(), want, "{file}");
            assert_eq!(got[0].other_key, want.is_none(), "{file}");
        }
    }

    #[test]
    fn odd_files_do_not_panic() {
        for t in ["", "Host", "User x", "=", "Host \"\"", "Host a\nPort 99999"] {
            parse(t);
        }
    }
}
