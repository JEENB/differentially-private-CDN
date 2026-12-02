use std::collections::HashMap;
use std::fs;

use crate::encrypted_request::compute_batch_size;
use crate::pir::PirMode;

fn parse_bool(raw: &str) -> Option<bool> {
    match raw.trim().to_lowercase().as_str() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CacheType {
    LRU,
    LFU,
    DPLFU,
}

impl CacheType {
    pub fn from_str(s: &str) -> Option<Self> {
        match s.to_lowercase().as_str() {
            "lru" => Some(CacheType::LRU),
            "lfu" => Some(CacheType::LFU),
            "dplfu" => Some(CacheType::DPLFU),
            _ => None,
        }
    }
}

impl Default for CacheType {
    fn default() -> Self {
        CacheType::LRU
    }
}

/// Top-level run mode for an origin. Each origin in a CDN declares
/// exactly one mode; the CDN's request dispatcher enforces that only
/// endpoints compatible with that mode are served for this origin.
///
/// * `Plain`     — plaintext caching only (LRU or LFU). No DP, no PIR.
///                 Accepts GET /<origin>/item/<id> and internal
///                 snapshot/stats endpoints only.
/// * `PirFull`   — DP-LFU cache + OnionPIR sidecar. Clients issue full
///                 PIR queries and send explicit OUE reports to /report.
///                 Encrypted miss path is available for non-resident items.
/// * `PirSubset` — DP-LFU cache + OnionPIR sidecar. Clients issue subset
///                 PIR queries; each subset query serves as its own OUE
///                 report (single subset packed into one perturbed
///                 bitvector, sent `pir_subset_rounds` times per query).
///                 Explicit /report is not accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OriginMode {
    Plain,
    PirFull,
    PirSubset,
}

impl OriginMode {
    pub fn from_str(s: &str) -> Option<Self> {
        match s.trim().to_lowercase().as_str() {
            "plain" => Some(Self::Plain),
            "pir-full" | "pir_full" | "pirfull" => Some(Self::PirFull),
            "pir-subset" | "pir_subset" | "pirsubset" => Some(Self::PirSubset),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Plain => "plain",
            Self::PirFull => "pir-full",
            Self::PirSubset => "pir-subset",
        }
    }

    pub fn is_pir(&self) -> bool {
        !matches!(self, Self::Plain)
    }

