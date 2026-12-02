use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use cdn::encrypted_request::{
    compute_batch_size, decrypt_encrypted_miss_request, encrypt_miss_response, load_hex_key_file,
    OriginMissBatch, UniqueMissBuffer,
};
use cdn::{config::*, http::*, logger::Logger};
use clap::Parser;
use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

#[derive(Parser, Debug)]
#[command(name = "origin_server")]
#[command(about = "Origin server for CDN experiments")]
struct Args {
    #[arg(default_value = "origin.conf")]
    config: String,
    #[arg(long, short)]
    quiet: bool,
}

struct OriginRuntimeState {
    cfg: Arc<OriginServerConfig>,
    origin_private_key: Option<[u8; 32]>,
    miss_buffer: Mutex<UniqueMissBuffer>,
    miss_batch_size: Option<usize>,
    next_batch_id: AtomicU64,
    logger: Option<Arc<Logger>>,
}

fn generate_random_string(len: usize, rng: &mut StdRng) -> String {
    const CHARSET: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
    (0..len)
        .map(|_| {
            let idx = rng.gen_range(0..CHARSET.len());
            CHARSET[idx] as char
        })
        .collect()
}

fn payload_for_item(cfg: &OriginServerConfig, item_id: &str) -> String {
    let mut seed = [0u8; 32];
    let item_bytes: Vec<u8> = item_id.bytes().collect();
    let len = std::cmp::min(seed.len(), item_bytes.len());
    seed[..len].copy_from_slice(&item_bytes[..len]);
    let mut rng = StdRng::from_seed(seed);
    generate_random_string(cfg.item_size, &mut rng)
}

fn header_value<'a>(req: &'a HttpRequest, name: &str) -> Option<&'a str> {
    req.headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

fn find_header_end(buffer: &[u8]) -> Option<usize> {
    buffer
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|pos| pos + 4)
}

async fn read_http_request(stream: &mut TcpStream) -> Option<(HttpRequest, Vec<u8>)> {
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
    }
}

