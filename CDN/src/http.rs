#[derive(Debug, Clone)]
pub struct HttpRequest {
    pub method: String,
    pub path: String,
    pub version: String,
    pub headers: Vec<(String, String)>,
}

#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub status_code: u16,
    pub status_text: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Default for HttpResponse {
    fn default() -> Self {
        Self {
            status_code: 200,
            status_text: "OK".to_string(),
            headers: Vec::new(),
            body: Vec::new(),
        }
    }
}

fn trim(s: &str) -> String {
    s.trim().to_string()
}

pub fn parse_http_request(raw: &[u8]) -> Option<HttpRequest> {
    let raw = String::from_utf8_lossy(raw);
    let lines: Vec<&str> = raw.lines().collect();
    if lines.is_empty() {
        return None;
    }

    let request_line = lines[0].trim_end_matches('\r');
    let parts: Vec<&str> = request_line.split_whitespace().collect();
    if parts.len() != 3 {
        return None;
    }

    let method = parts[0].to_string();
    let path = parts[1].to_string();
    let version = parts[2].to_string();

    let mut headers = Vec::new();
    for line in lines.iter().skip(1) {
        let line = line.trim_end_matches('\r');
        if line.is_empty() {
            break; // end of headers
        }
        if let Some(pos) = line.find(':') {
            let key = trim(&line[..pos]);
            let value = trim(&line[pos + 1..]);
            headers.push((key, value));
        }
    }

    Some(HttpRequest {
        method,
        path,
        version,
        headers,
    })
}

pub fn serialize_http_response(resp: &HttpResponse) -> Vec<u8> {
    let mut output = format!("HTTP/1.1 {} {}\r\n", resp.status_code, resp.status_text);

    for (key, value) in &resp.headers {
        output.push_str(&format!("{}: {}\r\n", key, value));
    }

    output.push_str(&format!("Content-Length: {}\r\n", resp.body.len()));
    output.push_str("\r\n");
    let mut out = output.into_bytes();
    out.extend_from_slice(&resp.body);
    out
}
