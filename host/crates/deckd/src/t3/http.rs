//! One HTTP/1.1 POST to the T3 Code server on this machine, in process.
//!
//! `super::origin_of` admits loopback origins only, so this speaks plain
//! HTTP to `127.0.0.1`, `localhost` or `[::1]` and nothing else: no TLS, no
//! proxy, no redirect. One connection per request (`Connection: close`),
//! read until the body its headers promise is complete: a `Content-Length`,
//! a chunked body's last chunk, or the server closing the connection.
use std::time::Duration;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;

/// The most of a reply that is read.
const BODY_MAX: usize = 8 << 20;
/// Connecting to the local server.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);

/// What came back: the status, the `Mcp-Session-Id` header and the body.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Response {
    pub status: u16,
    pub session: Option<String>,
    pub body: String,
}

/// `http://<loopback>:<port><path>` split into what to connect to, the
/// `Host` header and the request target.
fn split(url: &str) -> Result<(String, u16, String, String), String> {
    let rest = url
        .strip_prefix("http://")
        .ok_or("T3: only a plain loopback origin is used")?;
    let (authority, path) = match rest.find('/') {
        Some(at) => (&rest[..at], &rest[at..]),
        None => (rest, "/"),
    };
    let (host, port) = authority
        .rsplit_once(':')
        .ok_or("T3: the origin has no port")?;
    let port: u16 = port.parse().map_err(|_| "T3: the origin's port")?;
    let connect = match host {
        "127.0.0.1" | "localhost" => host.to_string(),
        "[::1]" => "::1".to_string(),
        _ => return Err("T3: only a loopback origin is used".into()),
    };
    Ok((connect, port, authority.to_string(), path.to_string()))
}

/// POST `body` with `headers`, the whole exchange bounded by `timeout`.
pub(super) async fn post(
    url: &str,
    headers: &[(&str, String)],
    body: &str,
    timeout: Duration,
) -> Result<Response, String> {
    let (connect, port, authority, path) = split(url)?;
    let mut request = format!(
        "POST {path} HTTP/1.1\r\nHost: {authority}\r\nContent-Length: {}\r\nConnection: \
         close\r\n",
        body.len()
    );
    for (name, value) in headers {
        if value.contains(['\r', '\n']) {
            return Err(format!("T3: a {name} header with a line break"));
        }
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    request.push_str("\r\n");
    let exchange = async {
        let mut stream = tokio::time::timeout(
            CONNECT_TIMEOUT,
            TcpStream::connect((connect.as_str(), port)),
        )
        .await
        .map_err(|_| "no answer: connect timed out".to_string())?
        .map_err(|e| format!("no answer: {e}"))?;
        stream
            .write_all(request.as_bytes())
            .await
            .map_err(|e| format!("no answer: {e}"))?;
        stream
            .write_all(body.as_bytes())
            .await
            .map_err(|e| format!("no answer: {e}"))?;
        let mut buf = Vec::new();
        let mut chunk = [0u8; 16 << 10];
        loop {
            if let Some(done) = complete(&buf)? {
                return Ok(done);
            }
            let n = stream
                .read(&mut chunk)
                .await
                .map_err(|e| format!("no answer: {e}"))?;
            if n == 0 {
                return complete_at_eof(&buf);
            }
            buf.extend_from_slice(&chunk[..n]);
            if buf.len() > BODY_MAX {
                return Err("T3: reply too long".into());
            }
        }
    };
    tokio::time::timeout(timeout, exchange)
        .await
        .map_err(|_| "no answer: timed out".to_string())?
}

/// The head of a reply: status, session header, and how the body ends.
struct Head {
    status: u16,
    session: Option<String>,
    length: Option<usize>,
    chunked: bool,
    body_at: usize,
}

fn head(buf: &[u8]) -> Result<Option<Head>, String> {
    let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
        return Ok(None);
    };
    let text = String::from_utf8_lossy(&buf[..end]);
    let mut lines = text.split("\r\n");
    let status = lines
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse().ok())
        .ok_or("T3: not an HTTP reply")?;
    let (mut session, mut length, mut chunked) = (None, None, false);
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        if name.eq_ignore_ascii_case("mcp-session-id") && !value.is_empty() {
            session = Some(value.to_string());
        } else if name.eq_ignore_ascii_case("content-length") {
            length = value.parse().ok();
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            chunked = value.to_ascii_lowercase().contains("chunked");
        }
    }
    Ok(Some(Head {
        status,
        session,
        length,
        chunked,
        body_at: end + 4,
    }))
}

/// The reply, once `buf` holds all of it; `None` while more is to come.
fn complete(buf: &[u8]) -> Result<Option<Response>, String> {
    let Some(head) = head(buf)? else {
        return Ok(None);
    };
    let body = &buf[head.body_at..];
    let body = if head.chunked {
        match dechunk(body)? {
            Some(body) => body,
            None => return Ok(None),
        }
    } else if let Some(length) = head.length {
        if body.len() < length {
            return Ok(None);
        }
        body[..length].to_vec()
    } else if (100..200).contains(&head.status) || head.status == 204 || head.status == 304 {
        Vec::new()
    } else {
        return Ok(None);
    };
    Ok(Some(Response {
        status: head.status,
        session: head.session,
        body: String::from_utf8_lossy(&body).into_owned(),
    }))
}

