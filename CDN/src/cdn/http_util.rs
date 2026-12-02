//! HTTP primitives shared by every handler: response builders, tiny
//! blocking HTTP client for CDN-to-CDN and CDN-to-origin calls, and
//! request/header parsing helpers.
//!
//! Kept deliberately small: we don't pull in `hyper` or `reqwest`
//! because the CDN's on-the-wire traffic is the item we measure, and
//! an external HTTP stack would add noise.

use crate::http::{parse_http_request, HttpRequest, HttpResponse};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

pub fn text_response(
    status_code: u16,
    status_text: &str,
    body: impl Into<Vec<u8>>,
) -> HttpResponse {
    HttpResponse {
        status_code,
        status_text: status_text.to_string(),
        headers: vec![(
            "Content-Type".to_string(),
            "text/plain; charset=utf-8".to_string(),
        )],
        body: body.into(),
    }
}

pub fn json_response(body: String) -> HttpResponse {
    HttpResponse {
        status_code: 200,
        status_text: "OK".to_string(),
        headers: vec![("Content-Type".to_string(), "application/json".to_string())],
        body: body.into_bytes(),
    }
}

pub fn json_response_with_headers(
    body: String,
    extra_headers: Vec<(String, String)>,
) -> HttpResponse {
    let mut response = json_response(body);
    response.headers.extend(extra_headers);
    response
}

pub fn binary_response(body: Vec<u8>) -> HttpResponse {
    HttpResponse {
        status_code: 200,
        status_text: "OK".to_string(),
        headers: vec![(
            "Content-Type".to_string(),
            "application/octet-stream".to_string(),
        )],
        body,
    }
}

pub fn status_text_for(status_code: u16) -> &'static str {
    match status_code {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        508 => "Loop Detected",
        _ => "Upstream Response",
    }
}

pub fn proxied_response(status_code: u16, body: Vec<u8>) -> HttpResponse {
    HttpResponse {
        status_code,
        status_text: status_text_for(status_code).to_string(),
        headers: vec![(
            "Content-Type".to_string(),
            if status_code == 200 {
                "application/octet-stream".to_string()
            } else {
                "text/plain; charset=utf-8".to_string()
            },
        )],
        body,
    }
}

/// Strip hop-by-hop headers from a response we're relaying up the
/// chain. Content-Length will be re-emitted by `serialize_http_response`.
pub fn proxied_http_response(mut response: HttpResponse) -> HttpResponse {
    response.headers.retain(|(key, _)| {
        !key.eq_ignore_ascii_case("content-length") && !key.eq_ignore_ascii_case("connection")
    });
    response
}

pub fn parse_url(path: &str) -> Option<(String, String)> {
    if let Some(item_pos) = path.find("/item/") {
        let mut origin_name = path[..item_pos].to_string();
        if origin_name.starts_with('/') {
            origin_name = origin_name[1..].to_string();
        }
        if origin_name.is_empty() {
            return None;
        }
        let item_path = path[item_pos..].to_string();
        Some((origin_name, item_path))
    } else {
        None
    }
}

pub fn header_value<'a>(req: &'a HttpRequest, name: &str) -> Option<&'a str> {
    req.headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

pub fn find_header_end(buffer: &[u8]) -> Option<usize> {
    buffer
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|pos| pos + 4)
}

pub async fn read_http_request(stream: &mut TcpStream) -> Option<(HttpRequest, Vec<u8>)> {
    let mut buffer = Vec::new();
    let mut temp = [0u8; 8192];

    loop {
        let n = stream.read(&mut temp).await.ok()?;
        if n == 0 {
            return None;
        }
        buffer.extend_from_slice(&temp[..n]);
        if let Some(header_end) = find_header_end(&buffer) {
            let req = parse_http_request(&buffer[..header_end])?;
            let content_length = header_value(&req, "Content-Length")
                .and_then(|value| value.parse::<usize>().ok())
                .unwrap_or(0);
            while buffer.len() < header_end + content_length {
                let n = stream.read(&mut temp).await.ok()?;
                if n == 0 {
                    return None;
                }
                buffer.extend_from_slice(&temp[..n]);
            }
            let body = buffer[header_end..header_end + content_length].to_vec();
            return Some((req, body));
        }
        if buffer.len() > 128 * 1024 * 1024 {
            return None;
        }
    }
}

pub async fn fetch_http_get(
    host: &str,
    port: u16,
    path: &str,
    headers: &[(String, String)],
) -> Result<(u16, Vec<u8>), String> {
    let addr = format!("{}:{}", host, port);
    let mut stream = TcpStream::connect(&addr)
        .await
        .map_err(|err| format!("failed to connect to {}: {}", addr, err))?;

    let mut request = format!(
        "GET {} HTTP/1.1\r\nHost: {}:{}\r\nConnection: close\r\n",
        path, host, port
    );
    for (key, value) in headers {
        request.push_str(&format!("{}: {}\r\n", key, value));
    }
    request.push_str("\r\n");
    stream
        .write_all(request.as_bytes())
        .await
        .map_err(|err| format!("failed to write HTTP request: {}", err))?;

    let mut response = Vec::new();
    stream
        .read_to_end(&mut response)
        .await
        .map_err(|err| format!("failed to read HTTP response: {}", err))?;
    let header_end = find_header_end(&response)
        .ok_or_else(|| "invalid HTTP response: missing header terminator".to_string())?;
    let response_head = String::from_utf8_lossy(&response[..header_end]);
    let status_line = response_head
        .lines()
        .next()
        .ok_or_else(|| "invalid HTTP response: missing status line".to_string())?;
    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|value| value.parse::<u16>().ok())
        .ok_or_else(|| "invalid HTTP response status code".to_string())?;
    Ok((status_code, response[header_end..].to_vec()))
}