    /// The PIR query shape this mode expects. Plain has no PIR.
    pub fn pir_query_mode(&self) -> Option<PirMode> {
        match self {
            Self::Plain => None,
            Self::PirFull => Some(PirMode::Full),
            Self::PirSubset => Some(PirMode::Subset),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequestOnMissMode {
    EncryptedRequest,
}

impl RequestOnMissMode {
    pub fn from_str(s: &str) -> Option<Self> {
        match s.trim().to_lowercase().as_str() {
            "encrypted_request" => Some(Self::EncryptedRequest),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::EncryptedRequest => "encrypted_request",
        }
    }
}

/// Which promotion topology a tier uses when its `PromotionTracker` flushes.
///
/// * `CascadeDown` (default, legacy behavior): push the top-K items to this
///   node's direct child only. Items percolate one hop per flush window.
/// * `PromoteToEdge`: push the top-K items directly to the topology's entry
///   node (edge). Whatever the edge evicts to make room is spilled upward
///   to its parent, and so on recursively until the topmost tier drops its
///   evictees. Any tier's flush (parent's, regional's, ...) targets edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromotionMode {
    CascadeDown,
    PromoteToEdge,
}

impl PromotionMode {
    pub fn from_str(s: &str) -> Option<Self> {
        match s.trim().to_lowercase().as_str() {
            "cascade-down" | "cascade_down" | "cascade" => Some(Self::CascadeDown),
            "promote-to-edge" | "promote_to_edge" | "promote-edge" | "promote_edge" => {
                Some(Self::PromoteToEdge)
            }
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::CascadeDown => "cascade-down",
            Self::PromoteToEdge => "promote-to-edge",
        }
    }
}

impl Default for PromotionMode {
    fn default() -> Self {
        PromotionMode::CascadeDown
    }
}

#[derive(Debug, Clone)]
pub struct OriginConfig {
    pub name: String,
    pub host: String,
    pub port: u16,
    /// Run mode for this origin. Source of truth for which endpoints
    /// are accepted and how DP reporting is performed. All downstream
    /// code should branch on `mode` rather than re-deriving from
    /// individual flags.
    pub mode: OriginMode,
    pub cache_type: CacheType,
    pub cache_capacity: usize,
    // DP parameters (OUE-only; `dp_protocol` is implicit).
    pub dp_epsilon: Option<f64>,
    /// Whether cache mutations reset DP estimator state. When false,
    /// estimators keep their aggregate state except for per-index
    /// lifecycle updates: removed indices go to 0, newly occupied
    /// indices start at 1.
    pub reset_frequency_estimator: bool,
    /// Number of OUE rounds per subset report (PirSubset only). For
    /// `PirFull` this is always 1. For `PirSubset` it must be >= 1;
    /// `pir_subset_rounds > 1` re-parameterises OUE via
    /// `OUE::new_with_rounds` so multi-round accounting is correct.
    pub pir_subset_rounds: i32,
    /// Logical DP domain size. Derived: equals `pir_catalog_size`
    /// for PIR modes, falls back to `cache_capacity` for Plain if a
    /// DP-LFU cache were ever requested in Plain (not currently allowed).
    pub dp_domain_size: Option<u64>,
    /// Derived from `mode`: `mode != Plain`. Kept as a field so
    /// downstream code needn't re-check the enum.
    pub pir_enabled: bool,
    pub pir_catalog_size: Option<u64>,
    pub pir_item_size: Option<usize>,
    pub pir_sidecar_host: Option<String>,
    pub pir_sidecar_port: Option<u16>,
    /// Derived from `mode`: `[Full]` for PirFull, `[Subset]` for
    /// PirSubset, empty for Plain.
    pub pir_modes: Option<Vec<PirMode>>,
    pub request_on_miss: Option<RequestOnMissMode>,
    pub miss_batch_fraction: Option<f64>,
    pub origin_public_key_path: Option<String>,
    pub batch_update_token: Option<String>,
    pub pir_promotion_mode: PromotionMode,
}

#[derive(Debug, Clone)]
pub struct CDNConfig {
    pub listen_host: String,
    pub listen_port: u16,
    pub max_cache_entries: usize,
    pub default_ttl_seconds: i32,
    pub origins: Vec<OriginConfig>,
    pub node_name: Option<String>,
    pub upstream_cdn: Option<CDNUpstreamConfig>,
    pub topology_nodes: Vec<CDNNodeConfig>,
}

impl Default for CDNConfig {
    fn default() -> Self {
        Self {
            listen_host: "0.0.0.0".to_string(),
            listen_port: 8080,
            max_cache_entries: 1024,
            default_ttl_seconds: 60,
            origins: Vec::new(),
            node_name: None,
            upstream_cdn: None,
            topology_nodes: Vec::new(),
        }
    }
}

impl CDNConfig {
    pub fn is_multi_tier(&self) -> bool {
        !self.topology_nodes.is_empty()
    }

    pub fn topology_hop_limit(&self) -> usize {
        self.topology_nodes.len().max(1)
    }

    pub fn effective_node_name(&self) -> &str {
        self.node_name.as_deref().unwrap_or("cdn")
    }
}

#[derive(Debug, Clone)]
pub struct CDNNodeConfig {
    pub name: String,
    pub listen_host: String,
    pub listen_port: u16,
    pub cache_type: CacheType,
    pub cache_capacity: usize,
    pub upstream_cdn: Option<String>,
    pub pir_promotion_threshold: usize,
    pub pir_promotion_batch_size: usize,
    pub pir_sidecar_host: Option<String>,
    pub pir_sidecar_port: Option<u16>,
}

#[derive(Debug, Clone)]
pub struct CDNUpstreamConfig {
    pub name: String,
    pub host: String,
    pub port: u16,
}

#[derive(Debug, Clone)]
pub struct OriginServerConfig {
    pub origin_name: String,
    pub listen_host: String,
    pub listen_port: u16,
    pub num_items: usize,
    pub pir_catalog_size: Option<u64>,
    pub item_size: usize,
    pub pir_item_size: Option<usize>,
    pub request_on_miss: Option<RequestOnMissMode>,
    pub miss_batch_fraction: Option<f64>,
    pub origin_public_key_path: Option<String>,
    pub origin_private_key_path: Option<String>,
    pub batch_update_token: Option<String>,
    pub cdn_host: Option<String>,
    pub cdn_port: Option<u16>,
}

impl Default for OriginServerConfig {
    fn default() -> Self {
        Self {
            origin_name: "origin1".to_string(),
            listen_host: "127.0.0.1".to_string(),
            listen_port: 9001,
            num_items: 1000,
            pir_catalog_size: None,
            item_size: 1024,
            pir_item_size: None,
            request_on_miss: None,
            miss_batch_fraction: None,
            origin_public_key_path: None,
            origin_private_key_path: None,
            batch_update_token: None,
            cdn_host: None,
            cdn_port: None,
        }
    }
}

pub struct ConfigParser;

impl ConfigParser {
    pub fn load_cdn_config(path: &str) -> Result<CDNConfig, Box<dyn std::error::Error>> {
        Self::load_cdn_config_for_node(path, None)
    }

    pub fn load_cdn_config_for_node(
        path: &str,
        cdn_node_name: Option<&str>,
    ) -> Result<CDNConfig, Box<dyn std::error::Error>> {
        let sections = Self::parse_ini(path)?;
        let topology_nodes = Self::parse_cdn_nodes(&sections)?;
        let origins = Self::parse_origins(&sections)?;

        if origins.is_empty() {
            return Err("CDN config must define at least one [origin*] section".into());
        }

        if topology_nodes.is_empty() {
            if cdn_node_name.is_some() {
                return Err(
                    "CDN config does not define any [cdn_node.*] sections, so --cdn-node should not be used"
                        .into(),
                );
            }
            Self::load_legacy_cdn_config(&sections, origins)
        } else {
            Self::load_multi_tier_cdn_config(&sections, origins, topology_nodes, cdn_node_name)
        }
    }

    pub fn load_origin_config(
        path: &str,
    ) -> Result<OriginServerConfig, Box<dyn std::error::Error>> {
        let sections = Self::parse_ini(path)?;
        let mut cfg = OriginServerConfig::default();

        if let Some(origin_section) = sections.get("origin_server") {
            if let Some(name) = origin_section.get("origin_name") {
                cfg.origin_name = name.clone();
            }
            if let Some(host) = origin_section.get("listen_host") {
                cfg.listen_host = host.clone();
            }
            if let Some(port) = origin_section.get("listen_port") {
                cfg.listen_port = port.parse()?;
            }
            if let Some(items) = origin_section.get("num_items") {
                cfg.num_items = items.parse()?;
            }
            if let Some(catalog_size) = origin_section.get("pir_catalog_size") {
                cfg.pir_catalog_size = catalog_size.parse().ok();
            }
            if let Some(size) = origin_section.get("item_size") {
                cfg.item_size = size.parse()?;
            }
            if let Some(size) = origin_section.get("pir_item_size") {
                cfg.pir_item_size = size.parse().ok();
            }
            if let Some(mode_str) = origin_section.get("request_on_miss") {
                cfg.request_on_miss = RequestOnMissMode::from_str(mode_str);
                if cfg.request_on_miss.is_none() {
                    return Err(format!("unsupported request_on_miss mode '{}'", mode_str).into());
                }
            }
            if let Some(fraction_str) = origin_section.get("miss_batch_fraction") {
                cfg.miss_batch_fraction = fraction_str.parse().ok();
            }
            if let Some(path) = origin_section.get("origin_public_key_path") {
                cfg.origin_public_key_path = Some(path.clone());
            }
            if let Some(path) = origin_section.get("origin_private_key_path") {
                cfg.origin_private_key_path = Some(path.clone());
            }
            if let Some(token) = origin_section.get("batch_update_token") {
                cfg.batch_update_token = Some(token.clone());
            }
            if let Some(host) = origin_section.get("cdn_host") {
                cfg.cdn_host = Some(host.clone());
            }
            if let Some(port) = origin_section.get("cdn_port") {
                cfg.cdn_port = port.parse().ok();
            }
        }

        if cfg.request_on_miss.is_some() {
            let batch_fraction = cfg
                .miss_batch_fraction
                .ok_or("origin server config requires miss_batch_fraction for request_on_miss")?;
            let catalog_size = cfg
                .pir_catalog_size
                .ok_or("origin server config requires pir_catalog_size for request_on_miss")?;
            let batch_size = compute_batch_size(batch_fraction, catalog_size)?;
            if batch_size == 0 {
                return Err("origin server miss batch size must be greater than zero".into());
            }
            if cfg.origin_private_key_path.is_none() {
                return Err(
                    "origin server config requires origin_private_key_path for request_on_miss"
                        .into(),
                );
            }
            if cfg.batch_update_token.is_none() {
                return Err(
                    "origin server config requires batch_update_token for request_on_miss".into(),
                );
            }
            if cfg.cdn_host.is_none() || cfg.cdn_port.is_none() {
                return Err(
                    "origin server config requires cdn_host and cdn_port for request_on_miss"
                        .into(),
                );
            }
            let pir_item_size = cfg
                .pir_item_size
                .ok_or("origin server config requires pir_item_size for request_on_miss")?;
            if cfg.item_size != pir_item_size {
                return Err(format!(
                    "origin server item_size {} must match pir_item_size {} for request_on_miss",
                    cfg.item_size, pir_item_size
                )
                .into());
            }
        }

        Ok(cfg)
    }

    fn parse_ini(
        path: &str,
    ) -> Result<HashMap<String, HashMap<String, String>>, Box<dyn std::error::Error>> {
        let content = fs::read_to_string(path)?;
        let mut sections: HashMap<String, HashMap<String, String>> = HashMap::new();
        let mut current_section = String::new();

        for line in content.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }

            if line.starts_with('[') && line.ends_with(']') {
                current_section = line[1..line.len() - 1].trim().to_string();
                continue;
            }

            if let Some(pos) = line.find('=') {
                let key = line[..pos].trim().to_string();
                let value = Self::strip_inline_comment(line[pos + 1..].trim()).to_string();
                sections
                    .entry(current_section.clone())
                    .or_insert_with(HashMap::new)
                    .insert(key, value);
            }
        }

        Ok(sections)
    }

