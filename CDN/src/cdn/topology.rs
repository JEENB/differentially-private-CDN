//! Tier topology helpers. The CDN can run as a single node (no
//! `[cdn_node.*]` sections) or as a chain/fan-out of tiers. Every
//! handler needs to:
//!   - resolve which tier a tier-qualified URL is addressed to,
//!   - potentially forward to that tier if it isn't us,
//!   - look up child/upstream/entry nodes by their role, and
//!   - resolve "which child sent this report" for promotion
//!     accounting (supporting both single-child and fan-out trees).
//!
//! Keeping all of that here lets handler code stay focused on
//! per-endpoint semantics.

use std::collections::HashSet;

use crate::cdn::http_util::{
    header_value, proxied_http_response, proxy_request_headers, send_http_request, text_response,
};
use crate::cdn::wire::CDN_HOP_COUNT_HEADER;
use crate::config::{CDNNodeConfig, CDNUpstreamConfig, OriginConfig};
use crate::http::{HttpRequest, HttpResponse};

/// Runtime view of the tier topology + this node's position in it.
/// Built once at startup and shared by `Arc` across all handlers.
#[derive(Debug, Clone)]
pub struct ServerRuntime {
    pub node_name: String,
    pub upstream_cdn: Option<CDNUpstreamConfig>,
    pub hop_limit: usize,
    pub topology_nodes: Vec<CDNNodeConfig>,
}

/// Header used by downstream tiers to identify themselves when
/// forwarding a PIR query or /report upstream. Required when this
/// node has more than one child.
pub const FROM_NODE_HEADER: &str = "X-From-Node";

/// True if this node is the topology's entry point — i.e. no other
/// tier lists it as their upstream. Client traffic must enter the
/// CDN here so tier-qualified paths work.
pub fn is_entry_node(runtime: &ServerRuntime) -> bool {
    !runtime
        .topology_nodes
        .iter()
        .any(|node| node.upstream_cdn.as_deref() == Some(runtime.node_name.as_str()))
}

/// Resolve a CDN node by name within the configured topology.
/// Returns `None` if the target is this node (nothing to forward) or
/// if the name is unknown.
pub fn node_config_by_name(runtime: &ServerRuntime, node_name: &str) -> Option<CDNUpstreamConfig> {
    if runtime.node_name == node_name {
        return None;
    }
    runtime
        .topology_nodes
        .iter()
        .find(|node| node.name == node_name)
        .map(|node| CDNUpstreamConfig {
            name: node.name.clone(),
            host: node.listen_host.clone(),
            port: node.listen_port,
        })
}

/// Resolve which downstream child originated a forwarded report.
///
/// Priority:
/// 1. If the request carries `X-From-Node: <child>`, validate it is
///    actually a configured downstream child of this node; return it.
/// 2. Otherwise fall back to inferring from topology:
///    - zero children  -> `Ok(None)`: we are a terminal tier
///    - exactly one    -> `Ok(Some(child))`
///    - multiple       -> `Err`: client must send `X-From-Node`.
pub fn resolve_missing_child_name(
    runtime: &ServerRuntime,
    req: &HttpRequest,
) -> Result<Option<String>, String> {
    let children = runtime
        .topology_nodes
        .iter()
        .filter(|node| node.upstream_cdn.as_deref() == Some(runtime.node_name.as_str()))
        .map(|node| node.name.clone())
        .collect::<Vec<_>>();
    if let Some(explicit) = header_value(req, FROM_NODE_HEADER) {
        let explicit = explicit.trim().to_string();
        if explicit.is_empty() {
            return Err(format!("{} header is empty", FROM_NODE_HEADER));
        }
        if children.iter().any(|name| name == &explicit) {
            return Ok(Some(explicit));
        }
        return Err(format!(
            "{} header '{}' is not a downstream child of '{}'",
            FROM_NODE_HEADER, explicit, runtime.node_name
        ));
    }
    match children.len() {
        0 => Ok(None),
        1 => Ok(children.into_iter().next()),
        _ => Err(format!(
            "node '{}' has multiple downstream children; client must send the {} header",
            runtime.node_name, FROM_NODE_HEADER
        )),
    }
}

