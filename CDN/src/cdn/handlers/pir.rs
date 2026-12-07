//! PIR-shaped endpoints: `/pir/meta`, `/pir/setup`, `/pir/query`.
//! Each handler enforces the per-origin mode gate, optionally
//! forwards to a different tier when the URL is tier-qualified, and
//! (for subset mode) ingests the subset query as `rounds` OUE
//! reports into the DPLFU cache + promotion tracker.

use std::collections::HashMap;
use std::sync::Arc;

use crate::cdn::handlers::internal::maybe_flush_promotion_window;
use crate::cdn::http_util::{
    binary_response, header_value, json_response_with_headers, text_response,
};
use crate::cdn::origin_cache::{
    ensure_pir_sidecar_ready, metadata_headers, record_pir_query_success_for_stats,
    reject_if_mode_mismatch, sync_pir_state_from_cache, EndpointKind, OriginCache,
};
use crate::cdn::promotion::pack_subset_indices_as_bitvector;
use crate::cdn::topology::{
    bad_tier_request, maybe_proxy_tiered_request, parse_tiered_meta_path, parse_tiered_query_path,
    parse_tiered_setup_path, resolve_missing_child_name, ServerRuntime,
};
use crate::http::{HttpRequest, HttpResponse};
use crate::logger::Logger;
use crate::pir::PirMode;

pub async fn handle_pir_meta(
    req: &HttpRequest,
    origin_lookup: &HashMap<String, Arc<OriginCache>>,
    runtime: &ServerRuntime,
    logger: &Logger,
) -> HttpResponse {
    let (target_tier, origin_name) = match parse_tiered_meta_path(&req.path, runtime) {
        Ok(parsed) => parsed,
        Err(err) => return bad_tier_request(err),
    };
    match maybe_proxy_tiered_request(req, &[], runtime, &target_tier).await {
        Ok(Some(response)) => return response,
        Ok(None) => {}
        Err(err) => return bad_tier_request(err),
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
        EndpointKind::PirCommon,
    ) {
        return resp;
    }
    let pir_state = match origin_cache.pir_state.as_ref() {
        Some(state) => state,
        None => {
            return text_response(
                400,
                "Bad Request",
                format!("Origin '{}' is not PIR-enabled\n", origin_name),
            )
        }
    };
    ensure_pir_sidecar_ready(origin_cache, logger);
    sync_pir_state_from_cache(origin_cache, logger);
    json_response_with_headers(
        pir_state
            .meta_for_node(
                &runtime.node_name,
                origin_cache
                    .metadata_version
                    .load(std::sync::atomic::Ordering::Relaxed),
            )
            .to_json(),
        metadata_headers(origin_cache, runtime),
    )
}

pub async fn handle_pir_setup(
    req: &HttpRequest,
    body: &[u8],
    origin_lookup: &HashMap<String, Arc<OriginCache>>,
    runtime: &ServerRuntime,
    logger: &Logger,
) -> HttpResponse {
    let (target_tier, origin_name) = match parse_tiered_setup_path(&req.path, runtime) {
        Ok(parsed) => parsed,
        Err(err) => return bad_tier_request(err),
    };
    match maybe_proxy_tiered_request(req, body, runtime, &target_tier).await {
        Ok(Some(response)) => return response,
        Ok(None) => {}
        Err(err) => return bad_tier_request(err),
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
        EndpointKind::PirCommon,
    ) {
        return resp;
    }
    let pir_state = match origin_cache.pir_state.as_ref() {
        Some(state) => state,
        None => {
            return text_response(
                400,
                "Bad Request",
                format!("Origin '{}' is not PIR-enabled\n", origin_name),
            )
        }
    };
    ensure_pir_sidecar_ready(origin_cache, logger);

    let mode = match header_value(req, "X-Pir-Mode").and_then(PirMode::from_str) {
        Some(mode) => mode,
        None => return text_response(400, "Bad Request", "Missing or invalid X-Pir-Mode header\n"),
    };
    // X-Pir-Mode must match the origin's configured mode: a PirFull
    // origin can only set up Full sessions, a PirSubset origin can
    // only set up Subset sessions.
    let expected_pir_mode = origin_cache.config.mode.pir_query_mode();
    if Some(mode.clone()) != expected_pir_mode {
        return text_response(
            400,
            "Bad Request",
            format!(
                "X-Pir-Mode '{}' does not match origin '{}' mode={}\n",
                mode.as_str(),
                origin_name,
                origin_cache.config.mode.as_str()
            ),
        );
    }
    let galois_len =
        match header_value(req, "X-Galois-Length").and_then(|value| value.parse::<usize>().ok()) {
            Some(value) if value <= body.len() => value,
            _ => {
                return text_response(
                    400,
                    "Bad Request",
                    "Missing or invalid X-Galois-Length header\n",
                )
            }
        };
    let galois_blob = &body[..galois_len];
    let gsw_blob = &body[galois_len..];
    match pir_state.register_session(mode.clone(), galois_blob, gsw_blob) {
        Ok(session) => json_response_with_headers(
            format!(
                "{{\"session_id\":{},\"origin\":\"{}\",\"mode\":\"{}\",\"node_name\":\"{}\",\"metadata_version\":{}}}",
                session.session_id,
                session.origin,
                mode.as_str(),
                runtime.node_name,
                origin_cache.metadata_version.load(std::sync::atomic::Ordering::Relaxed),
            ),
            metadata_headers(origin_cache, runtime),
        ),
        Err(err) => text_response(400, "Bad Request", format!("PIR setup failed: {}\n", err)),
    }
}

