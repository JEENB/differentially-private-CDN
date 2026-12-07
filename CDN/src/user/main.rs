use cdn::cdn::index_mapper::stable_key_domain_index;
use cdn::encrypted_request::{
    create_encrypted_miss_request, decrypt_miss_response, hex_decode, EncryptedMissResponse,
};
use cdn::user::dp_client::DPClient;
use clap::Parser;
use sha2::{Digest, Sha256};
use std::fs::OpenOptions;
use std::io::Write;
use std::time::Instant;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

struct TrafficStats {
    total_request_bytes: usize,
    total_response_bytes: usize,
    metadata_download_bytes: usize,
    dp_report_upload_bytes: usize,
    total_query_gen_nanos: u128,
    total_rtt_nanos: u128,
    num_requests: usize,
}

impl TrafficStats {
    fn new() -> Self {
        Self {
            total_request_bytes: 0,
            total_response_bytes: 0,
            metadata_download_bytes: 0,
            dp_report_upload_bytes: 0,
            total_query_gen_nanos: 0,
            total_rtt_nanos: 0,
            num_requests: 0,
        }
    }
}

struct HttpResult {
    status_code: u16,
    body: Vec<u8>,
}

fn parse_http_status_code(headers: &[u8]) -> Option<u16> {
    let headers = String::from_utf8_lossy(headers);
    let status_line = headers.lines().next()?;
    status_line.split_whitespace().nth(1)?.parse().ok()
}

fn parse_full_http_response(response: &[u8]) -> Option<HttpResult> {
    let header_end = response.windows(4).position(|w| w == b"\r\n\r\n")? + 4;
    let status_code = parse_http_status_code(&response[..header_end])?;
    Some(HttpResult {
        status_code,
        body: response[header_end..].to_vec(),
    })
}

fn body_to_text(body: &[u8]) -> String {
    String::from_utf8_lossy(body).to_string()
}

fn preview_and_hash(body: &[u8]) -> (String, String) {
    let preview_len = body.len().min(64);
    let preview = String::from_utf8_lossy(&body[..preview_len])
        .replace('\n', " ")
        .replace('\r', " ");
    let hash = format!("{:x}", Sha256::digest(body));
    (preview, hash)
}

fn normalize_plain_path(path: &str) -> String {
    let trimmed = path.trim();
    if trimmed.contains("/item/") {
        if trimmed.starts_with('/') {
            trimmed.to_string()
        } else {
            format!("/{}", trimmed)
        }
    } else if let Some((origin, item_key)) = trimmed.split_once('/') {
        format!(
            "/{}/item/{}",
            origin.trim_matches('/'),
            item_key.trim_start_matches('/')
        )
    } else if trimmed.starts_with('/') {
        trimmed.to_string()
    } else {
        format!("/{}", trimmed)
    }
}

/// One request over an existing stream (Connection: keep-alive). Reads by Content-Length.
/// Returns None on error or if connection was closed (caller should reconnect).
async fn fetch_one_keepalive(
    stream: &mut TcpStream,
    cdn_host: &str,
    cdn_port: u16,
    path: &str,
    stats: &mut TrafficStats,
) -> Option<HttpResult> {
    let request = format!(
        "GET {} HTTP/1.1\r\nHost: {}:{}\r\nConnection: keep-alive\r\n\r\n",
        path, cdn_host, cdn_port
    );
    stats.total_request_bytes += request.as_bytes().len();
    if stream.write_all(request.as_bytes()).await.is_err() {
        return None;
    }
    let mut headers = Vec::new();
    let mut buf = [0u8; 512];
    loop {
        let n = stream.read(&mut buf).await.ok()?;
        if n == 0 {
            return None;
        }
        headers.extend_from_slice(&buf[..n]);
        if let Some(sep) = headers.windows(4).position(|w| w == b"\r\n\r\n") {
            let body_start = sep + 4;
            let header_str = String::from_utf8_lossy(&headers[..body_start]);
            let status_code = parse_http_status_code(&headers[..body_start])?;
            let content_length = header_str
                .lines()
                .find(|l| l.trim_start().to_lowercase().starts_with("content-length:"))
                .and_then(|l| l.split(':').nth(1)?.trim().parse::<usize>().ok())
                .unwrap_or(0);
            let mut body = headers.split_off(body_start);
            let to_read = content_length.saturating_sub(body.len());
            if to_read > 0 {
                body.reserve(to_read);
                let mut rest = vec![0u8; to_read];
                if stream.read_exact(&mut rest).await.is_err() {
                    return None;
                }
                body.extend_from_slice(&rest);
            }
            stats.total_response_bytes += body_start + body.len();
            return Some(HttpResult { status_code, body });
        }
        if headers.len() > 65536 {
            return None;
        }
    }
}