    fn strip_inline_comment(value: &str) -> &str {
        let bytes = value.as_bytes();
        for (idx, byte) in bytes.iter().enumerate() {
            if *byte == b'#' && (idx == 0 || bytes[idx - 1].is_ascii_whitespace()) {
                return value[..idx].trim_end();
            }
        }
        value
    }

    fn load_legacy_cdn_config(
        sections: &HashMap<String, HashMap<String, String>>,
        origins: Vec<OriginConfig>,
    ) -> Result<CDNConfig, Box<dyn std::error::Error>> {
        let mut cfg = CDNConfig {
            origins,
            ..CDNConfig::default()
        };

        if let Some(cdn_section) = sections.get("cdn") {
            if let Some(host) = cdn_section.get("listen_host") {
                cfg.listen_host = host.clone();
            }
            if let Some(port) = cdn_section.get("listen_port") {
                cfg.listen_port = port.parse()?;
            }
            if let Some(entries) = cdn_section.get("max_cache_entries") {
                cfg.max_cache_entries = entries.parse()?;
            }
            if let Some(ttl) = cdn_section.get("default_ttl_seconds") {
                cfg.default_ttl_seconds = ttl.parse()?;
            }
        }

        Ok(cfg)
    }

    fn load_multi_tier_cdn_config(
        sections: &HashMap<String, HashMap<String, String>>,
        mut origins: Vec<OriginConfig>,
        topology_nodes: Vec<CDNNodeConfig>,
        cdn_node_name: Option<&str>,
    ) -> Result<CDNConfig, Box<dyn std::error::Error>> {
        let requested_node = cdn_node_name
            .ok_or("CDN config defines [cdn_node.*] sections, so --cdn-node <name> is required")?;

        let mut cfg = CDNConfig {
            topology_nodes: topology_nodes.clone(),
            ..CDNConfig::default()
        };

        if let Some(cdn_section) = sections.get("cdn") {
            if let Some(ttl) = cdn_section.get("default_ttl_seconds") {
                cfg.default_ttl_seconds = ttl.parse()?;
            }
        }

        let active_node = topology_nodes
            .iter()
            .find(|node| node.name == requested_node)
            .ok_or_else(|| format!("Unknown CDN node '{}'", requested_node))?;

        let upstream_cdn = match active_node.upstream_cdn.as_deref() {
            Some(upstream_name) => {
                let upstream_node = topology_nodes
                    .iter()
                    .find(|node| node.name == upstream_name)
                    .ok_or_else(|| {
                        format!(
                            "CDN node '{}' references unknown upstream node '{}'",
                            active_node.name, upstream_name
                        )
                    })?;
                Some(CDNUpstreamConfig {
                    name: upstream_node.name.clone(),
                    host: upstream_node.listen_host.clone(),
                    port: upstream_node.listen_port,
                })
            }
            None => None,
        };

        for origin in &mut origins {
            if origin.pir_enabled {
                origin.cache_type = active_node.cache_type.clone();
                origin.cache_capacity = active_node.cache_capacity;
                if active_node.pir_sidecar_host.is_some() {
                    origin.pir_sidecar_host = active_node.pir_sidecar_host.clone();
                }
                if active_node.pir_sidecar_port.is_some() {
                    origin.pir_sidecar_port = active_node.pir_sidecar_port;
                }
            }
        }

        cfg.listen_host = active_node.listen_host.clone();
        cfg.listen_port = active_node.listen_port;
        cfg.max_cache_entries = active_node.cache_capacity;
        cfg.origins = origins;
        cfg.node_name = Some(active_node.name.clone());
        cfg.upstream_cdn = upstream_cdn;

        Ok(cfg)
    }

