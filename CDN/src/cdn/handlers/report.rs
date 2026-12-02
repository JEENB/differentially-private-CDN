//! `POST /report/*` — explicit DP reports. Only accepted for
//! origins with `mode = pir-full`. PirSubset origins produce their
//! reports implicitly via subset queries; Plain origins have no
//! DP state.

use std::collections::HashMap;
use std::sync::Arc;

use crate::cdn::handlers::internal::maybe_flush_promotion_window;
use crate::cdn::http_util::{header_value, text_response};
use crate::cdn::origin_cache::{
    metadata_headers, reject_if_mode_mismatch, EndpointKind, OriginCache,
};
use crate::cdn::topology::{
    bad_tier_request, maybe_proxy_tiered_request, parse_tiered_report_path,
    resolve_missing_child_name, ServerRuntime,
};
use crate::http::{HttpRequest, HttpResponse};
use crate::logger::Logger;

pub async fn handle_report_post(
    req: &HttpRequest,
    body: &[u8],
    origin_lookup: &HashMap<String, Arc<OriginCache>>,
    runtime: &ServerRuntime,
    logger: &Logger,
) -> HttpResponse {
    if req.path != "/report" && !req.path.starts_with("/report/") {
        return text_response(
            404,
            "Not Found",
            "POST endpoint not found. Use /report, /report/<origin>, or /report/<tier>/<origin>\n",
        );
    }
    let (target_tier, origin_name) = if req.path.starts_with("/report/") {
        match parse_tiered_report_path(&req.path, runtime) {
            Ok(parsed) => parsed,
            Err(err) => return bad_tier_request(err),
        }
    } else {
        (
            runtime.node_name.clone(),
            header_value(req, "X-Origin")
                .map(|value| value.to_string())
                .unwrap_or_else(|| origin_lookup.keys().next().cloned().unwrap_or_default()),
        )
    };
    match maybe_proxy_tiered_request(req, body, runtime, &target_tier).await {
        Ok(Some(response)) => return response,
        Ok(None) => {}
        Err(err) => return bad_tier_request(err),
    }
    match origin_lookup.get(&origin_name) {
        Some(origin_cache) => {
            if let Some(resp) = reject_if_mode_mismatch(
                &origin_name,
                origin_cache.config.mode,
                EndpointKind::Report,
            ) {
                return resp;
            }
            if let Some(ref dp_cache) = origin_cache.dp_cache {
                let child_miss = match resolve_missing_child_name(runtime, req) {
                    Ok(value) => value,
                    Err(err) => return bad_tier_request(err),
                };
                // DP protocol is implicitly OUE. If the client still
                // sends X-DP-Protocol for back-compat, require it to
                // be OUE; otherwise accept the report as-is.
                if let Some(proto) = header_value(req, "X-DP-Protocol") {
                    if !proto.eq_ignore_ascii_case("OUE") {
                        return text_response(
                            400,
                            "Bad Request",
                            format!(
                                "Unsupported DP protocol '{}'. Only OUE is accepted.\n",
                                proto
                            ),
                        );
                    }
                }
                dp_cache.add_report(body.to_vec());
                if let (Some(child_name), Some(ref tracker)) = (
                    child_miss.as_deref(),
                    origin_cache.promotion_tracker.as_ref(),
                ) {
                    if tracker.record_report(child_name, body) {
                        if let Err(err) =
                            maybe_flush_promotion_window(origin_cache, runtime, logger, child_name)
                                .await
                        {
                            logger.log(&format!(
                                "[PROMOTION] Failed full-PIR promotion for origin '{}' child '{}': {}",
                                origin_name, child_name, err
                            ));
                        }
                    }
                }
                let mut response = text_response(200, "OK", "Report received\n");
                response
                    .headers
                    .extend(metadata_headers(origin_cache, runtime));
                response
            } else {
                text_response(
                    400,
                    "Bad Request",
                    format!("Origin '{}' does not use DP cache\n", origin_name),
                )
            }
        }
        None => text_response(
            404,
            "Origin Not Found",
            format!("Origin '{}' not found\n", origin_name),
        ),
    }
}
