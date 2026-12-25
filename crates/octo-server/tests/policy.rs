use octo_core::providers::ProviderKind;
use octo_core::storage::Space;
use octo_net::membership::Trust;
use octo_server::policy::{
    TunnelReq, body_agent_fields, body_touches_private, filter_thread_list, path_allowed,
    sanitize_forwarded_headers, thread_id, tunnel_allows as allows,
};

/// Trust/agents matrix helper: existing tests grant agents so they keep testing trust only.
fn tunnel_allows(t: Trust, r: &TunnelReq) -> bool {
    allows(t, true, r)
}

fn req<'a>(method: &'a str, path: &'a str) -> TunnelReq<'a> {
    TunnelReq {
        method,
        path,
        thread_space: None,
        thread_provider: None,
        body_private: false,
        body_agents: false,
    }
}

#[test]
fn full_trust_allows_everything_here() {
    let mut r = req("GET", "/api/files/private");
    assert!(tunnel_allows(Trust::Full, &r));
    r.thread_space = Some(Space::Private);
    r.body_private = true;
    assert!(tunnel_allows(Trust::Full, &r));
}

#[test]
fn public_trust_matrix() {
    let p = Trust::Public;
    // Public data and non-space routes are fine.
    for (m, path) in [
        ("GET", "/api/threads"),
        ("POST", "/api/threads"),
        ("GET", "/api/providers"),
        ("GET", "/api/providers/ollama/models"),
        ("GET", "/api/files/public"),
        ("POST", "/api/files/public"),
        ("GET", "/api/files/public/content"),
        ("GET", "/api/import/claude/sessions"),
        ("POST", "/api/import/claude"),
    ] {
        assert!(tunnel_allows(p, &req(m, path)), "{m} {path}");
    }
    // Private files, every verb and sub-route.
    for (m, path) in [
        ("GET", "/api/files/private"),
        ("POST", "/api/files/private"),
        ("PATCH", "/api/files/private"),
        ("DELETE", "/api/files/private"),
        ("GET", "/api/files/private/content"),
        ("POST", "/api/files/private/dir"),
    ] {
        assert!(!tunnel_allows(p, &req(m, path)), "{m} {path}");
    }
    // Private threads: every route addressing one.
    for (m, path) in [
        ("GET", "/api/threads/t1/messages"),
        ("POST", "/api/threads/t1/messages"),
        ("POST", "/api/threads/t1/cancel"),
        ("PATCH", "/api/threads/t1"),
        ("DELETE", "/api/threads/t1"),
    ] {
        let mut r = req(m, path);
        r.thread_space = Some(Space::Private);
        assert!(!tunnel_allows(p, &r), "{m} {path}");
        r.thread_space = Some(Space::Public);
        assert!(tunnel_allows(p, &r), "{m} {path} public");
        r.thread_space = None; // unknown thread: the router answers 404
        assert!(tunnel_allows(p, &r), "{m} {path} unknown");
    }
    // Bodies naming the private space: thread creation, import, attachments.
    for path in [
        "/api/threads",
        "/api/import/claude",
        "/api/threads/t1/messages",
    ] {
        let mut r = req("POST", path);
        r.body_private = true;
        assert!(!tunnel_allows(p, &r), "{path}");
    }
}

#[test]
fn body_inspection() {
    assert!(body_touches_private(
        br#"{"provider":"ollama","space":"private"}"#
    ));
    assert!(!body_touches_private(
        br#"{"provider":"ollama","space":"public"}"#
    ));
    assert!(body_touches_private(
        br#"{"content":"x","attachments":[{"space":"public","path":"a"},{"space":"private","path":"b"}]}"#
    ));
    assert!(!body_touches_private(
        br#"{"content":"x","attachments":[]}"#
    ));
    // a transfer from Public into Private names it only as its destination
    assert!(body_touches_private(
        br#"{"space":"public","path":"a","to_space":"private"}"#
    ));
    assert!(!body_touches_private(
        br#"{"space":"public","path":"a","to_space":"public"}"#
    ));
    assert!(!body_touches_private(b""));
    // Garbage that contains the word is not JSON the router would accept anyway.
    assert!(!body_touches_private(b"not json private"));
}