    fn parse_cdn_nodes(
        sections: &HashMap<String, HashMap<String, String>>,
    ) -> Result<Vec<CDNNodeConfig>, Box<dyn std::error::Error>> {
        let mut nodes = Vec::new();

        for (section_name, values) in sections {
            let Some(node_name) = section_name.strip_prefix("cdn_node.") else {
                continue;
            };
            if node_name.is_empty() {
                return Err("CDN node section name must be [cdn_node.<name>]".into());
            }
            let listen_host = values
                .get("listen_host")
                .cloned()
                .ok_or_else(|| format!("CDN node '{}' requires listen_host", node_name))?;
            let listen_port = values
                .get("listen_port")
                .ok_or_else(|| format!("CDN node '{}' requires listen_port", node_name))?
                .parse()?;
            let cache_type = values
                .get("cache_type")
                .and_then(|value| CacheType::from_str(value))
                .unwrap_or(CacheType::LRU);
            let cache_capacity = values
                .get("cache_capacity")
                .ok_or_else(|| format!("CDN node '{}' requires cache_capacity", node_name))?
                .parse()?;
            let upstream_cdn = values.get("upstream_cdn").cloned();
            let pir_promotion_threshold = values
                .get("pir_promotion_threshold")
                .and_then(|value| value.parse().ok())
                .unwrap_or(0);
            let pir_promotion_batch_size = values
                .get("pir_promotion_batch_size")
                .and_then(|value| value.parse().ok())
                .unwrap_or(0);
            let pir_sidecar_host = values.get("pir_sidecar_host").cloned();
            let pir_sidecar_port = values
                .get("pir_sidecar_port")
                .and_then(|value| value.parse().ok());

            nodes.push(CDNNodeConfig {
                name: node_name.to_string(),
                listen_host,
                listen_port,
                cache_type,
                cache_capacity,
                upstream_cdn,
                pir_promotion_threshold,
                pir_promotion_batch_size,
                pir_sidecar_host,
                pir_sidecar_port,
            });
        }

        nodes.sort_by(|a, b| a.name.cmp(&b.name));
        Self::validate_cdn_nodes(&nodes)?;
        Ok(nodes)
    }

    fn validate_cdn_nodes(nodes: &[CDNNodeConfig]) -> Result<(), Box<dyn std::error::Error>> {
        let mut node_map = HashMap::new();
        for node in nodes {
            if node_map.insert(node.name.clone(), node).is_some() {
                return Err(format!("Duplicate CDN node '{}'", node.name).into());
            }
            if node.upstream_cdn.as_deref() == Some(node.name.as_str()) {
                return Err(format!("CDN node '{}' cannot point to itself", node.name).into());
            }
        }

        for node in nodes {
            let mut visited = HashMap::new();
            let mut current = Some(node.name.as_str());
            while let Some(name) = current {
                if visited.insert(name, true).is_some() {
                    return Err(format!("CDN node '{}' participates in a cycle", node.name).into());
                }
                let current_node = node_map
                    .get(name)
                    .ok_or_else(|| format!("Unknown CDN node '{}'", name))?;
                current = match current_node.upstream_cdn.as_deref() {
                    Some(upstream) => {
                        if !node_map.contains_key(upstream) {
                            return Err(format!(
                                "CDN node '{}' references unknown upstream node '{}'",
                                current_node.name, upstream
                            )
                            .into());
                        }
                        Some(upstream)
                    }
                    None => None,
                };
            }
        }

        Ok(())
    }

