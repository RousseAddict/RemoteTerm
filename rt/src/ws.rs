//! Just enough HTTP/1.1 and WebSocket (RFC 6455) for the remote page: read one request, answer
//! it or upgrade it, then exchange frames. Written in-house to keep `rt` free of an async stack
//! and its dependency tree; every size is bounded so a misbehaving client can't exhaust memory.
use std::io::{self, BufRead, Read, Write};

const MAX_HEAD: usize = 8 * 1024;
const MAX_HEADERS: usize = 64;
const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

pub const OP_CONT: u8 = 0x0;
pub const OP_TEXT: u8 = 0x1;
pub const OP_BINARY: u8 = 0x2;
pub const OP_CLOSE: u8 = 0x8;
pub const OP_PING: u8 = 0x9;
pub const OP_PONG: u8 = 0xA;

fn bad(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_string())
}

// ---------------------------------------------------------------------------------------------
// SHA-1 and base64 (only for the WebSocket handshake, as the RFC requires)

pub fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let mut msg = data.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 80];
        for (i, word) in chunk.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5A827999),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let t = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(*wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = t;
        }
        for (hv, v) in h.iter_mut().zip([a, b, c, d, e]) {
            *hv = hv.wrapping_add(v);
        }
    }
    let mut out = [0u8; 20];
    for (i, v) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&v.to_be_bytes());
    }
    out
}

pub fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

/// Decode standard base64 (padding optional). None if it isn't valid base64.
pub fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let s = s.trim_end_matches('=');
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0);
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        acc = (acc << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    (bits < 6).then_some(out)
}

/// `Sec-WebSocket-Accept` for a client's `Sec-WebSocket-Key`.
pub fn accept_key(key: &str) -> String {
    base64(&sha1(format!("{}{WS_GUID}", key.trim()).as_bytes()))
}

// ---------------------------------------------------------------------------------------------
// HTTP

pub struct Request {
    pub method: String,
    /// Path without the query string.
    pub path: String,
    headers: Vec<(String, String)>,
}

impl Request {
    /// Case-insensitive header lookup.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

/// Read one request head (no body: the page only uses GET).
pub fn read_request<R: BufRead>(r: &mut R) -> io::Result<Request> {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() >= MAX_HEAD {
            return Err(bad("request head too large"));
        }
        let mut byte = [0u8; 1];
        if r.read(&mut byte)? == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "connection closed"));
        }
        head.push(byte[0]);
    }
    let text = std::str::from_utf8(&head).map_err(|_| bad("request head is not UTF-8"))?;
    let mut lines = text.split("\r\n");
    let mut first = lines.next().unwrap_or("").split(' ');
    let (Some(method), Some(target), Some(version)) = (first.next(), first.next(), first.next()) else {
        return Err(bad("malformed request line"));
    };
    if !version.starts_with("HTTP/1.") {
        return Err(bad("unsupported HTTP version"));
    }
    let mut headers = Vec::new();
    for line in lines.filter(|l| !l.is_empty()) {
        let (k, v) = line.split_once(':').ok_or_else(|| bad("malformed header"))?;
        if headers.len() >= MAX_HEADERS {
            return Err(bad("too many headers"));
        }
        headers.push((k.trim().to_string(), v.trim().to_string()));
    }
    let path = target.split(['?', '#']).next().unwrap_or("/").to_string();
    Ok(Request { method: method.to_string(), path, headers })
}

/// Send a file as a 200 response, `len` bytes read in chunks (it may be far bigger than what
/// should sit in memory), then let the connection close.
pub fn respond_file<W: Write, R: Read>(w: &mut W, content_type: &str, extra: &[(&str, &str)], body: R, len: u64) -> io::Result<()> {
    let mut head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {len}\r\nConnection: close\r\n\
         X-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\n"
    );
    for (k, v) in extra {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    let mut out = io::BufWriter::with_capacity(64 * 1024, w);
    out.write_all(head.as_bytes())?;
    let sent = io::copy(&mut body.take(len), &mut out)?;
    out.flush()?;
    if sent < len {
        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "the file got shorter while it was sent"));
    }
    Ok(())
}

/// Write a complete response and let the connection close afterwards.
pub fn respond<W: Write>(w: &mut W, status: u16, reason: &str, content_type: &str, extra: &[(&str, &str)], body: &[u8]) -> io::Result<()> {
    let mut head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\
         Cache-Control: no-cache\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\n",
        body.len()
    );
    for (k, v) in extra {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    let mut buf = head.into_bytes();
    buf.extend_from_slice(body);
    w.write_all(&buf)?;
    w.flush()
}

