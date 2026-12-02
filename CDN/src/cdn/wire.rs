//! On-the-wire encodings shared between CDN nodes and between the
//! CDN and its own preload-database tool. Kept protocol-compatible
//! with the previous monolithic `main.rs`: no field order or length
//! prefix has changed here.
//!
//! Every batch type carries a `batch_id` for idempotent replays. The
//! dedup sets live on `OriginCache`, so the wire format does not
//! need any generation/sequence metadata beyond the id.

/// Hop-count header used for loop detection on both plaintext GETs
/// and encrypted-miss forwards across the CDN chain.
pub const CDN_HOP_COUNT_HEADER: &str = "X-Cdn-Hop-Count";

/// Magic prefix for the `--preload-db` dump format. Bumping this
/// invalidates any previously generated dump.
pub const PRELOAD_DB_MAGIC: &[u8; 8] = b"CDNPDB01";

/// A batch of items promoted from a child tier's hot set into its
/// parent (cascade-down) or directly to the edge (promote-to-edge).
/// Encoded by [`encode_cdn_promotion_batch`].
#[derive(Clone, Debug)]
pub struct CdnPromotionBatch {
    pub batch_id: u64,
    pub origin_name: String,
    pub source_node: String,
    pub target_node: String,
    pub items: Vec<(String, Vec<u8>)>,
}

/// A wave of items being pushed *up* the tier hierarchy in
/// promote-to-edge mode. When a downstream tier has to evict to
/// absorb a promotion, the evictees become the payload of a
/// `CdnEvictionBatch` destined for the immediate upstream. The
/// receiver inserts, evicts if full, and recurses until someone at
/// the top of the hierarchy drops the residue.
#[derive(Clone, Debug)]
pub struct CdnEvictionBatch {
    pub batch_id: u64,
    pub origin_name: String,
    pub source_node: String,
    pub target_node: String,
    pub hop_count: u32,
    pub items: Vec<(String, Vec<u8>)>,
}

pub fn push_u16(buf: &mut Vec<u8>, value: u16) {
    buf.extend_from_slice(&value.to_be_bytes());
}

pub fn push_u32(buf: &mut Vec<u8>, value: u32) {
    buf.extend_from_slice(&value.to_be_bytes());
}

pub fn push_u64(buf: &mut Vec<u8>, value: u64) {
    buf.extend_from_slice(&value.to_be_bytes());
}

pub fn push_string(buf: &mut Vec<u8>, value: &str) {
    push_u32(buf, value.len() as u32);
    buf.extend_from_slice(value.as_bytes());
}

pub fn read_u16(cursor: &mut usize, bytes: &[u8]) -> Result<u16, String> {
    if *cursor + 2 > bytes.len() {
        return Err("unexpected EOF while reading u16".to_string());
    }
    let value = u16::from_be_bytes(bytes[*cursor..*cursor + 2].try_into().unwrap());
    *cursor += 2;
    Ok(value)
}

pub fn read_u32(cursor: &mut usize, bytes: &[u8]) -> Result<u32, String> {
    if *cursor + 4 > bytes.len() {
        return Err("unexpected EOF while reading u32".to_string());
    }
    let value = u32::from_be_bytes(bytes[*cursor..*cursor + 4].try_into().unwrap());
    *cursor += 4;
    Ok(value)
}

pub fn read_u64(cursor: &mut usize, bytes: &[u8]) -> Result<u64, String> {
    if *cursor + 8 > bytes.len() {
        return Err("unexpected EOF while reading u64".to_string());
    }
    let value = u64::from_be_bytes(bytes[*cursor..*cursor + 8].try_into().unwrap());
    *cursor += 8;
    Ok(value)
}

pub fn read_bytes(cursor: &mut usize, bytes: &[u8], len: usize) -> Result<Vec<u8>, String> {
    if *cursor + len > bytes.len() {
        return Err("unexpected EOF while reading byte slice".to_string());
    }
    let out = bytes[*cursor..*cursor + len].to_vec();
    *cursor += len;
    Ok(out)
}