    fn parse_origins(
        sections: &HashMap<String, HashMap<String, String>>,
    ) -> Result<Vec<OriginConfig>, Box<dyn std::error::Error>> {
        let mut origins = Vec::new();

        for (section_name, values) in sections {
            if !section_name.starts_with("origin") {
                continue;
            }

            // `mode` is the source of truth; all other PIR-related
            // flags are validated / derived against it.
            let mode = match values.get("mode") {
                Some(raw) => OriginMode::from_str(raw).ok_or_else(|| {
                    format!(
                        "origin '{}' has unsupported mode '{}'. Supported: plain, pir-full, pir-subset.",
                        section_name, raw
                    )
                })?,
                None => {
                    return Err(format!(
                        "origin '{}' requires a `mode` field. Supported: plain, pir-full, pir-subset.",
                        section_name
                    )
                    .into());
                }
            };

            let mut origin = OriginConfig {
                name: section_name.clone(),
                host: String::new(),
                port: 0,
                mode,
                cache_type: CacheType::default(),
                cache_capacity: 0,
                dp_epsilon: None,
                reset_frequency_estimator: true,
                pir_subset_rounds: 1,
                dp_domain_size: None,
                pir_enabled: mode.is_pir(),
                pir_catalog_size: None,
                pir_item_size: None,
                pir_sidecar_host: None,
                pir_sidecar_port: None,
                pir_modes: mode.pir_query_mode().map(|m| vec![m]),
                request_on_miss: None,
                miss_batch_fraction: None,
                origin_public_key_path: None,
                batch_update_token: None,
                pir_promotion_mode: PromotionMode::default(),
            };

            if let Some(host) = values.get("host") {
                origin.host = host.clone();
            }
            if let Some(port) = values.get("port") {
                origin.port = port.parse()?;
            }
            if let Some(cache_type_str) = values.get("cache_type") {
                origin.cache_type = CacheType::from_str(cache_type_str).ok_or_else(|| {
                    format!(
                        "origin '{}' has unsupported cache_type '{}'. Supported: LRU, LFU, DPLFU.",
                        section_name, cache_type_str
                    )
                })?;
            } else if origin.mode.is_pir() {
                origin.cache_type = CacheType::DPLFU;
            }
            if let Some(cache_capacity) = values.get("cache_capacity") {
                origin.cache_capacity = cache_capacity.parse()?;
            }

            if let Some(epsilon_str) = values.get("dp_epsilon") {
                origin.dp_epsilon = epsilon_str.parse().ok();
            }
            if let Some(reset_str) = values.get("reset_frequency_estimator") {
                origin.reset_frequency_estimator =
                    parse_bool(reset_str).ok_or_else(|| {
                        format!(
                            "origin '{}' has invalid reset_frequency_estimator '{}' (expected true or false)",
                            section_name, reset_str
                        )
                    })?;
            }
            if let Some(rounds_str) = values.get("pir_subset_rounds") {
                origin.pir_subset_rounds = rounds_str.parse().map_err(|_| {
                    format!(
                        "origin '{}' has invalid pir_subset_rounds '{}' (expected a positive integer)",
                        section_name, rounds_str
                    )
                })?;
            }
            if let Some(domain_str) = values.get("dp_domain_size") {
                origin.dp_domain_size = domain_str.parse().ok();
            }
            if let Some(catalog_size_str) = values.get("pir_catalog_size") {
                origin.pir_catalog_size = catalog_size_str.parse().ok();
            }
            if let Some(item_size_str) = values.get("pir_item_size") {
                origin.pir_item_size = item_size_str.parse().ok();
            }
            if let Some(host) = values.get("pir_sidecar_host") {
                origin.pir_sidecar_host = Some(host.clone());
            }
            if let Some(port_str) = values.get("pir_sidecar_port") {
                origin.pir_sidecar_port = port_str.parse().ok();
            }
            if let Some(mode_str) = values.get("request_on_miss") {
                origin.request_on_miss = RequestOnMissMode::from_str(mode_str);
                if origin.request_on_miss.is_none() {
                    return Err(format!(
                        "origin '{}' has unsupported request_on_miss mode '{}'",
                        section_name, mode_str
                    )
                    .into());
                }
            }
            if let Some(fraction_str) = values.get("miss_batch_fraction") {
                origin.miss_batch_fraction = fraction_str.parse().ok();
            }
            if let Some(path) = values.get("origin_public_key_path") {
                origin.origin_public_key_path = Some(path.clone());
            }
            if let Some(token) = values.get("batch_update_token") {
                origin.batch_update_token = Some(token.clone());
            }
            if let Some(promo_mode_str) = values.get("pir_promotion_mode") {
                match PromotionMode::from_str(promo_mode_str) {
                    Some(promo_mode) => origin.pir_promotion_mode = promo_mode,
                    None => {
                        return Err(format!(
                            "origin '{}' has unsupported pir_promotion_mode '{}'. \
                             Supported values: cascade-down, promote-to-edge.",
                            section_name, promo_mode_str
                        )
                        .into());
                    }
                }
            }

            // Mode-aware validation. Each run mode has a minimal set of
            // required fields; we fail loudly rather than silently
            // filling in defaults that could mask experimental mistakes.
            match origin.mode {
                OriginMode::Plain => {
                    if matches!(origin.cache_type, CacheType::DPLFU) {
                        return Err(format!(
                            "origin '{}' has mode=plain but cache_type=DPLFU; plain mode requires LRU or LFU",
                            section_name
                        )
                        .into());
                    }
                }
                OriginMode::PirFull | OriginMode::PirSubset => {
                    if origin.cache_type != CacheType::DPLFU {
                        return Err(format!(
                            "origin '{}' uses mode={} but cache_type={:?}; PIR modes require DPLFU",
                            section_name,
                            origin.mode.as_str(),
                            origin.cache_type
                        )
                        .into());
                    }
                    if origin.dp_epsilon.is_none() {
                        return Err(format!(
                            "origin '{}' uses mode={} but does not define dp_epsilon",
                            section_name,
                            origin.mode.as_str()
                        )
                        .into());
                    }
                    if origin.pir_catalog_size.is_none() {
                        return Err(format!(
                            "origin '{}' uses mode={} but does not define pir_catalog_size",
                            section_name,
                            origin.mode.as_str()
                        )
                        .into());
                    }
                    if origin.pir_item_size.is_none() {
                        return Err(format!(
                            "origin '{}' uses mode={} but does not define pir_item_size",
                            section_name,
                            origin.mode.as_str()
                        )
                        .into());
                    }
                    if origin.request_on_miss.is_none() {
                        return Err(format!(
                            "origin '{}' uses mode={} but does not define request_on_miss",
                            section_name,
                            origin.mode.as_str()
                        )
                        .into());
                    }
                }
            }

            if matches!(origin.mode, OriginMode::PirSubset) && origin.pir_subset_rounds < 1 {
                return Err(format!(
                    "origin '{}' uses mode=pir-subset but pir_subset_rounds={} (must be >= 1)",
                    section_name, origin.pir_subset_rounds
                )
                .into());
            }

            if origin.request_on_miss.is_some() {
                let catalog_size = origin.pir_catalog_size.ok_or_else(|| {
                    format!(
                        "origin '{}' requires pir_catalog_size for request_on_miss",
                        section_name
                    )
                })?;
                let batch_fraction = origin.miss_batch_fraction.ok_or_else(|| {
                    format!(
                        "origin '{}' requires miss_batch_fraction for request_on_miss",
                        section_name
                    )
                })?;
                let batch_size = compute_batch_size(batch_fraction, catalog_size)?;
                if origin.origin_public_key_path.is_none() {
                    return Err(format!(
                        "origin '{}' requires origin_public_key_path for request_on_miss",
                        section_name
                    )
                    .into());
                }
                if origin.batch_update_token.is_none() {
                    return Err(format!(
                        "origin '{}' requires batch_update_token for request_on_miss",
                        section_name
                    )
                    .into());
                }
                if origin.cache_capacity > 0 && batch_size > origin.cache_capacity {
                    return Err(format!(
                        "origin '{}' miss batch size {} exceeds cache_capacity {}",
                        section_name, batch_size, origin.cache_capacity
                    )
                    .into());
                }
            }

            origins.push(origin);
        }

        Ok(origins)
    }
}

