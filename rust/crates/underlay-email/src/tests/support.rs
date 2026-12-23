//! A loopback stand-in for a provider's HTTP API that plays back fixed bytes.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use uuid::Uuid;

use crate::{EmailAddress, EmailContent, OutgoingEmail, UnsubscribeUrl};

/// What the stand-in does once it has read a request.
#[derive(Clone)]
pub(crate) enum Play {
    /// Send a status and JSON body.
    Reply(u16, String),
    /// Send these bytes and close.
    Raw(String),
    /// Read the whole request, then never answer.
    Silence,
    /// Read only the headers, then drop the connection.
    CutDuring,
    /// Read the whole request, then drop the connection.
    CutAfter,
}

pub(crate) type Seen = Arc<Mutex<Vec<String>>>;

pub(crate) async fn provider(play: Play) -> (String, Seen) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let seen = Seen::default();
    let requests = seen.clone();
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            tokio::spawn(answer(socket, play.clone(), requests.clone()));
        }
    });
    (url, seen)
}

async fn answer(mut socket: TcpStream, play: Play, seen: Seen) {
    let mut request = Vec::new();
    let mut buffer = [0; 4096];
    let headers_end = loop {
        match socket.read(&mut buffer).await {
            Ok(0) | Err(_) => return,
            Ok(read) => request.extend_from_slice(&buffer[..read]),
        }
        if let Some(end) = request.windows(4).position(|part| part == b"\r\n\r\n") {
            break end + 4;
        }
    };
    let head = String::from_utf8_lossy(&request[..headers_end]).to_ascii_lowercase();
    if matches!(play, Play::CutDuring) {
        seen.lock().unwrap().push(head);
        return;
    }
    let length: usize = head
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .map_or(0, |length| length.trim().parse().unwrap());
    while request.len() < headers_end + length {
        match socket.read(&mut buffer).await {
            Ok(0) | Err(_) => return,
            Ok(read) => request.extend_from_slice(&buffer[..read]),
        }
    }
    seen.lock()
        .unwrap()
        .push(String::from_utf8_lossy(&request).into_owned());
    let bytes = match play {
        Play::Reply(status, body) => format!(
            "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
             Connection: close\r\n\r\n{body}",
            body.len()
        ),
        Play::Raw(bytes) => bytes,
        Play::Silence => {
            tokio::time::sleep(Duration::from_secs(60)).await;
            return;
        }
        Play::CutDuring | Play::CutAfter => return,
    };
    let _ = socket.write_all(bytes.as_bytes()).await;
    let _ = socket.shutdown().await;
}

/// An address nothing listens on.
pub(crate) async fn closed_port() -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    listener.local_addr().unwrap()
}

/// The JSON body of a recorded request.
pub(crate) fn body(request: &str) -> serde_json::Value {
    let (_, body) = request.split_once("\r\n\r\n").unwrap();
    serde_json::from_str(body).unwrap()
}

pub(crate) const RECIPIENT: &str = "receiver@example.com";
pub(crate) const SECRET_CODE: &str = "code-481516";
pub(crate) const UNSUBSCRIBE: &str = "https://app.example.com/u/token-2342";

pub(crate) fn sender() -> EmailAddress {
    EmailAddress::with_name("sender@example.com", "Acme").unwrap()
}

pub(crate) fn content() -> EmailContent {
    EmailContent::new("Hello", SECRET_CODE)
        .unwrap()
        .with_html(format!("<p>{SECRET_CODE}</p>"))
}

pub(crate) fn service_mail() -> OutgoingEmail {
    let to = EmailAddress::new(RECIPIENT).unwrap();
    OutgoingEmail::service(Uuid::now_v7(), to, content()).unwrap()
}

pub(crate) fn optional_mail() -> OutgoingEmail {
    let to = EmailAddress::new(RECIPIENT).unwrap();
    let link = UnsubscribeUrl::new(UNSUBSCRIBE).unwrap();
    OutgoingEmail::optional(Uuid::now_v7(), to, content(), link).unwrap()
}