/// The connection closed: a reply with no length ends here, any other is cut.
fn complete_at_eof(buf: &[u8]) -> Result<Response, String> {
    if let Some(done) = complete(buf)? {
        return Ok(done);
    }
    match head(buf)? {
        Some(head) if !head.chunked && head.length.is_none() => Ok(Response {
            status: head.status,
            session: head.session,
            body: String::from_utf8_lossy(&buf[head.body_at..]).into_owned(),
        }),
        _ => Err("no answer: the reply was cut short".into()),
    }
}

/// A chunked body, once its last chunk is in; `None` while it is not.
fn dechunk(mut rest: &[u8]) -> Result<Option<Vec<u8>>, String> {
    let mut out = Vec::new();
    loop {
        let Some(eol) = rest.windows(2).position(|w| w == b"\r\n") else {
            return Ok(None);
        };
        let size = String::from_utf8_lossy(&rest[..eol]);
        let size = size.split(';').next().unwrap_or_default().trim();
        let size = usize::from_str_radix(size, 16).map_err(|_| "T3: a malformed chunk")?;
        rest = &rest[eol + 2..];
        if size == 0 {
            return Ok(Some(out));
        }
        if rest.len() < size + 2 {
            return Ok(None);
        }
        out.extend_from_slice(&rest[..size]);
        rest = &rest[size + 2..];
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[test]
    fn only_loopback_origins_are_split() {
        assert_eq!(
            split("http://127.0.0.1:3773/mcp").unwrap(),
            (
                "127.0.0.1".into(),
                3773,
                "127.0.0.1:3773".into(),
                "/mcp".into()
            )
        );
        assert_eq!(split("http://[::1]:80/mcp").unwrap().0, "::1");
        assert!(split("http://192.0.2.1:3773/mcp").is_err());
        assert!(split("https://localhost:3773/mcp").is_err());
    }

    #[test]
    fn a_reply_is_complete_by_its_length_its_last_chunk_or_its_status() {
        let sized = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nMcp-Session-Id: s1\r\n\r\n{}";
        let done = complete(sized).unwrap().unwrap();
        assert_eq!((done.status, done.session.as_deref()), (200, Some("s1")));
        assert_eq!(done.body, "{}");
        assert!(complete(&sized[..sized.len() - 1]).unwrap().is_none());
        let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\ndata:\r\n3\r\n {}\r\n0\r\n\r\n";
        assert_eq!(complete(chunked).unwrap().unwrap().body, "data: {}");
        assert!(complete(&chunked[..chunked.len() - 5]).unwrap().is_none());
        let accepted = b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\n\r\n";
        assert_eq!(complete(accepted).unwrap().unwrap().status, 202);
        let open = b"HTTP/1.1 200 OK\r\n\r\nevent: message\ndata: {}\n";
        assert!(complete(open).unwrap().is_none());
        assert_eq!(
            complete_at_eof(open).unwrap().body,
            "event: message\ndata: {}\n"
        );
        assert!(complete_at_eof(&sized[..sized.len() - 1]).is_err());
    }

    /// A chunked event stream from a real socket, then a server that never
    /// answers: the first is read, the second times out.
    #[tokio::test]
    async fn a_post_reads_a_chunked_stream_and_gives_up_on_silence() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let n = stream.read(&mut buf).await.unwrap();
            let request = String::from_utf8_lossy(&buf[..n]).into_owned();
            stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nmcp-session-id: abc\r\n\r\n\
                      10\r\ndata: {\"id\":1}\n\n\r\n0\r\n\r\n",
                )
                .await
                .unwrap();
            // Held open: the last chunk, not the close, ends the reply.
            let (_silent, _) = listener.accept().await.unwrap();
            tokio::time::sleep(Duration::from_secs(5)).await;
            request
        });
        let url = format!("http://127.0.0.1:{port}/mcp");
        let headers = [("Authorization", "Bearer t".to_string())];
        let reply = post(&url, &headers, "{}", Duration::from_secs(5))
            .await
            .unwrap();
        assert_eq!(reply.status, 200);
        assert_eq!(reply.session.as_deref(), Some("abc"));
        assert_eq!(super::super::parse_payload(&reply.body)["id"], 1);
        let started = std::time::Instant::now();
        let silent = post(&url, &headers, "{}", Duration::from_millis(300)).await;
        assert_eq!(silent, Err("no answer: timed out".into()));
        assert!(started.elapsed() < Duration::from_secs(3));
        server.abort();
        let refused = post(
            &url,
            &[("X", "a\r\nb".to_string())],
            "{}",
            Duration::from_secs(1),
        )
        .await;
        assert_eq!(refused, Err("T3: a X header with a line break".into()));
    }
}