#[cfg(test)]
mod tests {
    use super::{CacheType, ConfigParser, RequestOnMissMode};
    use std::fs;

    #[test]
    fn test_parse_pir_origin_config() {
        let tmp = "/tmp/cdn_config_pir_test.conf";
        fs::write(
            tmp,
            "[cdn]\nlisten_port=8080\n\n[origin1]\nhost=127.0.0.1\nport=50001\nmode=pir-full\ncache_type=DPLFU\ncache_capacity=350\ndp_epsilon=5.0\npir_catalog_size=3500\npir_item_size=24576\npir_sidecar_host=127.0.0.1\npir_sidecar_port=9091\nrequest_on_miss=encrypted_request\nmiss_batch_fraction=0.1\norigin_public_key_path=/tmp/origin.pub\nbatch_update_token=secret\n",
        )
        .unwrap();
        let config = ConfigParser::load_cdn_config(tmp).unwrap();
        let origin = &config.origins[0];
        assert_eq!(origin.mode, super::OriginMode::PirFull);
        assert!(origin.pir_enabled);
        assert_eq!(origin.pir_catalog_size, Some(3500));
        assert_eq!(origin.pir_sidecar_port, Some(9091));
        assert_eq!(origin.pir_modes.as_ref().map(|m| m.len()), Some(1));
        assert_eq!(
            origin.request_on_miss,
            Some(RequestOnMissMode::EncryptedRequest)
        );
        assert_eq!(origin.miss_batch_fraction, Some(0.1));
        assert!(origin.reset_frequency_estimator);
        let _ = fs::remove_file(tmp);
    }