#[test]
fn thread_id_from_path() {
    assert_eq!(thread_id("/api/threads/abc/messages"), Some("abc"));
    assert_eq!(thread_id("/api/threads/abc"), Some("abc"));
    assert_eq!(thread_id("/api/threads"), None);
    assert_eq!(thread_id("/api/threads?x=1"), None);
    assert_eq!(thread_id("/api/files/public"), None);
}

#[test]
fn thread_list_is_filtered() {
    let body = br#"[{"id":"a","space":"public","x":1},{"id":"b","space":"private"},{"id":"c","space":"public"}]"#;
    let out = filter_thread_list(body).unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out).unwrap();
    let ids: Vec<_> = v
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["a", "c"]);
    assert_eq!(v[0]["x"], 1);
    // Anything that is not a thread array is refused rather than passed through.
    assert!(filter_thread_list(b"{}").is_none());
    assert!(filter_thread_list(b"xx").is_none());
    assert!(filter_thread_list(br#"[{"id":"a"}]"#).is_none());
}

#[test]
fn sync_routes_denied_for_public_allowed_for_full() {
    for path in [
        "/api/sync/private/manifest",
        "/api/sync/private/blob/00",
        "/api/sync/private/blob/abc?x=1",
    ] {
        assert!(!tunnel_allows(Trust::Public, &req("GET", path)), "{path}");
        assert!(tunnel_allows(Trust::Full, &req("GET", path)), "{path}");
    }
}

#[test]
fn agents_off_denies_cli_use_but_allows_http_providers() {
    for trust in [Trust::Full, Trust::Public] {
        let a = |r: &TunnelReq| allows(trust, false, r);
        // Import, list and run.
        assert!(!a(&req("GET", "/api/import/claude/sessions")));
        assert!(!a(&req("POST", "/api/import/antigravity")));
        // CLI thread: send and patch denied; read, cancel, delete allowed.
        for (m, p, ok) in [
            ("POST", "/api/threads/t1/messages", false),
            ("PATCH", "/api/threads/t1", false),
            ("GET", "/api/threads/t1/messages", true),
            ("POST", "/api/threads/t1/cancel", true),
            ("DELETE", "/api/threads/t1", true),
        ] {
            let mut r = req(m, p);
            r.thread_space = Some(Space::Public);
            r.thread_provider = Some(ProviderKind::Claude);
            assert_eq!(a(&r), ok, "{m} {p}");
            r.thread_provider = Some(ProviderKind::Antigravity);
            assert_eq!(a(&r), ok, "{m} {p} agy");
        }
        // HTTP provider threads stay usable (subject to the trust rules above).
        let mut r = req("POST", "/api/threads/t1/messages");
        r.thread_space = Some(Space::Public);
        r.thread_provider = Some(ProviderKind::Ollama);
        assert!(a(&r));
        // Creating a CLI thread, or setting approval / cwd, is denied.
        let mut r = req("POST", "/api/threads");
        r.body_agents = true;
        assert!(!a(&r));
        assert!(!allows(trust, false, &{
            let mut r = req("PATCH", "/api/threads/t1");
            r.body_agents = true;
            r
        }));
        assert!(
            a(&req("POST", "/api/threads")),
            "plain http thread creation"
        );
        // With agents on, all of it is allowed again.
        let mut r = req("POST", "/api/threads");
        r.body_agents = true;
        assert!(allows(trust, true, &r));
    }
}

#[test]
fn body_agent_fields_detection() {
    for yes in [
        r#"{"provider":"claude","space":"public"}"#,
        r#"{"provider":"antigravity","space":"public"}"#,
        r#"{"provider":"ollama","space":"public","approval":"confirm"}"#,
        r#"{"approval":"auto"}"#,
        r#"{"provider":"ollama","space":"public","cwd":"/tmp"}"#,
    ] {
        assert!(body_agent_fields(yes.as_bytes()), "{yes}");
    }
    for no in [
        r#"{"provider":"ollama","space":"public","model":"m"}"#,
        r#"{"provider":"openrouter","space":"public","model":"m","cwd":null}"#,
        r#"{"content":"hi"}"#,
        "",
        "not json",
    ] {
        assert!(!body_agent_fields(no.as_bytes()), "{no}");
    }
}

#[test]
fn path_allow_list_pins_percent_coupling() {
    for ok in [
        "/api/threads",
        "/api/threads/t/messages?x=1",
        "/api/files/public/content?path=a%20b",
        "/api/sync/private/manifest",
    ] {
        assert!(path_allowed(ok), "{ok}");
    }
    for no in [
        "/api/files/%70rivate",
        "/api/files/%70rivate/content",
        "/api/settings",
        "/api/settings/files/open-with",
        "/api/nodes/x",
        "/api/pairing/invite",
        "/api/threads/../settings",
        "/api/threads/./x",
        "/api",
        "threads",
    ] {
        assert!(!path_allowed(no), "{no}");
    }
}

fn hdrs(v: &[(&str, &str)]) -> Vec<(String, String)> {
    v.iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

fn get<'a>(h: &'a [(String, String)], k: &str) -> Option<&'a str> {
    h.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str())
}