fn parse_subset_header(req: &HttpRequest) -> Result<Vec<u64>, String> {
    let raw = header_value(req, "X-Pir-Subset")
        .ok_or_else(|| "Missing X-Pir-Subset header".to_string())?;
    raw.split(',')
        .filter(|token| !token.trim().is_empty())
        .map(|token| {
            token
                .trim()
                .parse::<u64>()
                .map_err(|_| format!("Invalid subset index '{}'", token.trim()))
        })
        .collect()
}

/// Extract the client-perturbed OUE subset report, if present.
///
/// The report is carried in the `X-Pir-Subset-Report` header as a
/// lowercase hex string. Its length must equal `ceil(catalog_size / 8)`
/// bytes — i.e. a packed bit vector over the PIR catalog.
///
/// Returns `Ok(None)` when the header is absent (so the handler can
/// fall back to deterministic packing); `Ok(Some(bytes))` on success;
/// `Err` on any decoding/length mismatch so clients can't silently
/// corrupt the estimator with garbage.
fn parse_subset_report_header(
    req: &HttpRequest,
    expected_len: usize,
) -> Result<Option<Vec<u8>>, String> {
    let raw = match header_value(req, "X-Pir-Subset-Report") {
        Some(value) => value.trim(),
        None => return Ok(None),
    };
    if raw.is_empty() {
        return Ok(None);
    }
    let bytes = crate::encrypted_request::hex_decode(raw)?;
    if bytes.len() != expected_len {
        return Err(format!(
            "X-Pir-Subset-Report length {} does not match expected bitvector length {}",
            bytes.len(),
            expected_len
        ));
    }
    Ok(Some(bytes))
}