pub fn parse_tiered_meta_path(
    path: &str,
    runtime: &ServerRuntime,
) -> Result<(String, String), String> {
    let parts = path.split('/').collect::<Vec<_>>();
    match parts.as_slice() {
        ["", "pir", "meta", origin] => Ok((runtime.node_name.clone(), (*origin).to_string())),
        ["", "pir", "meta", tier, origin] => Ok(((*tier).to_string(), (*origin).to_string())),
        _ => Err(
            "Invalid PIR metadata path. Expected /pir/meta/<origin> or /pir/meta/<tier>/<origin>"
                .to_string(),
        ),
    }
}

pub fn parse_tiered_setup_path(
    path: &str,
    runtime: &ServerRuntime,
) -> Result<(String, String), String> {
    let parts = path.split('/').collect::<Vec<_>>();
    match parts.as_slice() {
        ["", "pir", "setup", origin] => Ok((runtime.node_name.clone(), (*origin).to_string())),
        ["", "pir", "setup", tier, origin] => Ok(((*tier).to_string(), (*origin).to_string())),
        _ => Err(
            "Invalid PIR setup path. Expected /pir/setup/<origin> or /pir/setup/<tier>/<origin>"
                .to_string(),
        ),
    }
}

pub fn parse_tiered_query_path(
    path: &str,
    runtime: &ServerRuntime,
) -> Result<(String, String, String), String> {
    let parts = path.split('/').collect::<Vec<_>>();
    match parts.as_slice() {
        ["", "pir", "query", origin, mode] => Ok((
            runtime.node_name.clone(),
            (*origin).to_string(),
            (*mode).to_string(),
        )),
        ["", "pir", "query", tier, origin, mode] => Ok((
            (*tier).to_string(),
            (*origin).to_string(),
            (*mode).to_string(),
        )),
        _ => Err(
            "Invalid PIR query path. Expected /pir/query/<origin>/<mode> or /pir/query/<tier>/<origin>/<mode>"
                .to_string(),
        ),
    }
}

pub fn parse_tiered_report_path(
    path: &str,
    runtime: &ServerRuntime,
) -> Result<(String, String), String> {
    let parts = path.split('/').collect::<Vec<_>>();
    match parts.as_slice() {
        ["", "report"] => Err("Report path must include an origin".to_string()),
        ["", "report", origin] => Ok((runtime.node_name.clone(), (*origin).to_string())),
        ["", "report", tier, origin] => Ok(((*tier).to_string(), (*origin).to_string())),
        _ => Err(
            "Invalid report path. Expected /report/<origin> or /report/<tier>/<origin>".to_string(),
        ),
    }
}

/// If `target_tier` is this node, return `Ok(None)` — caller should
/// handle locally. If it's another tier, relay the request and
/// return the proxied response.
pub async fn maybe_proxy_tiered_request(
    req: &HttpRequest,
    body: &[u8],
    runtime: &ServerRuntime,
    target_tier: &str,
) -> Result<Option<HttpResponse>, String> {
    if target_tier == runtime.node_name {
        return Ok(None);
    }
    if !is_entry_node(runtime) {
        return Err(format!(
            "tier-qualified request for '{}' must be sent to the entry CDN node",
            target_tier
        ));
    }
    let target = node_config_by_name(runtime, target_tier)
        .ok_or_else(|| format!("Unknown target CDN tier '{}'", target_tier))?;
    let upstream_response = send_http_request(
        &target.host,
        target.port,
        &req.method,
        &req.path,
        &proxy_request_headers(req),
        body,
    )
    .await?;
    Ok(Some(proxied_http_response(upstream_response)))
}

pub fn child_node_config(runtime: &ServerRuntime, child_name: &str) -> Option<CDNUpstreamConfig> {
    runtime
        .topology_nodes
        .iter()
        .find(|node| {
            node.name == child_name
                && node.upstream_cdn.as_deref() == Some(runtime.node_name.as_str())
        })
        .map(|node| CDNUpstreamConfig {
            name: node.name.clone(),
            host: node.listen_host.clone(),
            port: node.listen_port,
        })
}

