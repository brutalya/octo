//! A small web app as a server runs it: a page, and an upgrade that echoes.
#![allow(dead_code)]
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// Serves until the test ends; `extra`: header lines of the page.
pub async fn serve(extra: &'static str) -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((s, _)) = l.accept().await {
            tokio::spawn(answer(s, extra));
        }
    });
    port
}

async fn answer(mut s: TcpStream, extra: &str) {
    let Some(head) = head(&mut s).await else {
        return;
    };
    if head.to_ascii_lowercase().contains("upgrade: websocket") {
        let go =
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n";
        s.write_all(go.as_bytes()).await.unwrap();
        let (mut r, mut w) = s.split();
        let _ = tokio::io::copy(&mut r, &mut w).await;
        return;
    }
    let path = head.split(' ').nth(1).unwrap_or_default();
    let body = format!("page {path}");
    let page = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n{extra}Connection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = s.write_all(page.as_bytes()).await;
}

async fn head(s: &mut TcpStream) -> Option<String> {
    let mut b = Vec::new();
    while !b.ends_with(b"\r\n\r\n") {
        b.push(s.read_u8().await.ok()?);
    }
    Some(String::from_utf8_lossy(&b).into_owned())
}

/// The whole answer; empty when the connection is closed without one.
pub async fn get(port: u16, path: &str) -> String {
    let Ok(mut s) = TcpStream::connect(("127.0.0.1", port)).await else {
        return String::new();
    };
    let ask = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n");
    let _ = s.write_all(ask.as_bytes()).await;
    let mut out = Vec::new();
    let _ = s.read_to_end(&mut out).await;
    String::from_utf8_lossy(&out).into_owned()
}

/// An open WebSocket, as far as the bytes go.
pub async fn upgrade(port: u16) -> TcpStream {
    let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let ask = format!(
        "GET /ws HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n"
    );
    s.write_all(ask.as_bytes()).await.unwrap();
    assert!(head(&mut s).await.unwrap().starts_with("HTTP/1.1 101"));
    s
}

pub async fn echoes(s: &mut TcpStream, text: &str) {
    s.write_all(text.as_bytes()).await.unwrap();
    let mut b = vec![0; text.len()];
    s.read_exact(&mut b).await.unwrap();
    assert_eq!(b, text.as_bytes());
}

/// The stream ends soon.
pub async fn ends(mut s: TcpStream) {
    let mut rest = Vec::new();
    let end = tokio::time::timeout(std::time::Duration::from_secs(20), s.read_to_end(&mut rest));
    let _ = end.await.expect("the stream went on");
    assert!(rest.is_empty());
}

/// Nothing listens there any more.
pub async fn closed(port: u16) {
    for _ in 0..200 {
        if TcpStream::connect(("127.0.0.1", port)).await.is_err() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("port {port} is still open");
}