pub async fn handle_pir_query(
    req: &HttpRequest,
    body: &[u8],
    origin_lookup: &HashMap<String, Arc<OriginCache>>,
    runtime: &ServerRuntime,
    logger: &Logger,
) -> HttpResponse {
    let (target_tier, origin_name, mode_str) = match parse_tiered_query_path(&req.path, runtime) {
        Ok(parsed) => parsed,
        Err(err) => return bad_tier_request(err),
    };
    match maybe_proxy_tiered_request(req, body, runtime, &target_tier).await {
        Ok(Some(response)) => return response,
        Ok(None) => {}
        Err(err) => return bad_tier_request(err),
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
    let endpoint_kind = match mode_str.as_str() {
        "full" => EndpointKind::PirQueryFull,
        "subset" => EndpointKind::PirQuerySubset,
        _ => {
            return text_response(
                400,
                "Bad Request",
                "Invalid PIR query mode. Expected 'full' or 'subset'\n",
            )
        }
    };
    if let Some(resp) =
        reject_if_mode_mismatch(&origin_name, origin_cache.config.mode, endpoint_kind)
    {
        return resp;
    }
    let pir_state = match origin_cache.pir_state.as_ref() {
        Some(state) => state,
        None => {
            return text_response(
                400,
                "Bad Request",
                format!("Origin '{}' is not PIR-enabled\n", origin_name),
            )
        }
    };
    ensure_pir_sidecar_ready(origin_cache, logger);
    let child_miss = match resolve_missing_child_name(runtime, req) {
        Ok(value) => value,
        Err(err) => return bad_tier_request(err),
    };

    let session_id =
        match header_value(req, "X-Pir-Session").and_then(|value| value.parse::<u64>().ok()) {
            Some(session_id) => session_id,
            None => {
                return text_response(
                    400,
                    "Bad Request",
                    "Missing or invalid X-Pir-Session header\n",
                )
            }
        };

    let result = match mode_str.as_str() {
        "full" => pir_state.query_full(session_id, body),
        "subset" => match parse_subset_header(req) {
            Ok(subset) => {
                let result = pir_state.query_subset(session_id, &subset, body);
                // The DP report for a subset query is:
                //   * preferentially the client-perturbed bit vector
                //     carried in X-Pir-Subset-Report (hex-encoded), so
                //     the OUE compounded (p, q) that the origin was
                //     configured with actually match the distribution
                //     of the report;
                //   * as a backward-compat fallback, a deterministic
                //     bitmap of the true subset (no noise). That path
                //     does not yield valid DP and is only kept so a
                //     client that hasn't been upgraded still populates
                //     the eviction signal.
                if result.is_ok() {
                    if let Some(ref dp_cache) = origin_cache.dp_cache {
                        let catalog_size = pir_state.catalog_size();
                        let expected_len = ((catalog_size as usize) + 7) / 8;
                        let (packed_report, perturbed) =
                            match parse_subset_report_header(req, expected_len) {
                                Ok(Some(bytes)) => (bytes, true),
                                Ok(None) => {
                                    match pack_subset_indices_as_bitvector(&subset, catalog_size) {
                                        Ok(packed) => (packed, false),
                                        Err(err) => {
                                            return text_response(
                                                400,
                                                "Bad Request",
                                                format!("Invalid subset report: {}\n", err),
                                            );
                                        }
                                    }
                                }
                                Err(err) => return bad_tier_request(err),
                            };
                        let report_len = packed_report.len();
                        // One subset query = one OUE report. The
                        // origin's `pir_subset_rounds` was plumbed into
                        // `OUE::new_with_rounds` at cache-build time so
                        // the server's debiasing uses the same
                        // compounded (p, q) that the client used when
                        // it drew this bit vector. Don't ingest more
                        // than once.
                        dp_cache.add_report(packed_report.clone());
                        let mut window_ready = false;
                        if let (Some(child_name), Some(ref tracker)) = (
                            child_miss.as_deref(),
                            origin_cache.promotion_tracker.as_ref(),
                        ) {
                            window_ready = tracker.record_report(child_name, &packed_report);
                            if window_ready {
                                if let Err(err) = maybe_flush_promotion_window(
                                    origin_cache,
                                    runtime,
                                    logger,
                                    child_name,
                                )
                                .await
                                {
                                    logger.log(&format!(
                                        "[PROMOTION] Failed subset-triggered promotion for origin '{}' child '{}': {}",
                                        origin_name, child_name, err
                                    ));
                                }
                            }
                        }
                        logger.log_debug(&format!(
                            "[PIR] Ingested subset query as OUE report for origin '{}' (subset_size={}, report_bytes={}, subset_rounds={}, client_perturbed={}, window_flushed={})",
                            origin_name,
                            subset.len(),
                            report_len,
                            origin_cache.config.pir_subset_rounds.max(1),
                            perturbed,
                            window_ready
                        ));
                        if !perturbed && origin_cache.config.pir_subset_rounds.max(1) > 1 {
                            logger.log(&format!(
                                "[PIR][WARN] origin '{}' uses pir_subset_rounds={} but client sent no X-Pir-Subset-Report; DP debiasing will be biased. Please upgrade the client.",
                                origin_name,
                                origin_cache.config.pir_subset_rounds
                            ));
                        }
                    }
                }
                result
            }
            Err(err) => return bad_tier_request(err),
        },
        _ => {
            // Unreachable due to the earlier EndpointKind gate, but
            // kept for defensive robustness.
            return text_response(
                400,
                "Bad Request",
                "Invalid PIR query mode. Expected 'full' or 'subset'\n",
            );
        }
    };

    match result {
        Ok(response_blob) => {
            record_pir_query_success_for_stats(origin_cache);
            let mut response = binary_response(response_blob);
            response
                .headers
                .extend(metadata_headers(origin_cache, runtime));
            response
        }
        Err(err) => text_response(400, "Bad Request", format!("PIR query failed: {}\n", err)),
    }
}

#[cfg(test)]
mod tests {
    //! Tests for the header parsers the PIR query handler uses. The
    //! subset-report parser in particular is on the DP-report
    //! critical path: malformed hex or wrong-length bit vectors
    //! would otherwise corrupt the DPLFU aggregator. `parse_subset`
    //! and `parse_subset_report_header` are private to this file,
    //! so the tests live here.
    use super::*;
    use crate::http::HttpRequest;

    fn req_with_headers(headers: &[(&str, &str)]) -> HttpRequest {
        HttpRequest {
            method: "POST".to_string(),
            path: "/pir/query/origin1/subset".to_string(),
            version: "HTTP/1.1".to_string(),
            headers: headers
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        }
    }

    // ---- parse_subset_header (the X-Pir-Subset list) ----

    #[test]
    fn parse_subset_header_accepts_well_formed_csv() {
        let r = req_with_headers(&[("X-Pir-Subset", "0,3, 7 ,12")]);
        assert_eq!(parse_subset_header(&r).unwrap(), vec![0, 3, 7, 12]);
    }

    #[test]
    fn parse_subset_header_ignores_empty_tokens() {
        // Trailing comma / double commas should not produce a
        // spurious index.
        let r = req_with_headers(&[("X-Pir-Subset", "0,,3,")]);
        assert_eq!(parse_subset_header(&r).unwrap(), vec![0, 3]);
    }

    #[test]
    fn parse_subset_header_rejects_non_numeric_token() {
        let r = req_with_headers(&[("X-Pir-Subset", "0,banana,3")]);
        let err = parse_subset_header(&r).unwrap_err();
        assert!(err.contains("Invalid subset index"), "err: {}", err);
        assert!(
            err.contains("banana"),
            "err should name the bad token: {}",
            err
        );
    }

    #[test]
    fn parse_subset_header_rejects_missing_header() {
        let r = req_with_headers(&[]);
        let err = parse_subset_header(&r).unwrap_err();
        assert!(err.contains("Missing X-Pir-Subset"), "err: {}", err);
    }

    // ---- parse_subset_report_header (the perturbed-bitvector hex) ----

    #[test]
    fn parse_subset_report_absent_header_returns_none() {
        // Back-compat: old clients may not send the header. Server
        // must tolerate that and fall back to the deterministic
        // packing path.
        let r = req_with_headers(&[]);
        assert!(parse_subset_report_header(&r, 4).unwrap().is_none());
    }

    #[test]
    fn parse_subset_report_empty_header_treated_as_absent() {
        // An empty or whitespace-only value is interpreted as "not
        // sent" rather than a validation error; this way a
        // forgotten client config won't block traffic.
        let r = req_with_headers(&[("X-Pir-Subset-Report", "   ")]);
        assert!(parse_subset_report_header(&r, 4).unwrap().is_none());
    }

    #[test]
    fn parse_subset_report_valid_hex_of_expected_length_accepted() {
        // catalog=16 bits -> 2 bytes. Hex "81ff" is bytes [0x81, 0xFF].
        let r = req_with_headers(&[("X-Pir-Subset-Report", "81ff")]);
        let out = parse_subset_report_header(&r, 2).unwrap().unwrap();
        assert_eq!(out, vec![0x81u8, 0xFFu8]);
    }

    #[test]
    fn parse_subset_report_wrong_length_rejected() {
        // Server expects 2 bytes for catalog_size=16, but the
        // client sent only 1. The aggregator would otherwise
        // silently ingest a truncated report, biasing debiasing.
        let r = req_with_headers(&[("X-Pir-Subset-Report", "81")]);
        let err = parse_subset_report_header(&r, 2).unwrap_err();
        assert!(err.contains("does not match expected"), "err: {}", err);
    }

    #[test]
    fn parse_subset_report_invalid_hex_rejected() {
        let r = req_with_headers(&[("X-Pir-Subset-Report", "nothex")]);
        assert!(parse_subset_report_header(&r, 3).is_err());
    }

    #[test]
    fn parse_subset_report_header_value_is_trimmed() {
        // Whitespace around the hex string is stripped (HTTP header
        // values often pick up incidental spaces).
        let r = req_with_headers(&[("X-Pir-Subset-Report", "  81ff  ")]);
        let out = parse_subset_report_header(&r, 2).unwrap().unwrap();
        assert_eq!(out, vec![0x81u8, 0xFFu8]);
    }
}