/// The topology's entry node — the tier that *no other* tier
/// references as its upstream. In a linear chain edge -> regional ->
/// parent, `edge` matches: edge.upstream_cdn = Some(regional), etc.
/// Parent and regional are each referenced by someone upstream of
/// them, leaving edge as the unique "only pointed away from" node.
///
/// Used as the destination for promote-to-edge mode regardless of
/// which tier triggered the promotion. Returns `None` if the entry
/// node cannot be uniquely identified.
pub fn entry_node_config(runtime: &ServerRuntime) -> Option<CDNUpstreamConfig> {
    let referenced_upstreams: HashSet<&str> = runtime
        .topology_nodes
        .iter()
        .filter_map(|n| n.upstream_cdn.as_deref())
        .collect();
    let entries = runtime
        .topology_nodes
        .iter()
        .filter(|node| !referenced_upstreams.contains(node.name.as_str()))
        .collect::<Vec<_>>();
    if entries.len() != 1 {
        return None;
    }
    let node = entries[0];
    Some(CDNUpstreamConfig {
        name: node.name.clone(),
        host: node.listen_host.clone(),
        port: node.listen_port,
    })
}

/// Plain-mode miss upstream. Multi-tier: forward to upstream CDN
/// with hop-count++. Single-tier: fetch directly from the origin.
pub async fn fetch_plain_upstream(
    runtime: &ServerRuntime,
    origin: &OriginConfig,
    request_path: &str,
    item_path: &str,
    hop_count: usize,
) -> Result<(u16, Vec<u8>), String> {
    use crate::cdn::http_util::fetch_http_get;
    if let Some(upstream_cdn) = runtime.upstream_cdn.as_ref() {
        fetch_http_get(
            &upstream_cdn.host,
            upstream_cdn.port,
            request_path,
            &[(
                CDN_HOP_COUNT_HEADER.to_string(),
                (hop_count.saturating_add(1)).to_string(),
            )],
        )
        .await
    } else {
        fetch_http_get(&origin.host, origin.port, item_path, &[]).await
    }
}

/// Simple 400 wrapper for the tier-proxy error path so handlers
/// can say `return bad_tier_request(err);` in one line.
pub fn bad_tier_request(err: impl std::fmt::Display) -> HttpResponse {
    text_response(400, "Bad Request", format!("{}\n", err))
}

#[cfg(test)]
mod tests {
    //! Protocol-flow tests for multi-tier topology helpers. These
    //! helpers drive which tier a request is routed to, which child
    //! is credited with a promotion report, and which node receives
    //! the promotion batch in `promote-to-edge` mode. Bugs here
    //! silently mis-route experimental traffic, so the tests cover
    //! fan-out, linear chains, and the header-based child-resolver
    //! fallback path introduced during the refactor.
    use super::*;
    use crate::config::CacheType;
    use crate::http::HttpRequest;

    fn node(name: &str, port: u16, upstream: Option<&str>) -> CDNNodeConfig {
        CDNNodeConfig {
            name: name.to_string(),
            listen_host: "127.0.0.1".to_string(),
            listen_port: port,
            cache_type: CacheType::LRU,
            cache_capacity: 8,
            upstream_cdn: upstream.map(|s| s.to_string()),
            pir_promotion_threshold: 0,
            pir_promotion_batch_size: 0,
            pir_sidecar_host: None,
            pir_sidecar_port: None,
        }
    }

    fn runtime(name: &str, nodes: Vec<CDNNodeConfig>) -> ServerRuntime {
        let upstream = nodes
            .iter()
            .find(|n| n.name == name)
            .and_then(|n| n.upstream_cdn.clone())
            .and_then(|up| nodes.iter().find(|n| n.name == up).cloned())
            .map(|n| CDNUpstreamConfig {
                name: n.name,
                host: n.listen_host,
                port: n.listen_port,
            });
        ServerRuntime {
            node_name: name.to_string(),
            upstream_cdn: upstream,
            hop_limit: nodes.len().max(1),
            topology_nodes: nodes,
        }
    }

    fn req(method: &str, path: &str, headers: Vec<(&str, &str)>) -> HttpRequest {
        HttpRequest {
            method: method.to_string(),
            path: path.to_string(),
            version: "HTTP/1.1".to_string(),
            headers: headers
                .into_iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        }
    }

    // ---- parse_tiered_*_path ----

