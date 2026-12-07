//! `GET /<origin>/item/<id>` — plaintext path. Only permitted for
//! origins configured with `mode = plain`.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::cdn::http_util::{
    binary_response, header_value, parse_url, proxied_response, text_response,
};
use crate::cdn::origin_cache::{
    cache_get, cache_put, reject_if_mode_mismatch, EndpointKind, OriginCache,
};
use crate::cdn::stats::{log_cache_stats, StatsCsvWriter};
use crate::cdn::topology::{fetch_plain_upstream, ServerRuntime};
use crate::cdn::wire::CDN_HOP_COUNT_HEADER;
use crate::http::{HttpRequest, HttpResponse};
use crate::logger::Logger;

pub async fn handle_plain_get(
    req: &HttpRequest,
    origin_lookup: &HashMap<String, Arc<OriginCache>>,
    runtime: &ServerRuntime,
    logger: &Logger,
    stats_writer: &StatsCsvWriter,
) -> HttpResponse {
    let (origin_name, item_path) = match parse_url(&req.path) {
        Some(parts) => parts,
        None => {
            return text_response(
                400,
                "Bad Request",
                "Invalid URL format. Expected: <origin_name>/item/<id>\n",
            )
        }
    };
    let hop_count = match header_value(req, CDN_HOP_COUNT_HEADER) {
        Some(value) => match value.parse::<usize>() {
            Ok(count) => count,
            Err(_) => return text_response(400, "Bad Request", "Invalid X-Cdn-Hop-Count header\n"),
        },
        None => 0,
    };
    if hop_count > runtime.hop_limit {
        return text_response(
            508,
            "Loop Detected",
            format!(
                "CDN hop count {} exceeded configured topology limit {}\n",
                hop_count, runtime.hop_limit
            ),
        );
    }

    let origin_cache = match origin_lookup.get(&origin_name) {
        Some(origin_cache) => origin_cache,
        None => {
            return text_response(
                404,
                "Origin Not Found",
                format!("Origin '{}' not found\n", origin_name),
            )
        }
    };
    if let Some(resp) = reject_if_mode_mismatch(
        &origin_name,
        origin_cache.config.mode,
        EndpointKind::PlainGet,
    ) {
        return resp;
    }

    let key = &req.path;
    let t_get_start = Instant::now();
    let mut value = cache_get(origin_cache, key);
    let total_get_time = t_get_start.elapsed();
    let mut total_miss_time = Duration::ZERO;

    if value.is_none() {
        if let Some(upstream_cdn) = runtime.upstream_cdn.as_ref() {
            logger.log_debug(&format!(
                "[FETCH][{}] Forwarding {} to upstream CDN '{}' at {}:{}",
                runtime.node_name,
                req.path,
                upstream_cdn.name,
                upstream_cdn.host,
                upstream_cdn.port
            ));
        } else {
            logger.log_debug(&format!(
                "[FETCH][{}] Fetching {} from origin {}:{}",
                runtime.node_name, item_path, origin_cache.config.host, origin_cache.config.port
            ));
        }
        let t_miss_start = Instant::now();
        let upstream_response = fetch_plain_upstream(
            runtime,
            &origin_cache.config,
            &req.path,
            &item_path,
            hop_count,
        )
        .await;
        total_miss_time = t_miss_start.elapsed();
        match upstream_response {
            Ok((200, body)) => {
                cache_put(origin_cache, key, &body, logger);
                value = Some(body);
            }
            Ok((status, body)) => {
                log_cache_stats(
                    origin_cache,
                    &runtime.node_name,
                    logger,
                    total_get_time,
                    total_miss_time,
                    stats_writer,
                );
                return proxied_response(status, body);
            }
            Err(err) => {
                log_cache_stats(
                    origin_cache,
                    &runtime.node_name,
                    logger,
                    total_get_time,
                    total_miss_time,
                    stats_writer,
                );
                return text_response(
                    502,
                    "Bad Gateway",
                    format!("Failed to fetch from upstream: {}\n", err),
                );
            }
        }
    }

    log_cache_stats(
        origin_cache,
        &runtime.node_name,
        logger,
        total_get_time,
        total_miss_time,
        stats_writer,
    );
    match value {
        Some(value) => binary_response(value),
        None => text_response(502, "Bad Gateway", "Failed to fetch from origin\n"),
    }
}