    #[test]
    fn test_parse_pir_subset_origin_config() {
        let tmp = "/tmp/cdn_config_pir_subset_test.conf";
        fs::write(
            tmp,
            "[cdn]\nlisten_port=8080\n\n[origin1]\nhost=127.0.0.1\nport=50001\nmode=pir-subset\ncache_type=DPLFU\ncache_capacity=350\ndp_epsilon=5.0\npir_subset_rounds=4\npir_catalog_size=3500\npir_item_size=24576\npir_sidecar_host=127.0.0.1\npir_sidecar_port=9091\nrequest_on_miss=encrypted_request\nmiss_batch_fraction=0.1\norigin_public_key_path=/tmp/origin.pub\nbatch_update_token=secret\n",
        )
        .unwrap();
        let config = ConfigParser::load_cdn_config(tmp).unwrap();
        let origin = &config.origins[0];
        assert_eq!(origin.mode, super::OriginMode::PirSubset);
        assert_eq!(origin.pir_subset_rounds, 4);
        assert_eq!(
            origin.pir_modes.as_ref().and_then(|m| m.first()).cloned(),
            Some(super::PirMode::Subset)
        );
        assert!(origin.reset_frequency_estimator);
        let _ = fs::remove_file(tmp);
    }

    #[test]
    fn test_parse_reset_frequency_estimator_false() {
        let tmp = "/tmp/cdn_config_reset_frequency_false_test.conf";
        fs::write(
            tmp,
            "[cdn]\nlisten_port=8080\n\n[origin1]\nhost=127.0.0.1\nport=50001\nmode=pir-full\ncache_type=DPLFU\ncache_capacity=350\ndp_epsilon=5.0\nreset_frequency_estimator=false\npir_catalog_size=3500\npir_item_size=24576\nrequest_on_miss=encrypted_request\nmiss_batch_fraction=0.1\norigin_public_key_path=/tmp/origin.pub\nbatch_update_token=secret\n",
        )
        .unwrap();
        let config = ConfigParser::load_cdn_config(tmp).unwrap();
        assert!(!config.origins[0].reset_frequency_estimator);
        let _ = fs::remove_file(tmp);
    }

    #[test]
    fn test_parse_reset_frequency_estimator_rejects_invalid_value() {
        let tmp = "/tmp/cdn_config_reset_frequency_invalid_test.conf";
        fs::write(
            tmp,
            "[cdn]\nlisten_port=8080\n\n[origin1]\nhost=127.0.0.1\nport=50001\nmode=pir-full\ncache_type=DPLFU\ncache_capacity=350\ndp_epsilon=5.0\nreset_frequency_estimator=maybe\npir_catalog_size=3500\npir_item_size=24576\nrequest_on_miss=encrypted_request\nmiss_batch_fraction=0.1\norigin_public_key_path=/tmp/origin.pub\nbatch_update_token=secret\n",
        )
        .unwrap();
        let err = ConfigParser::load_cdn_config(tmp).unwrap_err();
        assert!(
            err.to_string()
                .contains("invalid reset_frequency_estimator"),
            "err: {}",
            err
        );
        let _ = fs::remove_file(tmp);
    }

    #[test]
    fn test_origin_missing_mode_is_rejected() {
        let tmp = "/tmp/cdn_config_missing_mode_test.conf";
        fs::write(
            tmp,
            "[cdn]\nlisten_port=8080\n\n[origin1]\nhost=127.0.0.1\nport=50001\ncache_type=LRU\ncache_capacity=8\n",
        )
        .unwrap();
        let err = ConfigParser::load_cdn_config(tmp).unwrap_err();
        assert!(err.to_string().contains("requires a `mode` field"));
        let _ = fs::remove_file(tmp);
    }

    #[test]
    fn test_parse_multi_tier_cdn_config_for_selected_node() {
        let tmp = "/tmp/cdn_config_multi_tier_test.conf";
        fs::write(
            tmp,
            "[cdn]\ndefault_ttl_seconds=77\n\n[cdn_node.edge]\nlisten_host=127.0.0.1\nlisten_port=51001\ncache_type=LFU\ncache_capacity=16\nupstream_cdn=regional\npir_promotion_threshold=9\npir_promotion_batch_size=4\n\n[cdn_node.regional]\nlisten_host=127.0.0.1\nlisten_port=51002\ncache_type=LRU\ncache_capacity=32\n\n[origin1]\nhost=127.0.0.1\nport=50001\nmode=plain\ncache_type=LRU\ncache_capacity=7\n",
        )
        .unwrap();
        let config = ConfigParser::load_cdn_config_for_node(tmp, Some("edge")).unwrap();
        assert!(config.is_multi_tier());
        assert_eq!(config.effective_node_name(), "edge");
        assert_eq!(config.listen_port, 51001);
        assert_eq!(config.max_cache_entries, 16);
        assert_eq!(config.default_ttl_seconds, 77);
        assert_eq!(config.origins[0].cache_type, CacheType::LRU);
        assert_eq!(config.origins[0].cache_capacity, 7);
        assert_eq!(
            config.upstream_cdn.as_ref().map(|node| node.name.as_str()),
            Some("regional")
        );
        assert_eq!(config.topology_hop_limit(), 2);
        assert_eq!(config.topology_nodes[0].pir_promotion_threshold, 9);
        assert_eq!(config.topology_nodes[0].pir_promotion_batch_size, 4);
        let _ = fs::remove_file(tmp);
    }

