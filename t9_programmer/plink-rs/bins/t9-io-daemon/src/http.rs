use plink_hal::json::Json;
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::TcpStream;

#[derive(Debug)]
pub struct HttpRequest {
    pub method: String,
    pub path: String,
    pub query: BTreeMap<String, String>,
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
}

pub fn parse_http_request(stream: &mut TcpStream) -> Result<HttpRequest, String> {
    let mut raw = Vec::with_capacity(4096);
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        let n = stream
            .read(&mut chunk)
            .map_err(|e| format!("read req: {}", e))?;
        if n == 0 {
            return Err("EOF".into());
        }
        raw.extend_from_slice(&chunk[..n]);
        if let Some(pos) = find_bytes(&raw, b"\r\n\r\n") {
            break pos + 4;
        }
        if raw.len() > 65536 {
            return Err("Headers too large".into());
        }
    };

    let head_str = std::str::from_utf8(&raw[..header_end - 4])
        .map_err(|_| "Invalid UTF-8 headers".to_string())?;
    let mut lines = head_str.split("\r\n");
    let req_line = lines.next().ok_or("Empty request line")?;
    let mut parts = req_line.split_whitespace();
    let method = parts.next().ok_or("No method")?.to_string();
    let target = parts.next().ok_or("No target")?;

    let (path, query) = split_target(target);
    let mut headers = BTreeMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    let content_len = headers
        .get("content-length")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(0);
    if content_len > 17 * 1024 * 1024 {
        return Err("Payload too large".into());
    }

    let mut body = Vec::with_capacity(content_len);
    body.extend_from_slice(&raw[header_end..]);
    while body.len() < content_len {
        let need = (content_len - body.len()).min(65536);
        let mut buf = vec![0u8; need];
        let n = stream
            .read(&mut buf)
            .map_err(|e| format!("read body: {}", e))?;
        if n == 0 {
            return Err("Truncated body".into());
        }
        body.extend_from_slice(&buf[..n]);
    }
    body.truncate(content_len);

    Ok(HttpRequest {
        method,
        path,
        query,
        headers,
        body,
    })
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn split_target(target: &str) -> (String, BTreeMap<String, String>) {
    let mut query = BTreeMap::new();
    if let Some((p, q)) = target.split_once('?') {
        for pair in q.split('&') {
            if let Some((k, v)) = pair.split_once('=') {
                query.insert(k.to_string(), v.to_string());
            } else if !pair.is_empty() {
                query.insert(pair.to_string(), String::new());
            }
        }
        (p.to_string(), query)
    } else {
        (target.to_string(), query)
    }
}

pub fn check_origin(req: &HttpRequest) -> bool {
    let Some(origin) = req.headers.get("origin") else {
        return true;
    };
    let host_hdr = req
        .headers
        .get("host")
        .map(|s| s.as_str())
        .unwrap_or("localhost");
    let origin_host = origin
        .split("://")
        .nth(1)
        .unwrap_or(origin)
        .split('/')
        .next()
        .unwrap_or("");
    if origin_host == host_hdr {
        return true;
    }
    let o_name = origin_host.split(':').next().unwrap_or("");
    let h_name = host_hdr.split(':').next().unwrap_or("");
    o_name == h_name
}

fn status_reason(code: u16) -> &'static str {
    match code {
        200 => "OK",
        202 => "Accepted",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        409 => "Conflict",
        413 => "Payload Too Large",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "Status",
    }
}

pub fn write_response(
    stream: &mut TcpStream,
    code: u16,
    content_type: &str,
    body: &[u8],
) -> std::io::Result<()> {
    let header = format!(
        "HTTP/1.1 {} {}\r\n\
         Content-Type: {}\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n\
         Cache-Control: no-store\r\n\
         X-Content-Type-Options: nosniff\r\n\
         X-Frame-Options: DENY\r\n\
         Referrer-Policy: no-referrer\r\n\
         Content-Security-Policy: default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; connect-src 'self'; frame-ancestors 'none'\r\n\r\n",
        code,
        status_reason(code),
        content_type,
        body.len()
    );
    stream.write_all(header.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()
}

pub fn write_json(stream: &mut TcpStream, code: u16, val: &Json) -> std::io::Result<()> {
    write_response(
        stream,
        code,
        "application/json; charset=utf-8",
        val.to_json_string().as_bytes(),
    )
}

pub fn write_error(stream: &mut TcpStream, code: u16, msg: &str) -> std::io::Result<()> {
    let mut obj = BTreeMap::new();
    obj.insert("error".into(), Json::Str(msg.into()));
    write_json(stream, code, &Json::Obj(obj))
}

pub fn start_sse(stream: &mut TcpStream) -> std::io::Result<()> {
    let header = "HTTP/1.1 200 OK\r\n\
        Content-Type: text/event-stream; charset=utf-8\r\n\
        Cache-Control: no-store\r\n\
        Connection: close\r\n\
        X-Content-Type-Options: nosniff\r\n\
        X-Frame-Options: DENY\r\n\
        Referrer-Policy: no-referrer\r\n\
        Content-Security-Policy: default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; connect-src 'self'; frame-ancestors 'none'\r\n\r\n: connected\n\n";
    stream.write_all(header.as_bytes())?;
    stream.flush()
}

pub fn format_sse_data(payload: &Json) -> Vec<u8> {
    format!("data: {}\n\n", payload.to_json_string()).into_bytes()
}

pub fn extract_multipart_file(content_type: &str, body: &[u8]) -> Result<(String, Vec<u8>), String> {
    let boundary = content_type
        .split(';')
        .find_map(|p| p.trim().strip_prefix("boundary="))
        .map(|s| s.trim_matches('"'))
        .ok_or_else(|| "Missing multipart boundary".to_string())?;
    let delim = format!("--{}", boundary).into_bytes();
    let mut pos = find_bytes(body, &delim).ok_or("Boundary not found")?;

    while pos + delim.len() < body.len() {
        pos += delim.len();
        if body[pos..].starts_with(b"--") {
            break;
        }
        if body[pos..].starts_with(b"\r\n") {
            pos += 2;
        }
        let part_hdr_end = find_bytes(&body[pos..], b"\r\n\r\n").ok_or("Malformed multipart part")?;
        let part_hdr = std::str::from_utf8(&body[pos..pos + part_hdr_end])
            .map_err(|_| "Invalid multipart headers".to_string())?;
        let data_start = pos + part_hdr_end + 4;
        let next_delim_rel = find_bytes(&body[data_start..], &delim).ok_or("Missing closing boundary")?;
        let data_end = (data_start + next_delim_rel).saturating_sub(2); // trim trailing \r\n

        if let Some(fname) = extract_filename(part_hdr) {
            return Ok((fname, body[data_start..data_end].to_vec()));
        }
        pos = data_start + next_delim_rel;
    }
    Err("No file field in multipart body".into())
}

fn extract_filename(headers: &str) -> Option<String> {
    for line in headers.lines() {
        if line.to_ascii_lowercase().starts_with("content-disposition:") {
            for seg in line.split(';') {
                if let Some(raw) = seg.trim().strip_prefix("filename=") {
                    let clean = raw.trim_matches('"');
                    let base = clean.rsplit(['/', '\\']).next().unwrap_or("firmware.bin");
                    let safe: String = base
                        .chars()
                        .map(|c| {
                            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                                c
                            } else {
                                '_'
                            }
                        })
                        .collect();
                    return Some(if safe.is_empty() {
                        "firmware.bin".into()
                    } else {
                        safe
                    });
                }
            }
        }
    }
    None
}