    #[test]
    fn parse_tiered_meta_single_tier_defaults_to_current_node() {
        let rt = runtime("edge", vec![node("edge", 1, None)]);
        assert_eq!(
            parse_tiered_meta_path("/pir/meta/origin1", &rt).unwrap(),
            ("edge".to_string(), "origin1".to_string())
        );
    }

    #[test]
    fn parse_tiered_meta_tier_qualified_routes_to_named_tier() {
        let rt = runtime(
            "edge",
            vec![node("edge", 1, Some("regional")), node("regional", 2, None)],
        );
        assert_eq!(
            parse_tiered_meta_path("/pir/meta/regional/origin1", &rt).unwrap(),
            ("regional".to_string(), "origin1".to_string())
        );
    }

    #[test]
    fn parse_tiered_meta_invalid_shape_rejected() {
        let rt = runtime("edge", vec![node("edge", 1, None)]);
        assert!(parse_tiered_meta_path("/pir/meta", &rt).is_err());
        assert!(parse_tiered_meta_path("/pir/meta/a/b/c", &rt).is_err());
    }

    #[test]
    fn parse_tiered_query_accepts_both_mode_suffixes() {
        let rt = runtime("edge", vec![node("edge", 1, None)]);
        let (tier, origin, mode) = parse_tiered_query_path("/pir/query/origin1/full", &rt).unwrap();
        assert_eq!(
            (tier.as_str(), origin.as_str(), mode.as_str()),
            ("edge", "origin1", "full")
        );
        let (_, _, mode) = parse_tiered_query_path("/pir/query/origin1/subset", &rt).unwrap();
        assert_eq!(mode, "subset");
    }

    #[test]
    fn parse_tiered_query_tier_qualified_extracts_tier_origin_and_mode() {
        let rt = runtime("edge", vec![node("edge", 1, None)]);
        let (tier, origin, mode) =
            parse_tiered_query_path("/pir/query/regional/origin1/subset", &rt).unwrap();
        assert_eq!(tier, "regional");
        assert_eq!(origin, "origin1");
        assert_eq!(mode, "subset");
    }

    #[test]
    fn parse_tiered_report_rejects_missing_origin() {
        let rt = runtime("edge", vec![node("edge", 1, None)]);
        let err = parse_tiered_report_path("/report", &rt).unwrap_err();
        assert!(err.contains("must include an origin"));
    }

    // ---- resolve_missing_child_name ----

    #[test]
    fn resolve_missing_child_returns_none_for_terminal_tier() {
        // "parent" has no children that point to it as upstream.
        let rt = runtime(
            "parent",
            vec![node("edge", 1, Some("parent")), node("parent", 2, None)],
        );
        // edge -> parent. So parent has one child: "edge".
        // (Corrected: terminal means leaf, not root.)
        // Here we simulate a runtime with ZERO children instead.
        let rt2 = runtime("parent", vec![node("parent", 2, None)]);
        assert_eq!(
            resolve_missing_child_name(&rt2, &req("POST", "/x", vec![])).unwrap(),
            None
        );
        // And test the original (parent has one child): resolution
        // should return that child implicitly.
        assert_eq!(
            resolve_missing_child_name(&rt, &req("POST", "/x", vec![])).unwrap(),
            Some("edge".to_string())
        );
    }

    #[test]
    fn resolve_missing_child_single_child_without_header_returns_it() {
        let rt = runtime(
            "regional",
            vec![node("edge", 1, Some("regional")), node("regional", 2, None)],
        );
        assert_eq!(
            resolve_missing_child_name(&rt, &req("POST", "/x", vec![])).unwrap(),
            Some("edge".to_string())
        );
    }

    #[test]
    fn resolve_missing_child_multi_child_without_header_errors() {
        // Regional has TWO edges underneath it. Without X-From-Node
        // we don't know which edge sent the report.
        let rt = runtime(
            "regional",
            vec![
                node("edge-a", 1, Some("regional")),
                node("edge-b", 2, Some("regional")),
                node("regional", 3, None),
            ],
        );
        let err = resolve_missing_child_name(&rt, &req("POST", "/x", vec![])).unwrap_err();
        assert!(err.contains("multiple downstream children"), "err: {}", err);
        assert!(err.contains("X-From-Node"), "err: {}", err);
    }