pub fn read_string(cursor: &mut usize, bytes: &[u8]) -> Result<String, String> {
    let len = read_u32(cursor, bytes)? as usize;
    let raw = read_bytes(cursor, bytes, len)?;
    String::from_utf8(raw).map_err(|err| format!("invalid UTF-8 string: {}", err))
}

pub fn encode_cdn_promotion_batch(batch: &CdnPromotionBatch) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    push_u64(&mut out, batch.batch_id);
    push_string(&mut out, &batch.origin_name);
    push_string(&mut out, &batch.source_node);
    push_string(&mut out, &batch.target_node);
    push_u32(&mut out, batch.items.len() as u32);
    for (item_key, item_bytes) in &batch.items {
        push_string(&mut out, item_key);
        push_u32(&mut out, item_bytes.len() as u32);
        out.extend_from_slice(item_bytes);
    }
    Ok(out)
}

pub fn decode_cdn_promotion_batch(bytes: &[u8]) -> Result<CdnPromotionBatch, String> {
    let mut cursor = 0;
    let batch_id = read_u64(&mut cursor, bytes)?;
    let origin_name = read_string(&mut cursor, bytes)?;
    let source_node = read_string(&mut cursor, bytes)?;
    let target_node = read_string(&mut cursor, bytes)?;
    let item_count = read_u32(&mut cursor, bytes)? as usize;
    let mut items = Vec::with_capacity(item_count);
    for _ in 0..item_count {
        let item_key = read_string(&mut cursor, bytes)?;
        let item_len = read_u32(&mut cursor, bytes)? as usize;
        let item_bytes = read_bytes(&mut cursor, bytes, item_len)?;
        items.push((item_key, item_bytes));
    }
    if cursor != bytes.len() {
        return Err("trailing bytes in CDN promotion batch".to_string());
    }
    Ok(CdnPromotionBatch {
        batch_id,
        origin_name,
        source_node,
        target_node,
        items,
    })
}

pub fn encode_cdn_eviction_batch(batch: &CdnEvictionBatch) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    push_u64(&mut out, batch.batch_id);
    push_string(&mut out, &batch.origin_name);
    push_string(&mut out, &batch.source_node);
    push_string(&mut out, &batch.target_node);
    push_u32(&mut out, batch.hop_count);
    push_u32(&mut out, batch.items.len() as u32);
    for (item_key, item_bytes) in &batch.items {
        push_string(&mut out, item_key);
        push_u32(&mut out, item_bytes.len() as u32);
        out.extend_from_slice(item_bytes);
    }
    Ok(out)
}

pub fn decode_cdn_eviction_batch(bytes: &[u8]) -> Result<CdnEvictionBatch, String> {
    let mut cursor = 0;
    let batch_id = read_u64(&mut cursor, bytes)?;
    let origin_name = read_string(&mut cursor, bytes)?;
    let source_node = read_string(&mut cursor, bytes)?;
    let target_node = read_string(&mut cursor, bytes)?;
    let hop_count = read_u32(&mut cursor, bytes)?;
    let item_count = read_u32(&mut cursor, bytes)? as usize;
    let mut items = Vec::with_capacity(item_count);
    for _ in 0..item_count {
        let item_key = read_string(&mut cursor, bytes)?;
        let item_len = read_u32(&mut cursor, bytes)? as usize;
        let item_bytes = read_bytes(&mut cursor, bytes, item_len)?;
        items.push((item_key, item_bytes));
    }
    if cursor != bytes.len() {
        return Err("trailing bytes in CDN eviction batch".to_string());
    }
    Ok(CdnEvictionBatch {
        batch_id,
        origin_name,
        source_node,
        target_node,
        hop_count,
        items,
    })
}

pub fn encode_preload_db(
    origin_name: &str,
    entries: &[(String, Vec<u8>)],
) -> Result<Vec<u8>, String> {
    if origin_name.len() > u16::MAX as usize {
        return Err("origin name too long for preload database".to_string());
    }
    let mut out = Vec::new();
    out.extend_from_slice(PRELOAD_DB_MAGIC);
    push_u16(&mut out, origin_name.len() as u16);
    out.extend_from_slice(origin_name.as_bytes());
    push_u64(&mut out, entries.len() as u64);
    for (key, value) in entries {
        if key.len() > u32::MAX as usize {
            return Err(format!(
                "cache key '{}' is too long for preload database",
                key
            ));
        }
        if value.len() > u32::MAX as usize {
            return Err(format!(
                "cache value for key '{}' is too large for preload database",
                key
            ));
        }
        push_u32(&mut out, key.len() as u32);
        out.extend_from_slice(key.as_bytes());
        push_u32(&mut out, value.len() as u32);
        out.extend_from_slice(value);
    }
    Ok(out)
}