async fn fetch_from_cdn(
    cdn_host: &str,
    cdn_port: u16,
    path: &str,
    stats: &mut TrafficStats,
) -> Option<HttpResult> {
    let addr = format!("{}:{}", cdn_host, cdn_port);
    let mut stream = match TcpStream::connect(&addr).await {
        Ok(s) => s,
        Err(e) => {
            eprintln!("Failed to connect to CDN {}: {}", addr, e);
            return None;
        }
    };
    let request = format!(
        "GET {} HTTP/1.1\r\nHost: {}:{}\r\nConnection: close\r\n\r\n",
        path, cdn_host, cdn_port
    );
    stats.total_request_bytes += request.as_bytes().len();
    if stream.write_all(request.as_bytes()).await.is_err() {
        return None;
    }
    let mut response = Vec::new();
    if stream.read_to_end(&mut response).await.is_err() {
        return None;
    }
    stats.total_response_bytes += response.len();
    parse_full_http_response(&response)
}

async fn post_to_cdn(
    cdn_host: &str,
    cdn_port: u16,
    path: &str,
    content_type: &str,
    extra_headers: &[(&str, &str)],
    body: &[u8],
    stats: &mut TrafficStats,
) -> Option<HttpResult> {
    let addr = format!("{}:{}", cdn_host, cdn_port);
    let mut stream = match TcpStream::connect(&addr).await {
        Ok(s) => s,
        Err(e) => {
            eprintln!("Failed to connect to CDN {}: {}", addr, e);
            return None;
        }
    };
    let mut request = format!(
        "POST {} HTTP/1.1\r\nHost: {}:{}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n",
        path, cdn_host, cdn_port, content_type, body.len()
    );
    for (key, value) in extra_headers {
        request.push_str(&format!("{}: {}\r\n", key, value));
    }
    request.push_str("\r\n");
    stats.total_request_bytes += request.len() + body.len();
    if stream.write_all(request.as_bytes()).await.is_err() {
        return None;
    }
    if stream.write_all(body).await.is_err() {
        return None;
    }
    let mut response = Vec::new();
    if stream.read_to_end(&mut response).await.is_err() {
        return None;
    }
    stats.total_response_bytes += response.len();
    parse_full_http_response(&response)
}

async fn post_to_cdn_bytes(
    cdn_host: &str,
    cdn_port: u16,
    path: &str,
    content_type: &str,
    extra_headers: &[(&str, &str)],
    body: &[u8],
    stats: &mut TrafficStats,
) -> Option<HttpResult> {
    let addr = format!("{}:{}", cdn_host, cdn_port);
    let mut stream = TcpStream::connect(&addr).await.ok()?;
    let mut request = format!(
        "POST {} HTTP/1.1\r\nHost: {}:{}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n",
        path, cdn_host, cdn_port, content_type, body.len()
    );
    for (key, value) in extra_headers {
        request.push_str(&format!("{}: {}\r\n", key, value));
    }
    request.push_str("\r\n");
    stats.total_request_bytes += request.len() + body.len();
    stream.write_all(request.as_bytes()).await.ok()?;
    stream.write_all(body).await.ok()?;
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.ok()?;
    stats.total_response_bytes += response.len();
    parse_full_http_response(&response)
}