    #[test]
    fn resolve_missing_child_multi_child_valid_header_accepted() {
        let rt = runtime(
            "regional",
            vec![
                node("edge-a", 1, Some("regional")),
                node("edge-b", 2, Some("regional")),
                node("regional", 3, None),
            ],
        );
        let result =
            resolve_missing_child_name(&rt, &req("POST", "/x", vec![("X-From-Node", "edge-b")]))
                .unwrap();
        assert_eq!(result, Some("edge-b".to_string()));
    }

    #[test]
    fn resolve_missing_child_rejects_header_for_non_child_node() {
        // Sending X-From-Node pointing at a node that is NOT one of
        // our children must be rejected — otherwise a misbehaving
        // peer could credit its reports to any window it names.
        let rt = runtime(
            "regional",
            vec![
                node("edge-a", 1, Some("regional")),
                node("regional", 2, Some("parent")),
                node("parent", 3, None),
            ],
        );
        let err =
            resolve_missing_child_name(&rt, &req("POST", "/x", vec![("X-From-Node", "parent")]))
                .unwrap_err();
        assert!(err.contains("not a downstream child"), "err: {}", err);
    }

    #[test]
    fn resolve_missing_child_rejects_empty_header() {
        let rt = runtime("regional", vec![node("regional", 1, None)]);
        let err = resolve_missing_child_name(&rt, &req("POST", "/x", vec![("X-From-Node", "   ")]))
            .unwrap_err();
        assert!(err.contains("empty"), "err: {}", err);
    }

    // ---- entry_node_config / is_entry_node ----

    #[test]
    fn entry_node_linear_chain_picks_unique_entry() {
        // edge -> regional -> parent: entry should be "edge"
        // (the only node not referenced as anyone's upstream).
        let rt = runtime(
            "regional",
            vec![
                node("edge", 1, Some("regional")),
                node("regional", 2, Some("parent")),
                node("parent", 3, None),
            ],
        );
        let entry = entry_node_config(&rt).expect("linear chain has a unique entry");
        assert_eq!(entry.name, "edge");
    }

    #[test]
    fn entry_node_multi_edge_topology_is_ambiguous_so_returns_none() {
        // Two edges share a regional: neither is referenced as any
        // other node's upstream, so there is no unique entry point.
        let rt = runtime(
            "regional",
            vec![
                node("edge-a", 1, Some("regional")),
                node("edge-b", 2, Some("regional")),
                node("regional", 3, None),
            ],
        );
        // entry_node_config returns None when entries.len() != 1.
        assert!(entry_node_config(&rt).is_none());
    }

    #[test]
    fn entry_node_single_tier_returns_that_tier() {
        let rt = runtime("solo", vec![node("solo", 1, None)]);
        let entry = entry_node_config(&rt).expect("solo tier is its own entry");
        assert_eq!(entry.name, "solo");
    }

    #[test]
    fn is_entry_node_detects_leaf_vs_parent() {
        let rt_edge = runtime(
            "edge",
            vec![node("edge", 1, Some("regional")), node("regional", 2, None)],
        );
        let rt_regional = runtime(
            "regional",
            vec![node("edge", 1, Some("regional")), node("regional", 2, None)],
        );
        assert!(is_entry_node(&rt_edge), "edge has no children → entry");
        assert!(
            !is_entry_node(&rt_regional),
            "regional has 'edge' as its child → not entry"
        );
    }

    #[test]
    fn node_config_by_name_returns_none_for_self() {
        let rt = runtime("edge", vec![node("edge", 1, None)]);
        assert!(node_config_by_name(&rt, "edge").is_none());
    }

    #[test]
    fn node_config_by_name_returns_unknown_as_none() {
        let rt = runtime("edge", vec![node("edge", 1, None)]);
        assert!(node_config_by_name(&rt, "ghost").is_none());
    }

    #[test]
    fn node_config_by_name_returns_known_peer() {
        let rt = runtime(
            "edge",
            vec![node("edge", 1, Some("regional")), node("regional", 2, None)],
        );
        let cfg = node_config_by_name(&rt, "regional").unwrap();
        assert_eq!(cfg.name, "regional");
        assert_eq!(cfg.port, 2);
    }
}