async fn post_binary(
    host: &str,
    port: u16,
    path: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> Result<u16, String> {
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
    let header_end =
        find_header_end(&response).ok_or_else(|| "invalid HTTP response".to_string())?;
    let response_head = String::from_utf8_lossy(&response[..header_end]);
    let status_line = response_head
        .lines()
        .next()
        .ok_or_else(|| "invalid HTTP response: missing status line".to_string())?;
    status_line
        .split_whitespace()
        .nth(1)
        .and_then(|value| value.parse::<u16>().ok())
        .ok_or_else(|| "invalid HTTP response status code".to_string())
}

fn text_response(status_code: u16, status_text: &str, body: impl Into<Vec<u8>>) -> HttpResponse {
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

fn binary_response(body: Vec<u8>) -> HttpResponse {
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

async fn flush_miss_batch_if_needed(state: &OriginRuntimeState) {
    let (Some(batch_size), Some(token), Some(cdn_host), Some(cdn_port)) = (
        state.miss_batch_size,
        state.cfg.batch_update_token.as_deref(),
        state.cfg.cdn_host.as_deref(),
        state.cfg.cdn_port,
    ) else {
        return;
    };

    let batch_items = {
        let mut buffer = state.miss_buffer.lock().unwrap();
        if buffer.len() < batch_size {
            return;
        }
        buffer.drain_all()
    };

    let batch = OriginMissBatch {
        batch_id: state.next_batch_id.fetch_add(1, Ordering::Relaxed),
        origin_name: state.cfg.origin_name.clone(),
        items: batch_items.clone(),
    };
    let path = format!("/internal/origin-batch-update/{}", batch.origin_name);
    match post_binary(
        cdn_host,
        cdn_port,
        &path,
        &[("X-Batch-Token", token)],
        &batch.to_bytes(),
    )
    .await
    {
        Ok(200) => {
            if let Some(ref logger) = state.logger {
                logger.log(&format!(
                    "[MISS-BATCH] Flushed batch {} with {} unique items to CDN",
                    batch.batch_id,
                    batch.items.len()
                ));
            }
        }
        Ok(status) => {
            let mut buffer = state.miss_buffer.lock().unwrap();
            for (key, value) in batch_items {
                buffer.insert_unique(key, value);
            }
            if let Some(ref logger) = state.logger {
                logger.log(&format!(
                    "[MISS-BATCH] Failed to flush miss batch: {}",
                    status
                ));
            }
        }
        Err(err) => {
            let mut buffer = state.miss_buffer.lock().unwrap();
            for (key, value) in batch_items {
                buffer.insert_unique(key, value);
            }
            if let Some(ref logger) = state.logger {
                logger.log(&format!("[MISS-BATCH] Failed to flush miss batch: {}", err));
            }
        }
    }
}

async fn handle_client(mut stream: TcpStream, state: Arc<OriginRuntimeState>) {
    let (req, body) = match read_http_request(&mut stream).await {
        Some(parts) => parts,
        None => return,
    };

    if let Some(ref log) = state.logger {
        log.log(&format!("Request: {} {}", req.method, req.path));
    }

    let response = match (req.method.as_str(), req.path.as_str()) {
        ("GET", path) if path.starts_with("/item/") => {
            let id = path.strip_prefix("/item/").unwrap_or_default();
            let payload = payload_for_item(&state.cfg, id).into_bytes();
            binary_response(payload)
        }
        ("POST", "/miss/encrypted") => {
            if let Some(origin_private_key) = state.origin_private_key {
                match cdn::encrypted_request::EncryptedMissRequest::from_bytes(&body).and_then(
                    |request| {
                        let decoded = decrypt_encrypted_miss_request(&request, origin_private_key)?;
                        let payload = payload_for_item(&state.cfg, &decoded.item_key).into_bytes();
                        let response = encrypt_miss_response(
                            decoded.request_id,
                            &decoded.item_key,
                            &payload,
                            decoded.user_public_key,
                        )?;
                        Ok((decoded.item_key, payload, response.to_bytes()))
                    },
                ) {
                    Ok((item_key, payload, response_body)) => {
                        {
                            let mut buffer = state.miss_buffer.lock().unwrap();
                            buffer.insert_unique(item_key, payload);
                        }
                        flush_miss_batch_if_needed(&state).await;
                        binary_response(response_body)
                    }
                    Err(err) => text_response(
                        400,
                        "Bad Request",
                        format!("Invalid encrypted miss request: {}\n", err),
                    ),
                }
            } else {
                text_response(
                    400,
                    "Bad Request",
                    "Encrypted miss handling is not enabled\n",
                )
            }
        }
        ("GET", _) => text_response(404, "Not Found", "Unknown path\n"),
        _ => text_response(
            405,
            "Method Not Allowed",
            "Only GET and POST are supported\n",
        ),
    };

    let out = serialize_http_response(&response);
    let _ = stream.write_all(&out).await;
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = Args::parse();
    let config_path = &args.config;
    let quiet = args.quiet;

    let cfg = Arc::new(ConfigParser::load_origin_config(config_path)?);
    let origin_private_key = match cfg.origin_private_key_path.as_deref() {
        Some(path) => Some(load_hex_key_file(path).map_err(std::io::Error::other)?),
        None => None,
    };
    let miss_batch_size = match cfg.request_on_miss {
        Some(_) => Some(
            compute_batch_size(
                cfg.miss_batch_fraction
                    .ok_or_else(|| std::io::Error::other("missing miss_batch_fraction"))?,
                cfg.pir_catalog_size
                    .ok_or_else(|| std::io::Error::other("missing pir_catalog_size"))?,
            )
            .map_err(std::io::Error::other)?,
        ),
        None => None,
    };

    let addr = format!("{}:{}", cfg.listen_host, cfg.listen_port);
    let listener = TcpListener::bind(&addr).await?;

    if !quiet {
        println!("Origin server listening on {}", addr);
    }

    let logger: Option<Arc<Logger>> = if quiet {
        None
    } else {
        let log_file = format!("origin_server_{}.log", cfg.listen_port);
        let log = Arc::new(Logger::new(&log_file)?);
        log.log(&format!("Origin server started on {}", addr));
        Some(log)
    };

    let state = Arc::new(OriginRuntimeState {
        cfg,
        origin_private_key,
        miss_buffer: Mutex::new(UniqueMissBuffer::default()),
        miss_batch_size,
        next_batch_id: AtomicU64::new(1),
        logger: logger.clone(),
    });

    loop {
        match listener.accept().await {
            Ok((stream, addr)) => {
                let state = state.clone();
                tokio::spawn(async move {
                    if let Some(ref log) = state.logger {
                        log.log(&format!(
                            "[CONNECTION] New client connected from {:?}",
                            addr
                        ));
                    }
                    handle_client(stream, state).await;
                });
            }
            Err(e) => {
                eprintln!("Failed to accept connection: {}", e);
            }
        }
    }
}