fn escape_json_string(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

fn parse_json_u64_field(body: &str, field: &str) -> Option<u64> {
    let needle = format!("\"{}\":", field);
    let start = body.find(&needle)? + needle.len();
    let digits = body[start..]
        .chars()
        .skip_while(|ch| ch.is_ascii_whitespace())
        .take_while(|ch| ch.is_ascii_digit())
        .collect::<String>();
    digits.parse::<u64>().ok()
}

fn parse_item_to_pir_index(body: &str, item_key: &str) -> Option<u64> {
    let map_start = body.find("\"item_to_pir_index\":{")?;
    let map_body = &body[map_start..];
    let needle = format!("\"{}\":", escape_json_string(item_key));
    let start = map_body.find(&needle)? + needle.len();
    let digits = map_body[start..]
        .chars()
        .skip_while(|ch| ch.is_ascii_whitespace())
        .take_while(|ch| ch.is_ascii_digit())
        .collect::<String>();
    digits.parse::<u64>().ok()
}

fn parse_json_string_field(body: &str, field: &str) -> Option<String> {
    let needle = format!("\"{}\":", field);
    let start = body.find(&needle)? + needle.len();
    let trimmed = body[start..].trim_start();
    if !trimmed.starts_with('"') {
        return None;
    }
    let rest = &trimmed[1..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

#[derive(Parser, Debug)]
#[command(name = "user_client")]
#[command(about = "CDN user client (plain or DP mode)")]
struct Args {
    #[arg(index = 1)]
    cdn_host: String,
    #[arg(index = 2)]
    cdn_port: u16,
    /// Plain path (e.g. /origin1/item/42) for plain mode
    #[arg(index = 3)]
    path: Option<String>,
    #[arg(long, default_value = "plain")]
    mode: String,
    #[arg(long)]
    origin: Option<String>,
    #[arg(long)]
    protocol: Option<String>,
    #[arg(long, default_value = "1.0")]
    epsilon: f64,
    #[arg(long)]
    domain_size: Option<u64>,
    #[arg(long)]
    item_id: Option<String>,
    #[arg(long)]
    report_index: Option<u64>,
    #[arg(
        long,
        help = "Target CDN tier for PIR metadata/report routing when using a multi-tier edge entrypoint"
    )]
    tier: Option<String>,
    #[arg(long)]
    origin_public_key_hex: Option<String>,
    #[arg(long)]
    skip_meta: bool,
    // Note: there is no `--subset-rounds` flag here. The Rust
    // user_client's `--mode dp` only targets PirFull origins (which
    // always configure `pir_subset_rounds = 1` on the server), and
    // subset-mode reports are generated by the C++ PIR client using
    // the meta-advertised rounds. See OnionPIRv2/pir_http_client_main.
    #[arg(long, default_value = "1")]
    num_requests: usize,
    #[arg(long, short)]
    csv_file: Option<String>,
    #[arg(long, short)]
    quiet: bool,
    #[arg(long)]
    metrics: bool,
}

/// Write client statistics to CSV file
fn write_client_stats_to_csv(
    csv_filename: &str,
    mode: &str,
    origin: Option<&str>,
    protocol: Option<&str>,
    epsilon: Option<f64>,
    domain_size: Option<u64>,
    item_key: Option<&str>,
    stats: &TrafficStats,
) {
    let path = std::path::Path::new(csv_filename);
    let write_header = !path.exists() || path.metadata().map(|m| m.len() == 0).unwrap_or(true);
    match OpenOptions::new()
        .create(true)
        .append(true)
        .open(csv_filename)
    {
        Ok(mut file) => {
            // Write header if file is new or empty
            if write_header {
                if let Err(e) = writeln!(
                    file,
                    "mode,origin,protocol,epsilon,domain_size,item_key,total_request_bytes,total_response_bytes,metadata_download_bytes,dp_report_upload_bytes,num_requests,avg_query_gen_ms,avg_rtt_ms"
                ) {
                    eprintln!("Failed to write CSV header to {}: {}", csv_filename, e);
                    return;
                }
            }

            // Calculate averages
            let avg_query_gen_ms = if stats.num_requests > 0 {
                (stats.total_query_gen_nanos as f64 / stats.num_requests as f64) / 1_000_000.0
            } else {
                0.0
            };
            let avg_rtt_ms = if stats.num_requests > 0 {
                (stats.total_rtt_nanos as f64 / stats.num_requests as f64) / 1_000_000.0
            } else {
                0.0
            };

            // Write data row
            if let Err(e) = writeln!(
                file,
                "{},{},{},{},{},{},{},{},{},{},{},{:.3},{:.3}",
                mode,
                origin.unwrap_or(""),
                protocol.unwrap_or(""),
                epsilon
                    .map(|e| e.to_string())
                    .unwrap_or_else(|| "".to_string()),
                domain_size
                    .map(|d| d.to_string())
                    .unwrap_or_else(|| "".to_string()),
                item_key.unwrap_or(""),
                stats.total_request_bytes,
                stats.total_response_bytes,
                stats.metadata_download_bytes,
                stats.dp_report_upload_bytes,
                stats.num_requests,
                avg_query_gen_ms,
                avg_rtt_ms
            ) {
                eprintln!("Failed to write CSV row to {}: {}", csv_filename, e);
            }
        }
        Err(e) => {
            eprintln!("Failed to open CSV file {}: {}", csv_filename, e);
        }
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = Args::parse();
    let cdn_host = &args.cdn_host;
    let cdn_port = args.cdn_port;
    let mode = &args.mode;
    let origin = args.origin;
    let protocol = args.protocol;
    let epsilon = args.epsilon;
    let domain_size = args.domain_size.unwrap_or(0);
    let item_id = args.item_id;
    let report_index = args.report_index;
    let tier = args.tier;
    let origin_public_key_hex = args.origin_public_key_hex;
    let skip_meta = args.skip_meta;
    let num_requests = args.num_requests;
    let path = args.path;
    let csv_filename = args.csv_file.as_ref();
    let quiet = args.quiet;
    let metrics = args.metrics;

    let mut stats = TrafficStats::new();

    if mode == "dp" {
        // DP mode
        let origin = origin.unwrap_or_else(|| {
            eprintln!("DP mode requires --origin <origin_name>");
            std::process::exit(1);
        });
        let protocol = protocol.unwrap_or_else(|| {
            eprintln!("DP mode requires --protocol <GRR|OLH|OUE|RUE>");
            std::process::exit(1);
        });
        let item_key = item_id.unwrap_or_else(|| {
            eprintln!("DP mode requires --item-id <key>");
            std::process::exit(1);
        });
        let cache_key = format!("/{}/item/{}", origin, item_key);
        let (domain_index, report_domain_size, index_label) = if let Some(report_index) =
            report_index
        {
            if domain_size == 0 {
                eprintln!("DP mode with --report-index requires --domain-size <N>");
                std::process::exit(1);
            }
            (report_index, domain_size, "pir_index")
        } else if skip_meta {
            eprintln!("DP mode with --skip-meta requires --report-index <idx>");
            std::process::exit(1);
        } else {
            let meta_path = if let Some(ref tier_name) = tier {
                format!("/pir/meta/{}/{}", tier_name, origin)
            } else {
                format!("/pir/meta/{}", origin)
            };
            let meta_response = fetch_from_cdn(cdn_host, cdn_port, &meta_path, &mut stats).await;
            if let Some(meta_response) = meta_response {
                if meta_response.status_code != 200 {
                    eprintln!(
                        "Failed to fetch PIR metadata for origin '{}': HTTP {}: {}",
                        origin,
                        meta_response.status_code,
                        body_to_text(&meta_response.body).trim()
                    );
                    std::process::exit(1);
                }
                stats.metadata_download_bytes += meta_response.body.len();
                let meta_body = body_to_text(&meta_response.body);
                let catalog_size = parse_json_u64_field(&meta_body, "catalog_size").unwrap_or(0);
                let pir_index =
                    parse_item_to_pir_index(&meta_body, &item_key).unwrap_or_else(|| {
                        eprintln!(
                            "Item '{}' is not currently resident in PIR metadata for origin '{}'",
                            item_key, origin
                        );
                        std::process::exit(1);
                    });
                (pir_index, catalog_size, "pir_index")
            } else {
                if domain_size == 0 {
                    eprintln!(
                        "DP mode requires --domain-size <N> when PIR metadata is unavailable"
                    );
                    std::process::exit(1);
                }
                let stable_index =
                    stable_key_domain_index(&cache_key, domain_size).unwrap_or_else(|| {
                        eprintln!("Could not derive DP domain index for key '{}'", item_key);
                        std::process::exit(1);
                    });
                (stable_index, domain_size, "domain_index")
            }
        };
        if report_domain_size == 0 {
            eprintln!("DP mode could not determine a valid report domain size");
            std::process::exit(1);
        }

        // DP protocol is always OUE; we still accept and echo the
        // client's --protocol flag for log/metrics continuity but no
        // longer dispatch on it.
        let proto_upper = protocol.to_uppercase();
        if proto_upper != "OUE" {
            eprintln!(
                "Warning: --protocol {} ignored; OUE is the only supported DP protocol",
                proto_upper
            );
        }
        // DP mode is single-round OUE. PirFull origins configure
        // `pir_subset_rounds = 1` server-side; if you need multi-round
        // reports for subset mode, run the C++ pir_http_client_main
        // (which reads subset_rounds from /pir/meta) instead.
        let dp_client = DPClient::new(epsilon, report_domain_size);

        if !quiet {
            println!(
                "User client (DP): origin={}, protocol={}, epsilon={}, domain_size={}, item_key={}, {}={}",
                origin, proto_upper, epsilon, report_domain_size, item_key, index_label, domain_index
            );
        }

        let mut success = false;

        for attempt in 0..num_requests {
            let t_gen_start = Instant::now();
            let perturbed = dp_client.perturb(domain_index);
            let payload_bytes = perturbed.into_bytes();
            stats.dp_report_upload_bytes += payload_bytes.len();
            let gen_elapsed = t_gen_start.elapsed();
            stats.total_query_gen_nanos += gen_elapsed.as_nanos();

            let t_rtt_start = Instant::now();
            let report_path = if let Some(ref tier_name) = tier {
                format!("/report/{}/{}", tier_name, origin)
            } else {
                format!("/report/{}", origin)
            };
            let extra_headers = vec![("X-DP-Protocol", proto_upper.as_str())];
            match post_to_cdn(
                cdn_host,
                cdn_port,
                &report_path,
                "application/octet-stream",
                &extra_headers,
                &payload_bytes,
                &mut stats,
            )
            .await
            {
                Some(response) => {
                    if response.status_code == 200 {
                        let rtt_elapsed = t_rtt_start.elapsed();
                        stats.total_rtt_nanos += rtt_elapsed.as_nanos();
                        success = true;
                    } else {
                        if !quiet {
                            eprintln!(
                                "DP attempt {} failed with HTTP {}: {}",
                                attempt + 1,
                                response.status_code,
                                body_to_text(&response.body).trim()
                            );
                        }
                        let rtt_elapsed = t_rtt_start.elapsed();
                        stats.total_rtt_nanos += rtt_elapsed.as_nanos();
                    }
                }
                None => {
                    if !quiet {
                        eprintln!("DP attempt {} failed (path={})", attempt + 1, report_path);
                    }
                    let rtt_elapsed = t_rtt_start.elapsed();
                    stats.total_rtt_nanos += rtt_elapsed.as_nanos();
                }
            }
        }

        // One logical DP query (potentially multiple attempts)
        if num_requests > 0 {
            stats.num_requests += 1;
        }

        if !success && !quiet {
            eprintln!(
                "Failed to send DP reports for target key '{}' (report index {}) after {} attempt(s)",
                item_key,
                domain_index,
                num_requests
            );
        }
        // Print DP mode traffic and timing statistics
        let avg_gen_ms = if stats.num_requests > 0 {
            (stats.total_query_gen_nanos as f64 / stats.num_requests as f64) / 1_000_000.0
        } else {
            0.0
        };
        let avg_rtt_ms = if stats.num_requests > 0 {
            (stats.total_rtt_nanos as f64 / stats.num_requests as f64) / 1_000_000.0
        } else {
            0.0
        };
        if !quiet {
            println!(
                "DP mode totals: sent {} bytes in HTTP requests, received {} bytes in responses, metadata_download={} bytes, dp_report_upload={} bytes, attempts={}, avg_query_gen={:.3} ms, avg_rtt={:.3} ms",
                stats.total_request_bytes,
                stats.total_response_bytes,
                stats.metadata_download_bytes,
                stats.dp_report_upload_bytes,
                stats.num_requests,
                avg_gen_ms,
                avg_rtt_ms
            );
        }
        if metrics {
            println!(
                "METRICS mode=dp origin={} protocol={} item_key={} total_request_bytes={} total_response_bytes={} metadata_download_bytes={} dp_report_upload_bytes={} attempts={} avg_query_gen_ms={:.3} avg_rtt_ms={:.3}",
                origin,
                proto_upper,
                item_key,
                stats.total_request_bytes,
                stats.total_response_bytes,
                stats.metadata_download_bytes,
                stats.dp_report_upload_bytes,
                stats.num_requests,
                avg_gen_ms,
                avg_rtt_ms
            );
        }

        // Write to CSV if filename provided
        if let Some(ref csv_file) = csv_filename {
            write_client_stats_to_csv(
                csv_file,
                "dp",
                Some(&origin),
                Some(&proto_upper),
                Some(epsilon),
                Some(report_domain_size),
                Some(&item_key),
                &stats,
            );
        }
    } else if mode == "encrypted-request" {
        let origin = origin.unwrap_or_else(|| {
            eprintln!("encrypted-request mode requires --origin <origin_name>");
            std::process::exit(1);
        });
        let item_key = item_id.unwrap_or_else(|| {
            eprintln!("encrypted-request mode requires --item-id <key>");
            std::process::exit(1);
        });
        let origin_public_key_hex = if let Some(origin_public_key_hex) = origin_public_key_hex {
            if !skip_meta {
                eprintln!("--origin-public-key-hex requires --skip-meta in encrypted-request mode");
                std::process::exit(1);
            }
            origin_public_key_hex
        } else {
            let meta_path = if let Some(ref tier_name) = tier {
                format!("/pir/meta/{}/{}", tier_name, origin)
            } else {
                format!("/pir/meta/{}", origin)
            };
            let meta_response = fetch_from_cdn(cdn_host, cdn_port, &meta_path, &mut stats)
                .await
                .unwrap_or_else(|| {
                    eprintln!("Failed to fetch PIR metadata for origin '{}'", origin);
                    std::process::exit(1);
                });
            if meta_response.status_code != 200 {
                eprintln!(
                    "Failed to fetch PIR metadata for origin '{}': HTTP {}: {}",
                    origin,
                    meta_response.status_code,
                    body_to_text(&meta_response.body).trim()
                );
                std::process::exit(1);
            }
            stats.metadata_download_bytes += meta_response.body.len();
            let meta_body = body_to_text(&meta_response.body);
            if parse_item_to_pir_index(&meta_body, &item_key).is_some() {
                eprintln!(
                    "Item '{}' is already resident in CDN PIR metadata; use the PIR client instead of encrypted-request mode",
                    item_key
                );
                std::process::exit(1);
            }
            let request_on_miss =
                parse_json_string_field(&meta_body, "request_on_miss").unwrap_or_default();
            if request_on_miss != "encrypted_request" {
                eprintln!(
                    "Origin '{}' does not advertise request_on_miss=encrypted_request",
                    origin
                );
                std::process::exit(1);
            }
            parse_json_string_field(&meta_body, "origin_public_key").unwrap_or_else(|| {
                eprintln!(
                    "Origin '{}' metadata did not include origin_public_key",
                    origin
                );
                std::process::exit(1);
            })
        };
        let origin_public_key_vec = hex_decode(&origin_public_key_hex).unwrap_or_else(|err| {
            eprintln!("Invalid origin_public_key in metadata: {}", err);
            std::process::exit(1);
        });
        let origin_public_key: [u8; 32] = origin_public_key_vec.try_into().unwrap_or_else(|_| {
            eprintln!("origin_public_key must be 32 bytes");
            std::process::exit(1);
        });

        for request_idx in 0..num_requests {
            let t_gen_start = Instant::now();
            let (request, user_private_key) =
                create_encrypted_miss_request(&item_key, origin_public_key).unwrap_or_else(|err| {
                    eprintln!("Failed to build encrypted miss request: {}", err);
                    std::process::exit(1);
                });
            let request_body = request.to_bytes();
            stats.total_query_gen_nanos += t_gen_start.elapsed().as_nanos();

            let t_rtt_start = Instant::now();
            let response = post_to_cdn_bytes(
                cdn_host,
                cdn_port,
                &format!("/miss/encrypted/{}", origin),
                "application/octet-stream",
                &[],
                &request_body,
                &mut stats,
            )
            .await
            .unwrap_or_else(|| {
                eprintln!("Encrypted miss request {} failed", request_idx + 1);
                std::process::exit(1);
            });
            if response.status_code != 200 {
                eprintln!(
                    "Encrypted miss request {} failed with HTTP {}: {}",
                    request_idx + 1,
                    response.status_code,
                    body_to_text(&response.body).trim()
                );
                std::process::exit(1);
            }
            stats.total_rtt_nanos += t_rtt_start.elapsed().as_nanos();
            stats.num_requests += 1;

            let response =
                EncryptedMissResponse::from_bytes(&response.body).unwrap_or_else(|err| {
                    eprintln!("Failed to decode encrypted miss response: {}", err);
                    std::process::exit(1);
                });
            let decrypted =
                decrypt_miss_response(&response, user_private_key).unwrap_or_else(|err| {
                    eprintln!("Failed to decrypt encrypted miss response: {}", err);
                    std::process::exit(1);
                });
            if !quiet {
                let (preview, hash) = preview_and_hash(&decrypted.item_bytes);
                println!(
                    "Encrypted request {} succeeded: item_key={}, size={} bytes",
                    request_idx + 1,
                    decrypted.item_key,
                    decrypted.item_bytes.len()
                );
                println!("Preview: {}", preview);
                println!("SHA256: {}", hash);
            }
        }

        let avg_gen_ms = if stats.num_requests > 0 {
            (stats.total_query_gen_nanos as f64 / stats.num_requests as f64) / 1_000_000.0
        } else {
            0.0
        };
        let avg_rtt_ms = if stats.num_requests > 0 {
            (stats.total_rtt_nanos as f64 / stats.num_requests as f64) / 1_000_000.0
        } else {
            0.0
        };
        if !quiet {
            println!(
                "Encrypted-request totals: sent {} bytes in HTTP requests, received {} bytes in responses, metadata_download={} bytes, requests={}, avg_query_gen={:.3} ms, avg_rtt={:.3} ms",
                stats.total_request_bytes,
                stats.total_response_bytes,
                stats.metadata_download_bytes,
                stats.num_requests,
                avg_gen_ms,
                avg_rtt_ms
            );
        }
        if metrics {
            println!(
                "METRICS mode=encrypted-request origin={} item_key={} total_request_bytes={} total_response_bytes={} metadata_download_bytes={} requests={} avg_query_gen_ms={:.3} avg_rtt_ms={:.3}",
                origin,
                item_key,
                stats.total_request_bytes,
                stats.total_response_bytes,
                stats.metadata_download_bytes,
                stats.num_requests,
                avg_gen_ms,
                avg_rtt_ms
            );
        }
        if let Some(ref csv_file) = csv_filename {
            write_client_stats_to_csv(
                csv_file,
                "encrypted-request",
                Some(&origin),
                None,
                None,
                None,
                Some(&item_key),
                &stats,
            );
        }
    } else {
        // Plain mode (backwards-compatible)
        let path = match path {
            Some(p) => p,
            None => {
                eprintln!("Plain mode requires <path> argument after host and port");
                std::process::exit(1);
            }
        };
        let normalized_path = normalize_plain_path(&path);

        if !quiet {
            println!(
                "User client (plain): Fetching {} from CDN at {}:{} ({} request(s))",
                normalized_path, cdn_host, cdn_port, num_requests
            );
        }

        let addr = format!("{}:{}", cdn_host, cdn_port);
        let mut stream_opt: Option<TcpStream> = None;
        for i in 0..num_requests {
            let t_rtt_start = Instant::now();
            if stream_opt.is_none() && num_requests > 1 {
                if let Ok(s) = TcpStream::connect(&addr).await {
                    stream_opt = Some(s);
                }
            }
            let result = if let Some(ref mut s) = stream_opt {
                fetch_one_keepalive(s, cdn_host, cdn_port, &normalized_path, &mut stats).await
            } else {
                None
            };
            let result = if result.is_some() {
                result
            } else {
                stream_opt = None;
                fetch_from_cdn(cdn_host, cdn_port, &normalized_path, &mut stats).await
            };
            match result {
                Some(response) => {
                    if response.status_code == 200 {
                        if !quiet {
                            let (preview, hash) = preview_and_hash(&response.body);
                            println!("Preview: {}", preview);
                            println!("SHA256: {}", hash);
                            println!(
                                "Request {} succeeded: received {} bytes",
                                i + 1,
                                response.body.len()
                            );
                        }
                    } else if !quiet {
                        eprintln!(
                            "Request {} failed with HTTP {}: {}",
                            i + 1,
                            response.status_code,
                            body_to_text(&response.body).trim()
                        );
                    }
                    let rtt_elapsed = t_rtt_start.elapsed();
                    stats.total_rtt_nanos += rtt_elapsed.as_nanos();
                    stats.num_requests += 1;
                }
                None => {
                    if !quiet {
                        eprintln!("Request {} failed", i + 1);
                    }
                    let rtt_elapsed = t_rtt_start.elapsed();
                    stats.total_rtt_nanos += rtt_elapsed.as_nanos();
                    stats.num_requests += 1;
                }
            }
        }
        let avg_rtt_ms = if stats.num_requests > 0 {
            (stats.total_rtt_nanos as f64 / stats.num_requests as f64) / 1_000_000.0
        } else {
            0.0
        };
        if !quiet {
            println!(
                "Plain mode totals: sent {} bytes in GET requests, received {} bytes in responses, requests={}, avg_rtt={:.3} ms",
                stats.total_request_bytes,
                stats.total_response_bytes,
                stats.num_requests,
                avg_rtt_ms
            );
        }
        if metrics {
            println!(
                "METRICS mode=plain path={} total_request_bytes={} total_response_bytes={} requests={} avg_rtt_ms={:.3}",
                normalized_path,
                stats.total_request_bytes,
                stats.total_response_bytes,
                stats.num_requests,
                avg_rtt_ms
            );
        }

        // Write to CSV if filename provided
        if let Some(ref csv_file) = csv_filename {
            write_client_stats_to_csv(csv_file, "plain", None, None, None, None, None, &stats);
        }
    }

    Ok(())
}
