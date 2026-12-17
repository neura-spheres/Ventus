use anyhow::Result;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;

const DONE_PAGE: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>Ventus</title>
<style>html,body{height:100%;margin:0}body{display:flex;align-items:center;justify-content:center;background:#0d0f13;color:#e8e8ea;font-family:system-ui,Segoe UI,sans-serif}
.box{text-align:center}.box h1{font-size:18px;font-weight:600;margin:0 0 6px}.box p{font-size:13px;color:#9aa0a6;margin:0}</style></head>
<body><div class="box"><h1>You're signed in</h1><p>You can close this window and return to Ventus.</p></div></body></html>"#;

pub fn bind() -> Result<(TcpListener, u16)> {
    let std_listener = std::net::TcpListener::bind(("127.0.0.1", 0u16))?;
    std_listener.set_nonblocking(true)?;
    let port = std_listener.local_addr()?.port();
    let listener = TcpListener::from_std(std_listener)?;
    Ok((listener, port))
}

/// Serves the sign-in page and takes the first POST to `/complete?state=<state>` from it, so a
/// web page cannot sign Ventus in to another account while the user signs in.
/// `state` is in the served page only: a site that posts here cannot read it (no CORS), and the
/// Host check stops DNS rebinding from reading the page under the site's own name.
pub async fn serve(
    listener: TcpListener,
    port: u16,
    state: String,
    html: String,
    tx: oneshot::Sender<String>,
) {
    let mut tx = Some(tx);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(300);
    // The sign-in window opens http://localhost:<port>/ (the host Firebase allows by default).
    let own_host = format!("localhost:{port}");
    let own_origin = format!("http://{own_host}");
    let complete_path = format!("/complete?state={state}");
    loop {
        let accepted = tokio::time::timeout_at(deadline, listener.accept()).await;
        let Ok(Ok((mut stream, _))) = accepted else {
            break;
        };
        let Some(req) = read_request(&mut stream).await else {
            respond(
                &mut stream,
                "400 Bad Request",
                "text/plain; charset=utf-8",
                "bad request",
            )
            .await;
            continue;
        };
        let (method, path, body) = (req.method, req.path, req.body);
        if req.host.as_deref() != Some(own_host.as_str()) {
            respond(
                &mut stream,
                "403 Forbidden",
                "text/plain; charset=utf-8",
                "forbidden",
            )
            .await;
            continue;
        }
        if method == "POST" && path.starts_with("/complete") {
            if path != complete_path || req.origin.as_deref() != Some(own_origin.as_str()) {
                respond(
                    &mut stream,
                    "403 Forbidden",
                    "text/plain; charset=utf-8",
                    "forbidden",
                )
                .await;
                continue;
            }
            respond(&mut stream, "200 OK", "text/html; charset=utf-8", DONE_PAGE).await;
            if let Some(sender) = tx.take() {
                let _ = sender.send(body);
            }
            break;
        } else if method == "OPTIONS" {
            respond(
                &mut stream,
                "204 No Content",
                "text/plain; charset=utf-8",
                "",
            )
            .await;
        } else if method == "GET" {
            respond(&mut stream, "200 OK", "text/html; charset=utf-8", &html).await;
        } else {
            respond(
                &mut stream,
                "404 Not Found",
                "text/plain; charset=utf-8",
                "not found",
            )
            .await;
        }
    }
}

fn find_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

struct Request {
    method: String,
    path: String,
    host: Option<String>,
    origin: Option<String>,
    body: String,
}

async fn read_request(stream: &mut TcpStream) -> Option<Request> {
    let mut data: Vec<u8> = Vec::new();
    let mut tmp = [0u8; 8192];
    let header_end;
    loop {
        let n = stream.read(&mut tmp).await.ok()?;
        if n == 0 {
            return None;
        }
        data.extend_from_slice(&tmp[..n]);
        if let Some(pos) = find_subsequence(&data, b"\r\n\r\n") {
            header_end = pos + 4;
            break;
        }
        if data.len() > 1_000_000 {
            return None;
        }
    }
    let head = String::from_utf8_lossy(&data[..header_end]).to_string();
    let mut lines = head.lines();
    let request_line = lines.next()?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next()?.to_string();
    let path = parts.next()?.to_string();
    let mut content_length = 0usize;
    let mut host = None;
    let mut origin = None;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        match name.trim().to_ascii_lowercase().as_str() {
            "content-length" => content_length = value.parse().unwrap_or(0),
            "host" => host = Some(value.to_string()),
            "origin" => origin = Some(value.to_string()),
            _ => {}
        }
    }
    // The sign-in result is a few KB; a bigger body is not the sign-in page.
    if content_length > 1_000_000 {
        return None;
    }
    while data.len() < header_end + content_length {
        let n = stream.read(&mut tmp).await.ok()?;
        if n == 0 {
            break;
        }
        data.extend_from_slice(&tmp[..n]);
    }
    let end = (header_end + content_length).min(data.len());
    let body = String::from_utf8_lossy(&data[header_end..end]).to_string();
    Some(Request {
        method,
        path,
        host,
        origin,
        body,
    })
}

async fn respond(stream: &mut TcpStream, status: &str, content_type: &str, body: &str) {
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.flush().await;
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    async fn send(port: u16, request: String) -> String {
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut out = String::new();
        let _ = stream.read_to_string(&mut out).await;
        out.lines().next().unwrap_or_default().to_string()
    }

    fn post(path: &str, host: &str, origin: &str, body: &str) -> String {
        format!(
            "POST {path} HTTP/1.1\r\nHost: {host}\r\nOrigin: {origin}\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
    }

    #[tokio::test]
    async fn only_the_served_sign_in_page_can_complete() {
        let (listener, port) = super::bind().unwrap();
        let (tx, mut rx) = tokio::sync::oneshot::channel();
        tokio::spawn(super::serve(listener, port, "s1".into(), "page".into(), tx));
        let host = format!("localhost:{port}");
        let origin = format!("http://{host}");

        // A web page that guesses the port but cannot read the page's token.
        let forged = send(
            port,
            post("/complete", &host, "https://evil.example", "attacker"),
        )
        .await;
        assert!(forged.contains("403"), "{forged}");
        let no_state = send(port, post("/complete", &host, &origin, "attacker")).await;
        assert!(no_state.contains("403"), "{no_state}");
        let wrong_origin = send(
            port,
            post(
                "/complete?state=s1",
                &host,
                "https://evil.example",
                "attacker",
            ),
        )
        .await;
        assert!(wrong_origin.contains("403"), "{wrong_origin}");
        // DNS rebinding reaches the port under the attacker's host name.
        let rebound = send(
            port,
            format!("GET / HTTP/1.1\r\nHost: evil.example:{port}\r\n\r\n"),
        )
        .await;
        assert!(rebound.contains("403"), "{rebound}");
        assert!(rx.try_recv().is_err());

        let page = send(port, format!("GET / HTTP/1.1\r\nHost: {host}\r\n\r\n")).await;
        assert!(page.contains("200"), "{page}");
        let done = send(port, post("/complete?state=s1", &host, &origin, "result")).await;
        assert!(done.contains("200"), "{done}");
        assert_eq!(rx.await.unwrap(), "result");
    }
}