/// `304 Not Modified`: the copy the browser revalidated is still current (no body).
pub fn respond_not_modified<W: Write>(w: &mut W, extra: &[(&str, &str)]) -> io::Result<()> {
    let mut head = String::from("HTTP/1.1 304 Not Modified\r\nConnection: close\r\nCache-Control: no-cache\r\n");
    for (k, v) in extra {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    w.write_all(head.as_bytes())?;
    w.flush()
}

/// Validate an upgrade request and send the 101 answer.
pub fn accept_upgrade<W: Write>(w: &mut W, req: &Request) -> io::Result<()> {
    let upgrade = req.header("upgrade").is_some_and(|v| v.eq_ignore_ascii_case("websocket"));
    let version = req.header("sec-websocket-version") == Some("13");
    let Some(key) = req.header("sec-websocket-key").filter(|k| !k.is_empty()) else {
        return Err(bad("missing Sec-WebSocket-Key"));
    };
    if !upgrade || !version {
        return Err(bad("not a WebSocket upgrade"));
    }
    let resp = format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n",
        accept_key(key)
    );
    w.write_all(resp.as_bytes())?;
    w.flush()
}

// ---------------------------------------------------------------------------------------------
// WebSocket frames

pub enum Message {
    Text(String),
    Binary(Vec<u8>),
    Ping(Vec<u8>),
    Close,
}

/// Reads client messages, reassembling fragments. Pings may arrive between the fragments of a
/// message, so the partial message is kept across calls.
#[derive(Default)]
pub struct Reader {
    partial: Option<(u8, Vec<u8>)>,
}

impl Reader {
    /// Next message (pongs are skipped). Client frames must be masked (RFC 6455 §5.1); `max`
    /// bounds the whole message.
    pub fn read<R: Read>(&mut self, r: &mut R, max: usize) -> io::Result<Message> {
        read_message(r, max, &mut self.partial)
    }
}

fn read_message<R: Read>(r: &mut R, max: usize, partial: &mut Option<(u8, Vec<u8>)>) -> io::Result<Message> {
    loop {
        let mut hdr = [0u8; 2];
        r.read_exact(&mut hdr)?;
        let fin = hdr[0] & 0x80 != 0;
        if hdr[0] & 0x70 != 0 {
            return Err(bad("reserved bits set"));
        }
        let opcode = hdr[0] & 0x0F;
        if hdr[1] & 0x80 == 0 {
            return Err(bad("unmasked client frame"));
        }
        let len = match hdr[1] & 0x7F {
            126 => {
                let mut b = [0u8; 2];
                r.read_exact(&mut b)?;
                u16::from_be_bytes(b) as u64
            }
            127 => {
                let mut b = [0u8; 8];
                r.read_exact(&mut b)?;
                u64::from_be_bytes(b)
            }
            n => n as u64,
        };
        let so_far = partial.as_ref().map_or(0, |(_, d)| d.len()) as u64;
        if len + so_far > max as u64 {
            return Err(bad("message too large"));
        }
        let mut mask = [0u8; 4];
        r.read_exact(&mut mask)?;
        let mut payload = vec![0u8; len as usize];
        r.read_exact(&mut payload)?;
        for (i, b) in payload.iter_mut().enumerate() {
            *b ^= mask[i % 4];
        }
        match opcode {
            OP_CLOSE => return Ok(Message::Close),
            OP_PING | OP_PONG => {
                if !fin || len > 125 {
                    return Err(bad("invalid control frame"));
                }
                if opcode == OP_PING {
                    return Ok(Message::Ping(payload));
                }
            }
            OP_TEXT | OP_BINARY => {
                if partial.is_some() {
                    return Err(bad("new message inside a fragmented one"));
                }
                if fin {
                    return finish(opcode, payload);
                }
                *partial = Some((opcode, payload));
            }
            OP_CONT => {
                let Some((op, mut data)) = partial.take() else {
                    return Err(bad("continuation without a message"));
                };
                data.extend_from_slice(&payload);
                if fin {
                    return finish(op, data);
                }
                *partial = Some((op, data));
            }
            _ => return Err(bad("unknown opcode")),
        }
    }
}

fn finish(opcode: u8, data: Vec<u8>) -> io::Result<Message> {
    if opcode == OP_TEXT {
        String::from_utf8(data).map(Message::Text).map_err(|_| bad("text message is not UTF-8"))
    } else {
        Ok(Message::Binary(data))
    }
}

