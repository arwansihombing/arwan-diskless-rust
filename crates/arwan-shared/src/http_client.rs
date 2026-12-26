//! Minimal zero-dependency HTTP/1.1 LAN client (`std::net::TcpStream`)
//! for `arwan-client-agent` and `arwan-image-tool` streaming chunk uploads.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct HttpClientResponse {
    pub status: u16,
    pub body: String,
}

fn parse_host_port(server: &str) -> Result<(String, u16), String> {
    let trimmed = server
        .trim()
        .strip_prefix("http://")
        .unwrap_or(server.trim())
        .trim_end_matches('/');
    if let Some((h, p)) = trimmed.split_once(':') {
        let port = p
            .parse::<u16>()
            .map_err(|_| format!("Port server tidak valid: '{}'", p))?;
        Ok((h.to_string(), port))
    } else {
        Ok((trimmed.to_string(), 8080))
    }
}

fn read_response(stream: &mut TcpStream) -> Result<HttpClientResponse, String> {
    let mut raw = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => raw.extend_from_slice(&buf[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
            Err(e) if e.kind() == std::io::ErrorKind::TimedOut => break,
            Err(e) => return Err(format!("Gagal membaca respons HTTP: {}", e)),
        }
    }

    let Some(header_end) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return Err("Respons HTTP tidak memiliki terminator header".to_string());
    };
    let head = String::from_utf8_lossy(&raw[..header_end]);
    let status: u16 = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| "Status line HTTP tidak valid".to_string())?;
    let body = String::from_utf8_lossy(&raw[header_end + 4..]).to_string();
    Ok(HttpClientResponse { status, body })
}

fn send_request(
    server: &str,
    method: &str,
    path: &str,
    token: &str,
    content_type: &str,
    body: &[u8],
    timeout_secs: u64,
) -> Result<HttpClientResponse, String> {
    let (host, port) = parse_host_port(server)?;
    let addr = format!("{}:{}", host, port);
    let mut stream = TcpStream::connect(&addr)
        .map_err(|e| format!("Gagal konek ke {}: {}", addr, e))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(timeout_secs)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(timeout_secs)));

    let req_head = format!(
        "{method} {path} HTTP/1.1\r\n\
         Host: {host}:{port}\r\n\
         X-Arwan-Token: {token}\r\n\
         Content-Type: {content_type}\r\n\
         Content-Length: {len}\r\n\
         Connection: close\r\n\r\n",
        len = body.len()
    );

    stream
        .write_all(req_head.as_bytes())
        .map_err(|e| format!("Gagal kirim header HTTP: {}", e))?;
    if !body.is_empty() {
        stream
            .write_all(body)
            .map_err(|e| format!("Gagal kirim body HTTP: {}", e))?;
    }
    stream
        .flush()
        .map_err(|e| format!("Gagal flush HTTP stream: {}", e))?;

    read_response(&mut stream)
}

pub fn http_get(server: &str, path: &str, token: &str) -> Result<HttpClientResponse, String> {
    send_request(server, "GET", path, token, "text/plain", &[], 15)
}

pub fn http_get_bytes(server: &str, path: &str, token: &str) -> Result<(u16, Vec<u8>), String> {
    let (host, port) = parse_host_port(server)?;
    let addr = format!("{}:{}", host, port);
    let mut stream = TcpStream::connect(&addr)
        .map_err(|e| format!("Gagal konek ke {}: {}", addr, e))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: {host}:{port}\r\nX-Arwan-Token: {token}\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).map_err(|e| e.to_string())?;
    stream.flush().map_err(|e| e.to_string())?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).map_err(|e| e.to_string())?;
    let Some(header_end) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return Err("Respons HTTP tidak lengkap".to_string());
    };
    let head = String::from_utf8_lossy(&raw[..header_end]);
    let status: u16 = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    Ok((status, raw[header_end + 4..].to_vec()))
}

pub fn http_post_json(
    server: &str,
    path: &str,
    token: &str,
    json_body: &str,
) -> Result<HttpClientResponse, String> {
    send_request(
        server,
        "POST",
        path,
        token,
        "application/json",
        json_body.as_bytes(),
        30,
    )
}

pub fn http_put_bytes(
    server: &str,
    path: &str,
    token: &str,
    bytes: &[u8],
) -> Result<HttpClientResponse, String> {
    http_put_bytes_with_encoding(server, path, token, bytes, None)
}

pub fn http_put_bytes_with_encoding(
    server: &str,
    path: &str,
    token: &str,
    bytes: &[u8],
    content_encoding: Option<&str>,
) -> Result<HttpClientResponse, String> {
    let (host, port) = parse_host_port(server)?;
    let addr = format!("{}:{}", host, port);
    let mut stream = TcpStream::connect(&addr)
        .map_err(|e| format!("Gagal konek ke {}: {}", addr, e))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(120)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(120)));

    let enc_hdr = match content_encoding {
        Some(enc) => format!("Content-Encoding: {enc}\r\n"),
        None => String::new(),
    };
    let req_head = format!(
        "PUT {path} HTTP/1.1\r\n\
         Host: {host}:{port}\r\n\
         X-Arwan-Token: {token}\r\n\
         Content-Type: application/octet-stream\r\n\
         {enc_hdr}\
         Content-Length: {len}\r\n\
         Connection: close\r\n\r\n",
        len = bytes.len()
    );

    stream
        .write_all(req_head.as_bytes())
        .map_err(|e| format!("Gagal kirim header HTTP: {}", e))?;
    if !bytes.is_empty() {
        stream
            .write_all(bytes)
            .map_err(|e| format!("Gagal kirim body HTTP: {}", e))?;
    }
    stream
        .flush()
        .map_err(|e| format!("Gagal flush HTTP stream: {}", e))?;

    read_response(&mut stream)
}
