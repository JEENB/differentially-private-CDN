//! `POST /miss/encrypted/<origin>` — encrypted miss request path.
//!
//! On a multi-tier topology, edge receives the request and forwards
//! it up the chain (bumping `X-Cdn-Hop-Count`) until reaching a
//! terminal tier, which POSTs to the origin's `/miss/encrypted`.
//! The origin decrypts, responds with the item, and asynchronously
//! (once enough unique misses have accumulated) POSTs a batch back
//! to the CDN via `/internal/origin-batch-update/<origin>`.

use std::collections::HashMap;
use std::sync::Arc;

use crate::cdn::http_util::{binary_response, header_value, post_binary, text_response};
use crate::cdn::origin_cache::{
    record_encrypted_miss_terminal_for_stats, reject_if_mode_mismatch, EndpointKind, OriginCache,
};
use crate::cdn::topology::ServerRuntime;
use crate::cdn::wire::CDN_HOP_COUNT_HEADER;
use crate::config::RequestOnMissMode;
use crate::encrypted_request::EncryptedMissRequest;
use crate::http::{HttpRequest, HttpResponse};

pub async fn handle_encrypted_miss(
    req: &HttpRequest,
    body: &[u8],
    origin_lookup: &HashMap<String, Arc<OriginCache>>,
    runtime: &ServerRuntime,
) -> HttpResponse {
    let origin_name = req.path.trim_start_matches("/miss/encrypted/").to_string();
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
        EndpointKind::EncryptedMiss,
    ) {
        return resp;
    }
    if origin_cache.config.request_on_miss != Some(RequestOnMissMode::EncryptedRequest) {
        return text_response(
            400,
            "Bad Request",
            format!(
                "Origin '{}' does not support encrypted miss requests\n",
                origin_name
            ),
        );
    }
    if EncryptedMissRequest::from_bytes(body).is_err() {
        return text_response(400, "Bad Request", "Malformed encrypted miss request\n");
    }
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

    let terminal_miss = runtime.upstream_cdn.is_none();
    let upstream_result = if let Some(upstream_cdn) = runtime.upstream_cdn.as_ref() {
        let next_hop = hop_count.saturating_add(1).to_string();
        let headers = vec![(CDN_HOP_COUNT_HEADER, next_hop.as_str())];
        post_binary(
            &upstream_cdn.host,
            upstream_cdn.port,
            &format!("/miss/encrypted/{}", origin_name),
            &headers,
            body,
        )
        .await
    } else {
        post_binary(
            &origin_cache.config.host,
            origin_cache.config.port,
            "/miss/encrypted",
            &[],
            body,
        )
        .await
    };

    if terminal_miss {
        record_encrypted_miss_terminal_for_stats(origin_cache);
    }

    match upstream_result {
        Ok((200, response_body)) => binary_response(response_body),
        Ok((status, response_body)) => text_response(
            status,
            "Bad Gateway",
            if response_body.is_empty() {
                format!("Origin '{}' rejected encrypted miss request\n", origin_name).into_bytes()
            } else {
                response_body
            },
        ),
        Err(err) => text_response(
            502,
            "Bad Gateway",
            format!("Encrypted miss forward failed: {}\n", err),
        ),
    }
}