#[test]
fn forwarded_response_headers_are_sanitized() {
    // Active content types are neutralized.
    for ct in [
        "text/html",
        "image/svg+xml",
        "application/xhtml+xml",
        "text/javascript",
        "",
    ] {
        let h = sanitize_forwarded_headers(&hdrs(&[("content-type", ct)]));
        assert_eq!(
            get(&h, "content-type"),
            Some("application/octet-stream"),
            "{ct}"
        );
    }
    for ct in [
        "application/json",
        "text/event-stream",
        "application/octet-stream",
        "text/plain; charset=utf-8",
    ] {
        let h = sanitize_forwarded_headers(&hdrs(&[("content-type", ct)]));
        assert_eq!(get(&h, "content-type"), Some(ct));
    }
    // Missing content type: octet-stream. Always nosniff + sandbox; remote CSP is dropped.
    let h = sanitize_forwarded_headers(&hdrs(&[
        ("content-security-policy", "default-src *"),
        ("x-content-type-options", "none"),
        ("set-cookie", "a=b"),
    ]));
    assert_eq!(get(&h, "content-type"), Some("application/octet-stream"));
    assert_eq!(get(&h, "content-security-policy"), Some("sandbox"));
    assert_eq!(get(&h, "x-content-type-options"), Some("nosniff"));
    assert_eq!(get(&h, "set-cookie"), None);
    assert_eq!(
        h.iter()
            .filter(|(k, _)| k == "content-security-policy")
            .count(),
        1
    );
    // Content-Disposition: only the attachment form survives.
    let h = sanitize_forwarded_headers(&hdrs(&[(
        "content-disposition",
        "attachment; filename=\"a.txt\"",
    )]));
    assert_eq!(
        get(&h, "content-disposition"),
        Some("attachment; filename=\"a.txt\"")
    );
    for bad in ["inline", "inline; filename=x.html", "form-data", ""] {
        let h = sanitize_forwarded_headers(&hdrs(&[("content-disposition", bad)]));
        assert_eq!(get(&h, "content-disposition"), None, "{bad}");
    }
}

#[test]
fn shares_fetch_and_public_fetch_tunnel_policy() {
    let fetch_share =
        "/api/shares/aaaaaaaaaaaaaaaaaaaaaaaaaa/files/bbbbbbbbbbbbbbbbbbbbbbbbbb/fetch";
    assert!(path_allowed(fetch_share));
    assert!(path_allowed("/api/files/public/fetch"));
    assert!(!path_allowed("/api/shares"));
    assert!(!path_allowed(
        "/api/shares/aaaaaaaaaaaaaaaaaaaaaaaaaa/files"
    ));
    assert!(!path_allowed(
        "/api/shares/aaaaaaaaaaaaaaaaaaaaaaaaaa/members"
    ));
    assert!(!path_allowed(
        "/api/shares/aaaaaaaaaaaaaaaaaaaaaaaaaa/files/bbbbbbbbbbbbbbbbbbbbbbbbbb/content"
    ));

    assert!(tunnel_allows(Trust::Full, &req("POST", fetch_share)));
    assert!(!tunnel_allows(Trust::Full, &req("GET", fetch_share)));
    assert!(!tunnel_allows(Trust::Public, &req("POST", fetch_share)));
    assert!(tunnel_allows(
        Trust::Full,
        &req("POST", "/api/files/public/fetch")
    ));
    assert!(tunnel_allows(
        Trust::Public,
        &req("POST", "/api/files/public/fetch")
    ));
}

