use crate::{
    budget::{Budget, Share},
    message::MAX_ID,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use percent_encoding::percent_decode_str;
use sha1::{Digest, Sha1};
use std::{io::ErrorKind, rc::Rc};
use tokio::net::TcpStream;

const USUAL_REQUEST: usize = 1024;
const MAX_REQUEST: usize = 8 * 1024;

pub struct Request {
    pub key: String,
    pub id: String,
    pub token: String,
    /// Bytes that arrived after the request.
    pub rest: Vec<u8>,
}

fn find_field(query: &str, name: &str) -> Option<String> {
    let value = query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .find_map(|(key, value)| (key == name).then_some(value))?
        .replace('+', " ");
    let decoded = percent_decode_str(&value).decode_utf8().ok()?;

    (1..=MAX_ID)
        .contains(&decoded.len())
        .then(|| decoded.into_owned())
}

fn accept_key(key: &[u8]) -> String {
    let hash = Sha1::new()
        .chain_update(key)
        .chain_update(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11")
        .finalize();
    STANDARD.encode(hash)
}

async fn read_request(stream: &TcpStream, budget: &Rc<Budget>) -> Option<(Vec<u8>, usize)> {
    // Silent sockets cost no buffer.
    stream.readable().await.ok()?;
    let mut bytes = Vec::with_capacity(USUAL_REQUEST);
    // Only unusually long requests count, so that many can join at once.
    let share = Share::new(budget);

    loop {
        stream.readable().await.ok()?;
        match stream.try_read_buf(&mut bytes) {
            Ok(0) => return None,
            Ok(_) => {}
            Err(error) if error.kind() == ErrorKind::WouldBlock => continue,
            Err(_) => return None,
        }

        if let Some(end) = bytes.windows(4).position(|part| part == b"\r\n\r\n") {
            return Some((bytes, end + 4));
        }
        if bytes.len() > MAX_REQUEST || !share.resize(bytes.capacity() - USUAL_REQUEST) {
            return None;
        }
    }
}

fn reply(stream: &TcpStream, status: &str) {
    let text = format!("HTTP/1.1 {status}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
    let _ = stream.try_write(text.as_bytes());
}

/// Upgrades to a WebSocket. Answers anything else and returns None.
pub async fn upgrade(stream: &TcpStream, budget: &Rc<Budget>) -> Option<Request> {
    let (bytes, end) = read_request(stream, budget).await?;
    let mut headers = [httparse::EMPTY_HEADER; 64];
    let mut request = httparse::Request::new(&mut headers);
    if request.parse(&bytes[..end]).is_err() {
        reply(stream, "400 Bad Request");
        return None;
    }

    let (path, query) = request.path?.split_once('?').unwrap_or((request.path?, ""));
    let header = |name: &str| {
        request
            .headers
            .iter()
            .find(|header| header.name.eq_ignore_ascii_case(name))
            .map(|header| header.value)
    };

    if path == "/" {
        reply(stream, "200 OK");
        return None;
    }
    if !path.ends_with("/peerjs") {
        reply(stream, "404 Not Found");
        return None;
    }

    let is_websocket = request.method == Some("GET")
        && header("upgrade").is_some_and(|value| value.eq_ignore_ascii_case(b"websocket"))
        && header("sec-websocket-version") == Some(b"13");
    let (true, Some(socket_key), Some(key), Some(id), Some(token)) = (
        is_websocket,
        header("sec-websocket-key"),
        find_field(query, "key"),
        find_field(query, "id"),
        find_field(query, "token"),
    ) else {
        reply(stream, "400 Bad Request");
        return None;
    };

    let response = format!(
        "HTTP/1.1 101 Switching Protocols\r\nupgrade: websocket\r\nconnection: upgrade\r\nsec-websocket-accept: {}\r\n\r\n",
        accept_key(socket_key)
    );
    // The socket is new, so its send buffer has room for all of this.
    stream.try_write(response.as_bytes()).ok()?;

    Some(Request {
        key,
        id,
        token,
        rest: bytes[end..].to_vec(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_the_example_in_the_rfc() {
        assert_eq!(
            accept_key(b"dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }

    #[test]
    fn decodes_fields() {
        let query = "key=k&id=caf%C3%A9+%26+bar&token=";
        assert_eq!(find_field(query, "id").as_deref(), Some("café & bar"));
        assert_eq!(find_field(query, "token"), None);
        assert_eq!(find_field(query, "missing"), None);
    }
}