    #[test]
    fn test_multi_tier_only_overrides_pir_enabled_origins() {
        let tmp = "/tmp/cdn_config_multi_tier_pir_override_test.conf";
        fs::write(
            tmp,
            "[cdn]\ndefault_ttl_seconds=77\n\n[cdn_node.regional]\nlisten_host=127.0.0.1\nlisten_port=51002\ncache_type=DPLFU\ncache_capacity=16\npir_sidecar_host=127.0.0.1\npir_sidecar_port=9092\n\n[origin1]\nhost=127.0.0.1\nport=50001\nmode=pir-full\ncache_type=DPLFU\ncache_capacity=32\ndp_epsilon=5.0\npir_catalog_size=3504\npir_item_size=23040\nrequest_on_miss=encrypted_request\nmiss_batch_fraction=0.001\norigin_public_key_path=/tmp/origin.pub\nbatch_update_token=secret\n\n[origin2]\nhost=127.0.0.1\nport=50002\nmode=plain\ncache_type=LFU\ncache_capacity=8\n",
        )
        .unwrap();
        let config = ConfigParser::load_cdn_config_for_node(tmp, Some("regional")).unwrap();
        assert_eq!(config.origins.len(), 2);

        let pir_origin = config
            .origins
            .iter()
            .find(|origin| origin.name == "origin1")
            .unwrap();
        assert_eq!(pir_origin.cache_type, CacheType::DPLFU);
        assert_eq!(pir_origin.cache_capacity, 16);
        assert_eq!(pir_origin.pir_sidecar_port, Some(9092));

        let plain_origin = config
            .origins
            .iter()
            .find(|origin| origin.name == "origin2")
            .unwrap();
        assert_eq!(plain_origin.cache_type, CacheType::LFU);
        assert_eq!(plain_origin.cache_capacity, 8);
        assert_eq!(plain_origin.pir_sidecar_port, None);
        let _ = fs::remove_file(tmp);
    }

    #[test]
    fn test_multi_tier_requires_node_selection() {
        let tmp = "/tmp/cdn_config_multi_tier_requires_node.conf";
        fs::write(
            tmp,
            "[cdn_node.edge]\nlisten_host=127.0.0.1\nlisten_port=51001\ncache_capacity=16\n\n[origin1]\nhost=127.0.0.1\nport=50001\nmode=plain\ncache_type=LRU\ncache_capacity=8\n",
        )
        .unwrap();
        let err = ConfigParser::load_cdn_config(tmp).unwrap_err();
        assert!(err.to_string().contains("--cdn-node"));
        let _ = fs::remove_file(tmp);
    }

    #[test]
    fn test_multi_tier_rejects_unknown_upstream_and_cycles() {
        let missing_upstream = "/tmp/cdn_config_multi_tier_unknown_upstream.conf";
        fs::write(
            missing_upstream,
            "[cdn_node.edge]\nlisten_host=127.0.0.1\nlisten_port=51001\ncache_capacity=16\nupstream_cdn=regional\n\n[origin1]\nhost=127.0.0.1\nport=50001\nmode=plain\ncache_type=LRU\ncache_capacity=8\n",
        )
        .unwrap();
        let missing_err =
            ConfigParser::load_cdn_config_for_node(missing_upstream, Some("edge")).unwrap_err();
        assert!(missing_err.to_string().contains("unknown upstream node"));
        let _ = fs::remove_file(missing_upstream);

        let cycle = "/tmp/cdn_config_multi_tier_cycle.conf";
        fs::write(
            cycle,
            "[cdn_node.edge]\nlisten_host=127.0.0.1\nlisten_port=51001\ncache_capacity=16\nupstream_cdn=regional\n\n[cdn_node.regional]\nlisten_host=127.0.0.1\nlisten_port=51002\ncache_capacity=32\nupstream_cdn=edge\n\n[origin1]\nhost=127.0.0.1\nport=50001\nmode=plain\ncache_type=LRU\ncache_capacity=8\n",
        )
        .unwrap();
        let cycle_err = ConfigParser::load_cdn_config_for_node(cycle, Some("edge")).unwrap_err();
        assert!(cycle_err.to_string().contains("cycle"));
        let _ = fs::remove_file(cycle);
    }

    #[test]
    fn test_origin_server_requires_pir_catalog_size_for_encrypted_miss() {
        let tmp = "/tmp/origin_config_requires_catalog_test.conf";
        fs::write(
            tmp,
            "[origin_server]\norigin_name=origin1\nlisten_port=50001\nnum_items=3504\nitem_size=1024\npir_item_size=23040\nrequest_on_miss=encrypted_request\nmiss_batch_fraction=0.002\norigin_private_key_path=/tmp/origin.priv\nbatch_update_token=secret\ncdn_host=127.0.0.1\ncdn_port=50003\n",
        )
        .unwrap();
        let err = ConfigParser::load_origin_config(tmp).unwrap_err();
        assert!(err
            .to_string()
            .contains("origin server config requires pir_catalog_size for request_on_miss"));
        let _ = fs::remove_file(tmp);
    }

    #[test]
    fn test_origin_server_rejects_encrypted_miss_size_mismatch() {
        let tmp = "/tmp/origin_config_size_guard_test.conf";
        fs::write(
            tmp,
            "[origin_server]\norigin_name=origin1\nlisten_port=50001\nnum_items=3504\npir_catalog_size=3504\nitem_size=1024\npir_item_size=23040\nrequest_on_miss=encrypted_request\nmiss_batch_fraction=0.002\norigin_private_key_path=/tmp/origin.priv\nbatch_update_token=secret\ncdn_host=127.0.0.1\ncdn_port=50003\n",
        )
        .unwrap();
        let err = ConfigParser::load_origin_config(tmp).unwrap_err();
        assert!(err
            .to_string()
            .contains("item_size 1024 must match pir_item_size 23040"));
        let _ = fs::remove_file(tmp);
    }
}