pub async fn send_http_request(
    host: &str,
    port: u16,
    method: &str,
    path: &str,
    headers: &[(String, String)],
    body: &[u8],
) -> Result<HttpResponse, String> {
    let addr = format!("{}:{}", host, port);
    let mut stream = TcpStream::connect(&addr)
        .await
        .map_err(|err| format!("failed to connect to {}: {}", addr, err))?;
    let mut request = format!(
        "{} {} HTTP/1.1\r\nHost: {}:{}\r\nConnection: close\r\n",
        method, path, host, port
    );
    let mut has_content_type = false;
    for (key, value) in headers {
        if key.eq_ignore_ascii_case("host")
            || key.eq_ignore_ascii_case("connection")
            || key.eq_ignore_ascii_case("content-length")
        {
            continue;
        }
        if key.eq_ignore_ascii_case("content-type") {
            has_content_type = true;
        }
        request.push_str(&format!("{}: {}\r\n", key, value));
    }
    if !body.is_empty() && !has_content_type {
        request.push_str("Content-Type: application/octet-stream\r\n");
    }
    request.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));
    stream
        .write_all(request.as_bytes())
        .await
        .map_err(|err| format!("failed to write request headers: {}", err))?;
    if !body.is_empty() {
        stream
            .write_all(body)
            .await
            .map_err(|err| format!("failed to write request body: {}", err))?;
    }

    let mut response = Vec::new();
    stream
        .read_to_end(&mut response)
        .await
        .map_err(|err| format!("failed to read HTTP response: {}", err))?;
    let header_end = find_header_end(&response)
        .ok_or_else(|| "invalid HTTP response: missing header terminator".to_string())?;
    let response_head = String::from_utf8_lossy(&response[..header_end]);
    let status_line = response_head
        .lines()
        .next()
        .ok_or_else(|| "invalid HTTP response: missing status line".to_string())?
        .to_string();
    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|value| value.parse::<u16>().ok())
        .ok_or_else(|| "invalid HTTP response status code".to_string())?;
    let headers = response_head
        .lines()
        .skip(1)
        .filter_map(|line| {
            let line = line.trim_end_matches('\r');
            if line.is_empty() {
                return None;
            }
            line.find(':').map(|pos| {
                (
                    line[..pos].trim().to_string(),
                    line[pos + 1..].trim().to_string(),
                )
            })
        })
        .collect();
    Ok(HttpResponse {
        status_code,
        status_text: status_text_for(status_code).to_string(),
        headers,
        body: response[header_end..].to_vec(),
    })
}

pub async fn post_binary(
    host: &str,
    port: u16,
    path: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> Result<(u16, Vec<u8>), String> {
    let addr = format!("{}:{}", host, port);
    let mut stream = TcpStream::connect(&addr)
        .await
        .map_err(|err| format!("failed to connect to {}: {}", addr, err))?;
    let mut request = format!(
        "POST {} HTTP/1.1\r\nHost: {}:{}\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n",
        path, host, port, body.len()
    );
    for (key, value) in headers {
        request.push_str(&format!("{}: {}\r\n", key, value));
    }
    request.push_str("\r\n");
    stream
        .write_all(request.as_bytes())
        .await
        .map_err(|err| format!("failed to write request headers: {}", err))?;
    stream
        .write_all(body)
        .await
        .map_err(|err| format!("failed to write request body: {}", err))?;

    let mut response = Vec::new();
    stream
        .read_to_end(&mut response)
        .await
        .map_err(|err| format!("failed to read HTTP response: {}", err))?;
    let header_end = find_header_end(&response)
        .ok_or_else(|| "invalid HTTP response: missing header terminator".to_string())?;
    let response_head = String::from_utf8_lossy(&response[..header_end]);
    let status_line = response_head
        .lines()
        .next()
        .ok_or_else(|| "invalid HTTP response: missing status line".to_string())?;
    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|value| value.parse::<u16>().ok())
        .ok_or_else(|| "invalid HTTP response status code".to_string())?;
    Ok((status_code, response[header_end..].to_vec()))
}

/// Forward-filter incoming request headers when we're relaying a
/// tiered request to the correct CDN tier. Strips hop-by-hop headers
/// so the upstream HTTP layer re-emits them correctly.
pub fn proxy_request_headers(req: &HttpRequest) -> Vec<(String, String)> {
    req.headers
        .iter()
        .filter(|(key, _)| {
            !key.eq_ignore_ascii_case("host")
                && !key.eq_ignore_ascii_case("connection")
                && !key.eq_ignore_ascii_case("content-length")
        })
        .cloned()
        .collect()
}