pub fn decode_preload_db(bytes: &[u8]) -> Result<(String, Vec<(String, Vec<u8>)>), String> {
    if bytes.len() < PRELOAD_DB_MAGIC.len() || &bytes[..PRELOAD_DB_MAGIC.len()] != PRELOAD_DB_MAGIC
    {
        return Err("invalid preload database magic".to_string());
    }
    let mut cursor = PRELOAD_DB_MAGIC.len();
    let origin_len = read_u16(&mut cursor, bytes)? as usize;
    let origin_name = String::from_utf8(read_bytes(&mut cursor, bytes, origin_len)?)
        .map_err(|err| format!("invalid UTF-8 origin name in preload database: {}", err))?;
    let entry_count = read_u64(&mut cursor, bytes)? as usize;
    let mut entries = Vec::with_capacity(entry_count);
    for _ in 0..entry_count {
        let key_len = read_u32(&mut cursor, bytes)? as usize;
        let key = String::from_utf8(read_bytes(&mut cursor, bytes, key_len)?)
            .map_err(|err| format!("invalid UTF-8 cache key in preload database: {}", err))?;
        let value_len = read_u32(&mut cursor, bytes)? as usize;
        let value = read_bytes(&mut cursor, bytes, value_len)?;
        entries.push((key, value));
    }
    if cursor != bytes.len() {
        return Err("trailing bytes found after preload database entries".to_string());
    }
    Ok((origin_name, entries))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn promotion_batch_roundtrip() {
        let batch = CdnPromotionBatch {
            batch_id: 42,
            origin_name: "origin1".to_string(),
            source_node: "edge".to_string(),
            target_node: "regional".to_string(),
            items: vec![
                ("a".to_string(), vec![1, 2, 3]),
                ("b".to_string(), vec![4, 5]),
            ],
        };
        let bytes = encode_cdn_promotion_batch(&batch).unwrap();
        let decoded = decode_cdn_promotion_batch(&bytes).unwrap();
        assert_eq!(decoded.batch_id, batch.batch_id);
        assert_eq!(decoded.items, batch.items);
    }

    #[test]
    fn eviction_batch_roundtrip() {
        let batch = CdnEvictionBatch {
            batch_id: 99,
            origin_name: "origin1".to_string(),
            source_node: "edge".to_string(),
            target_node: "regional".to_string(),
            hop_count: 3,
            items: vec![("z".to_string(), vec![9, 8, 7])],
        };
        let bytes = encode_cdn_eviction_batch(&batch).unwrap();
        let decoded = decode_cdn_eviction_batch(&bytes).unwrap();
        assert_eq!(decoded.batch_id, batch.batch_id);
        assert_eq!(decoded.hop_count, batch.hop_count);
        assert_eq!(decoded.items, batch.items);
    }

    #[test]
    fn preload_db_roundtrip() {
        let entries = vec![
            ("/o1/item/1".to_string(), vec![1, 2, 3]),
            ("/o1/item/2".to_string(), vec![4, 5, 6]),
        ];
        let bytes = encode_preload_db("o1", &entries).unwrap();
        let (origin, decoded) = decode_preload_db(&bytes).unwrap();
        assert_eq!(origin, "o1");
        assert_eq!(decoded, entries);
    }

    // ---- error-path tests ----
    //
    // These exercise the decoder's defensive framing checks. Real
    // traffic can be corrupted or truncated by a buggy peer, and
    // every decoded field feeds into cache-mutating state (promotion
    // batches modify the cache, eviction batches spill items
    // upward, preload-db bootstraps the entire origin). We do not
    // want garbage to quietly become cache entries.

    #[test]
    fn promotion_batch_rejects_trailing_bytes() {
        let batch = CdnPromotionBatch {
            batch_id: 1,
            origin_name: "o".to_string(),
            source_node: "s".to_string(),
            target_node: "t".to_string(),
            items: vec![("k".to_string(), vec![1, 2])],
        };
        let mut bytes = encode_cdn_promotion_batch(&batch).unwrap();
        bytes.extend_from_slice(&[0xffu8, 0xffu8]);
        let err = decode_cdn_promotion_batch(&bytes).unwrap_err();
        assert!(err.contains("trailing bytes"), "err: {}", err);
    }

    #[test]
    fn promotion_batch_rejects_truncation() {
        let batch = CdnPromotionBatch {
            batch_id: 1,
            origin_name: "o".to_string(),
            source_node: "s".to_string(),
            target_node: "t".to_string(),
            items: vec![("k".to_string(), vec![1, 2, 3, 4])],
        };
        let bytes = encode_cdn_promotion_batch(&batch).unwrap();
        // Truncate halfway through the payload.
        let truncated = &bytes[..bytes.len() - 3];
        assert!(decode_cdn_promotion_batch(truncated).is_err());
    }

    #[test]
    fn eviction_batch_rejects_trailing_bytes() {
        let batch = CdnEvictionBatch {
            batch_id: 5,
            origin_name: "o".to_string(),
            source_node: "s".to_string(),
            target_node: "t".to_string(),
            hop_count: 1,
            items: vec![("z".to_string(), vec![7])],
        };
        let mut bytes = encode_cdn_eviction_batch(&batch).unwrap();
        bytes.push(0x00);
        assert!(decode_cdn_eviction_batch(&bytes).is_err());
    }

    #[test]
    fn preload_db_rejects_bad_magic() {
        let mut bytes = encode_preload_db("o", &[("k".to_string(), vec![1])]).unwrap();
        bytes[0] = b'X'; // corrupt magic
        let err = decode_preload_db(&bytes).unwrap_err();
        assert!(err.contains("magic"), "err: {}", err);
    }

    #[test]
    fn preload_db_rejects_truncation_in_entry_body() {
        let bytes = encode_preload_db("o", &[("k".to_string(), vec![1, 2, 3, 4])]).unwrap();
        let truncated = &bytes[..bytes.len() - 2];
        assert!(decode_preload_db(truncated).is_err());
    }

    #[test]
    fn preload_db_handles_empty_entry_list() {
        let bytes = encode_preload_db("o", &[]).unwrap();
        let (origin, entries) = decode_preload_db(&bytes).unwrap();
        assert_eq!(origin, "o");
        assert!(entries.is_empty());
    }

    #[test]
    fn promotion_batch_preserves_item_order() {
        // The server's idempotency + rank tie-breaking rely on the
        // wire format not re-ordering items. Hard-wire the invariant.
        let batch = CdnPromotionBatch {
            batch_id: 7,
            origin_name: "o".to_string(),
            source_node: "edge".to_string(),
            target_node: "regional".to_string(),
            items: vec![
                ("z".to_string(), vec![1]),
                ("a".to_string(), vec![2]),
                ("m".to_string(), vec![3]),
            ],
        };
        let bytes = encode_cdn_promotion_batch(&batch).unwrap();
        let decoded = decode_cdn_promotion_batch(&bytes).unwrap();
        assert_eq!(
            decoded
                .items
                .iter()
                .map(|(k, _)| k.as_str())
                .collect::<Vec<_>>(),
            vec!["z", "a", "m"]
        );
    }

    #[test]
    fn eviction_batch_preserves_hop_count_across_roundtrip() {
        // Hop count drives the spill-up cascade's termination. A
        // silent reset to 0 here would create an infinite loop
        // in fan-in topologies, so lock it in.
        let batch = CdnEvictionBatch {
            batch_id: 1,
            origin_name: "o".to_string(),
            source_node: "s".to_string(),
            target_node: "t".to_string(),
            hop_count: 7,
            items: vec![],
        };
        let bytes = encode_cdn_eviction_batch(&batch).unwrap();
        let decoded = decode_cdn_eviction_batch(&bytes).unwrap();
        assert_eq!(decoded.hop_count, 7);
    }
}