/// Write one unmasked (server) frame with a single `write_all`.
pub fn write_frame<W: Write>(w: &mut W, opcode: u8, payload: &[u8]) -> io::Result<()> {
    let mut buf = Vec::with_capacity(payload.len() + 10);
    buf.push(0x80 | opcode);
    match payload.len() {
        n if n < 126 => buf.push(n as u8),
        n if n <= 0xFFFF => {
            buf.push(126);
            buf.extend_from_slice(&(n as u16).to_be_bytes());
        }
        n => {
            buf.push(127);
            buf.extend_from_slice(&(n as u64).to_be_bytes());
        }
    }
    buf.extend_from_slice(payload);
    w.write_all(&buf)
}

pub fn write_text<W: Write>(w: &mut W, text: &str) -> io::Result<()> {
    write_frame(w, OP_TEXT, text.as_bytes())
}

/// Escape a string for a JSON string literal.
pub fn json_str(s: &str) -> String {
    crate::json::quote(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    #[test]
    fn sha1_known_vectors() {
        assert_eq!(hex(&sha1(b"")), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(hex(&sha1(b"abc")), "a9993e364706816aba3e25717850c26c9cd0d89d");
        let long = b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq";
        assert_eq!(hex(&sha1(long)), "84983e441c3bd26ebaae4aa1f95129e5e54670f1");
        assert_eq!(hex(&sha1(&vec![b'a'; 1000])), "291e9a6c66994949b57ba5e650361e98fc36b1ba");
    }

    #[test]
    fn base64_decodes_what_it_encodes() {
        for data in [&b""[..], b"f", b"fo", b"foo", b"foob", b"fooba", b"foobar", &[0, 255, 128, 7, 9]] {
            assert_eq!(base64_decode(&base64(data)).as_deref(), Some(data));
        }
        assert_eq!(base64_decode("Zm9vYg").as_deref(), Some(&b"foob"[..]), "padding is optional");
        assert!(base64_decode("Zm9v YmFy").is_none() && base64_decode("Zm9v!").is_none() && base64_decode("Z").is_none());
    }

    #[test]
    fn base64_padding() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn handshake_matches_rfc_example() {
        assert_eq!(accept_key("dGhlIHNhbXBsZSBub25jZQ=="), "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
    }

    fn masked(fin: bool, op: u8, payload: &[u8]) -> Vec<u8> {
        let mask = [1u8, 2, 3, 4];
        let mut f = vec![(if fin { 0x80 } else { 0 }) | op];
        if payload.len() < 126 {
            f.push(0x80 | payload.len() as u8);
        } else {
            f.push(0x80 | 126);
            f.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        }
        f.extend_from_slice(&mask);
        f.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
        f
    }

    #[test]
    fn frames_fragments_and_limits() {
        let mut data = masked(false, OP_TEXT, b"hel");
        data.extend(masked(true, OP_PING, b"p")); // control frame between fragments
        data.extend(masked(true, OP_CONT, b"lo"));
        data.extend(masked(true, OP_BINARY, &[0u8; 300]));
        let mut r = &data[..];
        let mut reader = Reader::default();
        assert!(matches!(reader.read(&mut r, 1024).unwrap(), Message::Ping(p) if p == b"p"));
        assert!(matches!(reader.read(&mut r, 1024).unwrap(), Message::Text(t) if t == "hello"));
        assert!(matches!(reader.read(&mut r, 1024).unwrap(), Message::Binary(b) if b.len() == 300));

        let big = masked(true, OP_BINARY, &[0u8; 300]);
        assert!(Reader::default().read(&mut &big[..], 100).is_err(), "over the limit");
        let unmasked = [0x81u8, 0x01, b'x'];
        assert!(Reader::default().read(&mut &unmasked[..], 100).is_err(), "client frames must be masked");
    }

    #[test]
    fn request_parsing() {
        let raw = b"GET /ws?x=1 HTTP/1.1\r\nHost: mac.local:7681\r\nUpgrade: websocket\r\n\r\nEXTRA";
        let mut r = io::BufReader::new(&raw[..]);
        let req = read_request(&mut r).unwrap();
        assert_eq!((req.method.as_str(), req.path.as_str()), ("GET", "/ws"));
        assert_eq!(req.header("HOST"), Some("mac.local:7681"));
        let mut rest = String::new();
        r.read_to_string(&mut rest).unwrap();
        assert_eq!(rest, "EXTRA", "bytes after the head stay in the reader");
    }

    #[test]
    fn json_escaping() {
        assert_eq!(json_str("a\"b\\c\n\u{1}"), "\"a\\\"b\\\\c\\n\\u0001\"");
    }
}