#[test]
fn message_share_units_extraction_and_fail_closed() {
    use octo_server::policy::{is_thread_messages, message_share_units};

    assert!(is_thread_messages("/api/threads/t1/messages"));
    assert!(is_thread_messages("/api/threads/t1/messages?foo=bar"));
    assert!(!is_thread_messages("/api/threads//messages"));
    assert!(!is_thread_messages("/api/threads/t1"));
    assert!(!is_thread_messages("/api/threads/t1/messages/extra"));

    assert_eq!(message_share_units(br#"{"content":"hi"}"#), Some(vec![]));
    assert_eq!(
        message_share_units(
            br#"{"content":"hi","attachments":[{"space":"private","path":"a.txt"}]}"#
        ),
        Some(vec![])
    );
    assert_eq!(
        message_share_units(
            br#"{"content":"hi","attachments":[{"space":"private","path":"a.txt","unit":null}]}"#
        ),
        Some(vec![])
    );
    assert_eq!(
        message_share_units(
            br#"{"content":"hi","attachments":[{"space":"private","path":"a.txt","unit":"u1","file_id":"f1"}]}"#
        ),
        Some(vec!["u1".into()])
    );
    // Non-JSON, non-object, non-array attachments, non-object attachment, or non-string unit fail closed.
    assert!(message_share_units(b"{not-json").is_none());
    assert!(message_share_units(b"[]").is_none());
    assert!(message_share_units(br#"{"attachments":null}"#).is_none());
    assert!(message_share_units(br#"{"attachments":[123]}"#).is_none());
    assert!(message_share_units(br#"{"attachments":[{"unit":123}]}"#).is_none());
}

#[test]
fn only_file_uploads_stream_through_the_tunnel() {
    use octo_server::policy::is_upload;
    assert!(is_upload("POST", "/api/files/public"));
    assert!(is_upload("POST", "/api/files/private?path=a/b"));
    assert!(!is_upload("GET", "/api/files/public"));
    assert!(!is_upload("POST", "/api/files/public/dir"));
    assert!(!is_upload("POST", "/api/files/public/fetch"));
    assert!(!is_upload("POST", "/api/files/secret"));
    assert!(!is_upload("POST", "/api/threads/t1/messages"));
}

#[test]
fn tunnel_requests_map_to_v2_actions() {
    use octo_net::access::Action::*;
    let cases: [(&str, &str, Option<Space>, &[octo_net::access::Action]); 7] = [
        ("GET", "/api/threads", None, &[ReadPublic]),
        ("POST", "/api/threads", None, &[ChangePublic]),
        (
            "GET",
            "/api/files/private?path=a",
            None,
            &[ReadPublic, ReadPrivate],
        ),
        (
            "DELETE",
            "/api/files/private?path=a",
            None,
            &[ChangePublic, ChangePrivate],
        ),
        (
            "POST",
            "/api/threads/t/messages",
            Some(Space::Private),
            &[ChangePublic, ChangePrivate],
        ),
        ("POST", "/api/import", None, &[ChangePublic, RunAgent]),
        ("POST", "/api/shares/u/files/f/fetch", None, &[ReadPrivate]),
    ];
    for (m, path, space, want) in cases {
        let mut r = req(m, path);
        r.thread_space = space;
        assert_eq!(octo_server::policy::tunnel_actions(&r), want, "{m} {path}");
    }
    assert!(octo_server::policy::tunnel_actions(&req("GET", "/api/shares/u")).is_empty());
}

#[test]
fn a_managed_device_gets_nothing_through_the_tunnel() {
    use octo_net::access::{Caller, PrivateAccess};
    let managed = Caller {
        private: PrivateAccess::Full,
        manages: false,
        agents: true,
    };
    for (m, path) in [
        ("GET", "/api/threads"),
        ("GET", "/api/files/public"),
        ("GET", "/api/files/private"),
        ("POST", "/api/shares/u/files/f/fetch"),
    ] {
        assert!(
            !octo_server::policy::tunnel_allows_caller(managed, &req(m, path)),
            "{m} {path}"
        );
    }
}

#[test]
fn ssh_routes_need_the_remote_shell_action() {
    use octo_net::access::{Action, Caller, PrivateAccess};
    use octo_server::policy::{tunnel_actions, tunnel_allows_caller};
    let routes = [
        ("GET", "/api/ssh/hosts"),
        ("POST", "/api/ssh/hosts"),
        ("PATCH", "/api/ssh/hosts/h1"),
        ("DELETE", "/api/ssh/hosts/h1"),
        ("POST", "/api/ssh/hosts/h1/check"),
        ("POST", "/api/ssh/check"),
        ("POST", "/api/ssh/hosts/h1/terminals"),
        ("POST", "/api/ssh/hosts/h1/ports"),
        ("POST", "/api/ssh/hosts/h1/ports/3000"),
        ("POST", "/api/ssh/hosts/h1/ports/3000/keep"),
        ("CONNECT", "/api/ssh/hosts/h1/ports/3000"),
        ("GET", "/api/ssh/terminals"),
        ("PATCH", "/api/ssh/terminals/t1"),
        ("DELETE", "/api/ssh/terminals/t1"),
        ("GET", "/api/ssh/terminals/t1/output?from=0"),
        ("POST", "/api/ssh/terminals/t1/input"),
        ("POST", "/api/ssh/terminals/t1/size"),
        ("POST", "/api/ssh/hosts/h1/trust-key"),
        ("GET", "/api/ssh/suggestions"),
        ("GET", "/api/ssh/keys"),
        ("POST", "/api/ssh"),
    ];
    let caller = |private, manages, agents| Caller {
        private,
        manages,
        agents,
    };
    for (m, path) in routes {
        let r = req(m, path);
        assert!(path_allowed(path), "{path}");
        assert_eq!(tunnel_actions(&r), vec![Action::RemoteShell], "{m} {path}");
        for agents in [false, true] {
            assert!(tunnel_allows_caller(
                caller(PrivateAccess::Full, true, agents),
                &r
            ));
            assert!(!tunnel_allows_caller(
                caller(PrivateAccess::Full, false, agents),
                &r
            ));
            assert!(!tunnel_allows_caller(
                caller(PrivateAccess::Stores, true, agents),
                &r
            ));
            assert!(!tunnel_allows_caller(
                caller(PrivateAccess::None, true, agents),
                &r
            ));
        }
    }
    assert!(!path_allowed("/api/ssh/%68osts"));
    assert!(!path_allowed("/api/sshx/hosts"));
}

#[test]
fn a_raw_stream_names_a_server_and_a_port() {
    use octo_server::policy::port_stream;
    let path = "/api/ssh/hosts/h1/ports/3000";
    assert_eq!(port_stream("CONNECT", path), Some(("h1", 3000)));
    assert_eq!(port_stream("POST", path), None);
    for bad in [
        "/api/ssh/hosts/h1/ports/0",
        "/api/ssh/hosts/h1/ports/70000",
        "/api/ssh/hosts/h1/ports/192.0.2.1:80",
        "/api/ssh/hosts//ports/80",
        "/api/ssh/hosts/h1/ports/80/keep",
        "/api/threads/h1/ports/80",
    ] {
        assert_eq!(port_stream("CONNECT", bad), None, "{bad}");
    }
    // Opening ports for tabs is each device's own business.
    assert!(!path_allowed("/api/windows/ports"));
}
