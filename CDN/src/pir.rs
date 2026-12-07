use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::cdn::index_mapper::extract_item_key;
use crate::config::OriginConfig;
use crate::encrypted_request::compute_batch_size;

const MSG_PING: u8 = 10;
const MSG_SETUP: u8 = 11;
const MSG_FULL_QUERY: u8 = 12;
const MSG_SUBSET_QUERY: u8 = 13;
const MSG_UPDATE_ENTRY: u8 = 14;
const MSG_CLEAR_ENTRY: u8 = 15;
const MSG_LOAD_SNAPSHOT: u8 = 16;
const MSG_APPLY_DELTA: u8 = 17;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PirMode {
    Full,
    Subset,
}

impl PirMode {
    pub fn from_str(s: &str) -> Option<Self> {
        match s.trim().to_lowercase().as_str() {
            "full" => Some(Self::Full),
            "subset" => Some(Self::Subset),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Subset => "subset",
        }
    }

    pub fn as_sidecar_mode(&self) -> u8 {
        match self {
            Self::Full => 0,
            Self::Subset => 1,
        }
    }
}

#[derive(Clone, Debug)]
pub struct PirMeta {
    pub node_name: String,
    pub metadata_version: u64,
    pub catalog_size: u64,
    pub item_size: usize,
    pub supported_modes: Vec<PirMode>,
    /// OUE epsilon configured on the CDN for report debiasing.
    /// Clients should use this when perturbing DP reports.
    pub dp_epsilon: f64,
    /// OUE rounds configured for subset mode (1 for full). Exposed so
    /// clients can calibrate their perturbation.
    pub subset_rounds: i32,
    pub item_to_pir_index: BTreeMap<String, u64>,
    pub request_on_miss: Option<String>,
    pub origin_public_key: Option<String>,
    pub miss_batch_size: Option<usize>,
}

impl PirMeta {
    pub fn to_json(&self) -> String {
        let modes = self
            .supported_modes
            .iter()
            .map(|mode| format!("\"{}\"", mode.as_str()))
            .collect::<Vec<_>>()
            .join(",");
        let item_map = self
            .item_to_pir_index
            .iter()
            .map(|(item_id, pir_index)| format!("\"{}\":{}", escape_json(item_id), pir_index))
            .collect::<Vec<_>>()
            .join(",");
        let request_on_miss = self
            .request_on_miss
            .as_ref()
            .map(|value| format!("\"{}\"", escape_json(value)))
            .unwrap_or_else(|| "null".to_string());
        let origin_public_key = self
            .origin_public_key
            .as_ref()
            .map(|value| format!("\"{}\"", escape_json(value)))
            .unwrap_or_else(|| "null".to_string());
        let miss_batch_size = self
            .miss_batch_size
            .map(|value| value.to_string())
            .unwrap_or_else(|| "null".to_string());
        // `dp_protocol` is kept in the wire format (hard-coded "OUE")
        // for backward compatibility with the C++ PIR client; the
        // Rust server no longer reads it back.
        format!(
            "{{\"node_name\":\"{}\",\"metadata_version\":{},\"catalog_size\":{},\"item_size\":{},\"supported_modes\":[{}],\"dp_protocol\":\"OUE\",\"dp_epsilon\":{},\"subset_rounds\":{},\"item_to_pir_index\":{{{}}},\"request_on_miss\":{},\"origin_public_key\":{},\"miss_batch_size\":{}}}",
            escape_json(&self.node_name),
            self.metadata_version,
            self.catalog_size,
            self.item_size,
            modes,
            self.dp_epsilon,
            self.subset_rounds,
            item_map,
            request_on_miss,
            origin_public_key,
            miss_batch_size
        )
    }
}

#[derive(Clone, Debug)]
pub struct PirSession {
    pub session_id: u64,
    pub origin: String,
    pub mode: PirMode,
}

#[derive(Clone, Debug)]
pub struct SidecarHello {
    pub boot_id: u64,
    pub catalog_size: u64,
    pub item_size: usize,
}

pub trait PirBackend: Send + Sync {
    fn describe(&self) -> Result<SidecarHello, String>;
    fn load_snapshot(&self, entries: &[(u64, Vec<u8>)]) -> Result<(), String>;
    fn setup(
        &self,
        session: &PirSession,
        galois_blob: &[u8],
        gsw_blob: &[u8],
    ) -> Result<(), String>;
    fn query_full(&self, session_id: u64, query_blob: &[u8]) -> Result<Vec<u8>, String>;
    fn query_subset(
        &self,
        session_id: u64,
        subset_indices: &[u64],
        query_blob: &[u8],
    ) -> Result<Vec<u8>, String>;
    fn update_entry(&self, logical_index: u64, value: &[u8]) -> Result<(), String>;
    fn clear_entry(&self, logical_index: u64) -> Result<(), String>;
    fn apply_delta(
        &self,
        cleared_slots: &[u64],
        updated_entries: &[(u64, Vec<u8>)],
    ) -> Result<(), String> {
        for logical_index in cleared_slots {
            self.clear_entry(*logical_index)?;
        }
        for (logical_index, value) in updated_entries {
            self.update_entry(*logical_index, value)?;
        }
        Ok(())
    }
}

#[derive(Default)]
struct SidecarConnectionState {
    stream: Option<TcpStream>,
}

pub struct OnionPirSidecarBackend {
    host: String,
    port: u16,
    state: Mutex<SidecarConnectionState>,
}

impl OnionPirSidecarBackend {
    pub fn new(host: String, port: u16) -> Self {
        Self {
            host,
            port,
            state: Mutex::new(SidecarConnectionState::default()),
        }
    }

    fn connect(&self) -> Result<TcpStream, String> {
        let stream = TcpStream::connect(format!("{}:{}", self.host, self.port)).map_err(|err| {
            format!(
                "failed to connect to PIR sidecar {}:{}: {}",
                self.host, self.port, err
            )
        })?;
        let _ = stream.set_nodelay(true);
        Ok(stream)
    }

    fn ensure_connected<'a>(
        &'a self,
        state: &'a mut SidecarConnectionState,
    ) -> Result<&'a mut TcpStream, String> {
        if state.stream.is_none() {
            state.stream = Some(self.connect()?);
        }
        state
            .stream
            .as_mut()
            .ok_or_else(|| "PIR sidecar connection unexpectedly missing".to_string())
    }

    fn invoke<T, F>(&self, mut op: F) -> Result<T, String>
    where
        F: FnMut(&mut TcpStream) -> Result<T, String>,
    {
        let mut state = self.state.lock().unwrap();
        match op(self.ensure_connected(&mut state)?) {
            Ok(result) => Ok(result),
            Err(first_err) => {
                state.stream = None;
                let stream = self.ensure_connected(&mut state)?;
                op(stream).map_err(|retry_err| {
                    state.stream = None;
                    format!(
                        "PIR sidecar operation failed after reconnect: first_error={}, retry_error={}",
                        first_err, retry_err
                    )
                })
            }
        }
    }
}

impl PirBackend for OnionPirSidecarBackend {
    fn describe(&self) -> Result<SidecarHello, String> {
        self.invoke(|stream| {
            send_u8(stream, MSG_PING)?;
            recv_ok(stream)?;
            let boot_id = recv_u64(stream)?;
            let catalog_size = recv_u64(stream)?;
            let item_size = recv_u64(stream)? as usize;
            Ok(SidecarHello {
                boot_id,
                catalog_size,
                item_size,
            })
        })
    }

    fn load_snapshot(&self, entries: &[(u64, Vec<u8>)]) -> Result<(), String> {
        self.invoke(|stream| {
            send_u8(stream, MSG_LOAD_SNAPSHOT)?;
            send_u64(stream, entries.len() as u64)?;
            for (logical_index, value) in entries {
                send_u64(stream, *logical_index)?;
                send_bytes(stream, value)?;
            }
            recv_ok(stream)
        })
    }

    fn setup(
        &self,
        session: &PirSession,
        galois_blob: &[u8],
        gsw_blob: &[u8],
    ) -> Result<(), String> {
        self.invoke(|stream| {
            send_u8(stream, MSG_SETUP)?;
            send_u8(stream, session.mode.as_sidecar_mode())?;
            send_u64(stream, session.session_id)?;
            send_bytes(stream, galois_blob)?;
            send_bytes(stream, gsw_blob)?;
            recv_ok(stream)
        })
    }

    fn query_full(&self, session_id: u64, query_blob: &[u8]) -> Result<Vec<u8>, String> {
        self.invoke(|stream| {
            send_u8(stream, MSG_FULL_QUERY)?;
            send_u64(stream, session_id)?;
            send_bytes(stream, query_blob)?;
            recv_ok(stream)?;
            recv_bytes(stream)
        })
    }

    fn query_subset(
        &self,
        session_id: u64,
        subset_indices: &[u64],
        query_blob: &[u8],
    ) -> Result<Vec<u8>, String> {
        self.invoke(|stream| {
            send_u8(stream, MSG_SUBSET_QUERY)?;
            send_u64(stream, session_id)?;
            send_u64(stream, subset_indices.len() as u64)?;
            for idx in subset_indices {
                send_u64(stream, *idx)?;
            }
            send_bytes(stream, query_blob)?;
            recv_ok(stream)?;
            recv_bytes(stream)
        })
    }

    fn update_entry(&self, logical_index: u64, value: &[u8]) -> Result<(), String> {
        self.invoke(|stream| {
            send_u8(stream, MSG_UPDATE_ENTRY)?;
            send_u64(stream, logical_index)?;
            send_bytes(stream, value)?;
            recv_ok(stream)
        })
    }

    fn clear_entry(&self, logical_index: u64) -> Result<(), String> {
        self.invoke(|stream| {
            send_u8(stream, MSG_CLEAR_ENTRY)?;
            send_u64(stream, logical_index)?;
            recv_ok(stream)
        })
    }

    fn apply_delta(
        &self,
        cleared_slots: &[u64],
        updated_entries: &[(u64, Vec<u8>)],
    ) -> Result<(), String> {
        self.invoke(|stream| {
            send_u8(stream, MSG_APPLY_DELTA)?;
            send_u64(stream, cleared_slots.len() as u64)?;
            for logical_index in cleared_slots {
                send_u64(stream, *logical_index)?;
            }
            send_u64(stream, updated_entries.len() as u64)?;
            for (logical_index, value) in updated_entries {
                send_u64(stream, *logical_index)?;
                send_bytes(stream, value)?;
            }
            recv_ok(stream)
        })
    }
}

#[derive(Debug)]
struct PirSlotAssignments {
    item_to_slot: HashMap<String, u64>,
    slot_to_item: Vec<Option<String>>,
    item_payloads: HashMap<String, Vec<u8>>,
    free_slots: BTreeSet<u64>,
}

impl PirSlotAssignments {
    fn new(catalog_size: u64) -> Self {
        Self {
            item_to_slot: HashMap::new(),
            slot_to_item: vec![None; catalog_size as usize],
            item_payloads: HashMap::new(),
            free_slots: (0..catalog_size).collect(),
        }
    }

    fn release_item(&mut self, item_id: &str) -> Option<u64> {
        let slot = self.item_to_slot.remove(item_id)?;
        self.item_payloads.remove(item_id);
        if let Some(slot_entry) = self.slot_to_item.get_mut(slot as usize) {
            *slot_entry = None;
        }
        self.free_slots.insert(slot);
        Some(slot)
    }

    fn allocate_slot(&mut self, item_id: &str) -> Result<u64, String> {
        if let Some(slot) = self.item_to_slot.get(item_id) {
            return Ok(*slot);
        }
        let slot = *self
            .free_slots
            .iter()
            .next()
            .ok_or_else(|| "no free PIR slots available".to_string())?;
        self.free_slots.remove(&slot);
        self.item_to_slot.insert(item_id.to_string(), slot);
        self.slot_to_item[slot as usize] = Some(item_id.to_string());
        Ok(slot)
    }

    fn snapshot_entries(&self) -> Vec<(u64, Vec<u8>)> {
        let mut entries = self
            .item_to_slot
            .iter()
            .filter_map(|(item_id, slot)| {
                self.item_payloads
                    .get(item_id)
                    .map(|payload| (*slot, payload.clone()))
            })
            .collect::<Vec<_>>();
        entries.sort_by_key(|(slot, _)| *slot);
        entries
    }
}

pub struct PirOriginState {
    origin: String,
    backend: Arc<dyn PirBackend>,
    catalog_size: u64,
    item_size: usize,
    supported_modes: Vec<PirMode>,
    dp_epsilon: f64,
    subset_rounds: i32,
    request_on_miss: Option<String>,
    origin_public_key: Option<String>,
    miss_batch_size: Option<usize>,
    assignments: Mutex<PirSlotAssignments>,
    sessions: Mutex<HashMap<u64, PirSession>>,
    next_session_id: AtomicU64,
    last_boot_id: Mutex<Option<u64>>,
}

impl PirOriginState {
    pub fn new(origin: &OriginConfig, effective_cache_capacity: usize) -> Result<Self, String> {
        let backend = Arc::new(OnionPirSidecarBackend::new(
            origin
                .pir_sidecar_host
                .clone()
                .unwrap_or_else(|| "127.0.0.1".to_string()),
            origin.pir_sidecar_port.unwrap_or(9091),
        )) as Arc<dyn PirBackend>;
        Self::new_with_backend(origin, effective_cache_capacity, backend)
    }

    fn new_with_backend(
        origin: &OriginConfig,
        effective_cache_capacity: usize,
        backend: Arc<dyn PirBackend>,
    ) -> Result<Self, String> {
        let hello = backend.describe()?;
        let expected_catalog_size = effective_cache_capacity as u64;
        if hello.catalog_size < expected_catalog_size {
            return Err(format!(
                "origin '{}' PIR catalog size mismatch: effective cache capacity {} exceeds sidecar catalog size {}",
                origin.name, expected_catalog_size, hello.catalog_size
            ));
        }
        if let Some(configured_item_size) = origin.pir_item_size {
            if configured_item_size != hello.item_size {
                return Err(format!(
                    "origin '{}' PIR item size mismatch: config={}, sidecar={}",
                    origin.name, configured_item_size, hello.item_size
                ));
            }
        }
        if effective_cache_capacity as u64 > hello.catalog_size {
            return Err(format!(
                "origin '{}' effective cache capacity {} exceeds PIR catalog size {}",
                origin.name, effective_cache_capacity, hello.catalog_size
            ));
        }

        Ok(Self {
            origin: origin.name.clone(),
            backend,
            catalog_size: hello.catalog_size,
            item_size: hello.item_size,
            supported_modes: origin
                .pir_modes
                .clone()
                .unwrap_or_else(|| vec![PirMode::Full, PirMode::Subset]),
            dp_epsilon: origin.dp_epsilon.unwrap_or(1.0),
            subset_rounds: origin.pir_subset_rounds,
            request_on_miss: origin
                .request_on_miss
                .as_ref()
                .map(|mode| mode.as_str().to_string()),
            origin_public_key: origin
                .origin_public_key_path
                .as_ref()
                .map(|path| fs::read_to_string(path).map(|contents| contents.trim().to_string()))
                .transpose()
                .map_err(|err| format!("failed to read origin public key file: {}", err))?,
            miss_batch_size: match origin.request_on_miss {
                Some(_) => Some(compute_batch_size(
                    origin.miss_batch_fraction.ok_or_else(|| {
                        format!("origin '{}' missing miss_batch_fraction", origin.name)
                    })?,
                    hello.catalog_size,
                )?),
                None => None,
            },
            assignments: Mutex::new(PirSlotAssignments::new(hello.catalog_size)),
            sessions: Mutex::new(HashMap::new()),
            next_session_id: AtomicU64::new(1),
            last_boot_id: Mutex::new(Some(hello.boot_id)),
        })
    }

    pub fn meta(&self) -> PirMeta {
        self.meta_for_node("cdn", 0)
    }

    pub fn meta_for_node(&self, node_name: &str, metadata_version: u64) -> PirMeta {
        let assignments = self.assignments.lock().unwrap();
        let item_to_pir_index = assignments
            .item_to_slot
            .iter()
            .map(|(item_id, pir_index)| (item_id.clone(), *pir_index))
            .collect::<BTreeMap<_, _>>();
        PirMeta {
            node_name: node_name.to_string(),
            metadata_version,
            catalog_size: self.catalog_size,
            item_size: self.item_size,
            supported_modes: self.supported_modes.clone(),
            dp_epsilon: self.dp_epsilon,
            subset_rounds: self.subset_rounds,
            item_to_pir_index,
            request_on_miss: self.request_on_miss.clone(),
            origin_public_key: self.origin_public_key.clone(),
            miss_batch_size: self.miss_batch_size,
        }
    }

    pub fn catalog_size(&self) -> u64 {
        self.catalog_size
    }

    pub fn cache_key_assignments(&self) -> HashMap<String, u64> {
        let assignments = self.assignments.lock().unwrap();
        assignments
            .item_to_slot
            .iter()
            .map(|(item_id, pir_index)| (format!("/{}/item/{}", self.origin, item_id), *pir_index))
            .collect()
    }

    pub fn is_supported_mode(&self, mode: &PirMode) -> bool {
        self.supported_modes
            .iter()
            .any(|candidate| candidate == mode)
    }

    pub fn boot_id_changed(&self) -> Result<bool, String> {
        let hello = self.backend.describe()?;
        let boot_guard = self.last_boot_id.lock().unwrap();
        Ok(boot_guard
            .map(|current| current != hello.boot_id)
            .unwrap_or(true))
    }

    pub fn sync_snapshot(&self, snapshot: &[(String, Vec<u8>)]) -> Result<(), String> {
        let hello = self.backend.describe()?;
        let mut boot_guard = self.last_boot_id.lock().unwrap();
        let boot_changed = boot_guard
            .map(|current| current != hello.boot_id)
            .unwrap_or(true);
        let mapped_entries = self.map_snapshot_entries(snapshot);

        let (cleared_slots, updated_slots, snapshot_entries) = {
            let mut assignments = self.assignments.lock().unwrap();
            let current_items = assignments.item_to_slot.keys().cloned().collect::<Vec<_>>();
            let mut cleared_slots = Vec::new();

            for item_id in current_items {
                if !mapped_entries.contains_key(&item_id) {
                    if let Some(slot) = assignments.release_item(&item_id) {
                        cleared_slots.push(slot);
                    }
                }
            }

            let mut updated_slots = Vec::new();
            for (item_id, value) in &mapped_entries {
                let slot = assignments.allocate_slot(item_id)?;
                let should_update = boot_changed
                    || assignments
                        .item_payloads
                        .get(item_id)
                        .map(|current| current != value)
                        .unwrap_or(true);
                assignments
                    .item_payloads
                    .insert(item_id.clone(), value.clone());
                if should_update {
                    updated_slots.push((slot, value.clone()));
                }
            }

            let snapshot_entries = if boot_changed {
                Some(assignments.snapshot_entries())
            } else {
                None
            };
            (cleared_slots, updated_slots, snapshot_entries)
        };

        if let Some(entries) = snapshot_entries {
            self.backend.load_snapshot(&entries)?;
            *boot_guard = Some(hello.boot_id);
            return Ok(());
        }

        if !cleared_slots.is_empty() || !updated_slots.is_empty() {
            self.backend.apply_delta(&cleared_slots, &updated_slots)?;
        }
        *boot_guard = Some(hello.boot_id);
        Ok(())
    }

    pub fn force_load_snapshot(&self, snapshot: &[(String, Vec<u8>)]) -> Result<(), String> {
        let hello = self.backend.describe()?;
        let mapped_entries = self.map_snapshot_entries(snapshot);
        if mapped_entries.len() as u64 > self.catalog_size {
            return Err(format!(
                "snapshot has {} entries, which exceeds PIR catalog size {}",
                mapped_entries.len(),
                self.catalog_size
            ));
        }

        let mut new_assignments = PirSlotAssignments::new(self.catalog_size);
        for (item_id, value) in &mapped_entries {
            let slot = new_assignments.allocate_slot(item_id)?;
            new_assignments
                .item_payloads
                .insert(item_id.clone(), value.clone());
            new_assignments.slot_to_item[slot as usize] = Some(item_id.clone());
        }

        let snapshot_entries = new_assignments.snapshot_entries();
        self.backend.load_snapshot(&snapshot_entries)?;

        let mut assignments = self.assignments.lock().unwrap();
        *assignments = new_assignments;
        *self.last_boot_id.lock().unwrap() = Some(hello.boot_id);
        Ok(())
    }

    pub fn register_session(
        &self,
        mode: PirMode,
        galois_blob: &[u8],
        gsw_blob: &[u8],
    ) -> Result<PirSession, String> {
        if !self.is_supported_mode(&mode) {
            return Err(format!(
                "origin '{}' does not support PIR mode '{}'",
                self.origin,
                mode.as_str()
            ));
        }
        let session = PirSession {
            session_id: self.next_session_id.fetch_add(1, Ordering::Relaxed),
            origin: self.origin.clone(),
            mode,
        };
        self.backend.setup(&session, galois_blob, gsw_blob)?;
        self.sessions
            .lock()
            .unwrap()
            .insert(session.session_id, session.clone());
        Ok(session)
    }

    pub fn query_full(&self, session_id: u64, query_blob: &[u8]) -> Result<Vec<u8>, String> {
        let sessions = self.sessions.lock().unwrap();
        let session = sessions
            .get(&session_id)
            .ok_or_else(|| format!("unknown PIR session {}", session_id))?;
        if session.mode != PirMode::Full {
            return Err(format!(
                "session {} is registered for '{}' mode, not 'full'",
                session_id,
                session.mode.as_str()
            ));
        }
        self.backend.query_full(session_id, query_blob)
    }

    pub fn query_subset(
        &self,
        session_id: u64,
        subset_indices: &[u64],
        query_blob: &[u8],
    ) -> Result<Vec<u8>, String> {
        for idx in subset_indices {
            if *idx >= self.catalog_size {
                return Err(format!(
                    "subset index {} is out of range for catalog size {}",
                    idx, self.catalog_size
                ));
            }
        }
        let sessions = self.sessions.lock().unwrap();
        let session = sessions
            .get(&session_id)
            .ok_or_else(|| format!("unknown PIR session {}", session_id))?;
        if session.mode != PirMode::Subset {
            return Err(format!(
                "session {} is registered for '{}' mode, not 'subset'",
                session_id,
                session.mode.as_str()
            ));
        }
        self.backend
            .query_subset(session_id, subset_indices, query_blob)
    }

    fn map_snapshot_entries(&self, snapshot: &[(String, Vec<u8>)]) -> BTreeMap<String, Vec<u8>> {
        let mut entries = BTreeMap::new();
        for (key, value) in snapshot {
            if let Some(item_id) = key_to_item_id(key) {
                entries.insert(item_id, pad_to_item_size(value, self.item_size));
            }
        }
        entries
    }
}

pub fn key_to_item_id(key: &str) -> Option<String> {
    extract_item_key(key)
}

fn pad_to_item_size(value: &[u8], item_size: usize) -> Vec<u8> {
    let mut out = vec![0u8; item_size];
    let copy_len = value.len().min(item_size);
    out[..copy_len].copy_from_slice(&value[..copy_len]);
    out
}

fn escape_json(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

fn send_u8(stream: &mut TcpStream, value: u8) -> Result<(), String> {
    stream.write_all(&[value]).map_err(|err| err.to_string())
}

fn recv_u8(stream: &mut TcpStream) -> Result<u8, String> {
    let mut buf = [0u8; 1];
    stream.read_exact(&mut buf).map_err(|err| err.to_string())?;
    Ok(buf[0])
}

fn send_u64(stream: &mut TcpStream, value: u64) -> Result<(), String> {
    stream
        .write_all(&value.to_be_bytes())
        .map_err(|err| err.to_string())
}

fn recv_u64(stream: &mut TcpStream) -> Result<u64, String> {
    let mut buf = [0u8; 8];
    stream.read_exact(&mut buf).map_err(|err| err.to_string())?;
    Ok(u64::from_be_bytes(buf))
}

fn send_bytes(stream: &mut TcpStream, value: &[u8]) -> Result<(), String> {
    send_u64(stream, value.len() as u64)?;
    stream.write_all(value).map_err(|err| err.to_string())
}

fn recv_bytes(stream: &mut TcpStream) -> Result<Vec<u8>, String> {
    let len = recv_u64(stream)? as usize;
    let mut buf = vec![0u8; len];
    stream.read_exact(&mut buf).map_err(|err| err.to_string())?;
    Ok(buf)
}

fn recv_ok(stream: &mut TcpStream) -> Result<(), String> {
    let ok = recv_u8(stream)?;
    let message = String::from_utf8(recv_bytes(stream)?)
        .map_err(|err| format!("invalid UTF-8 status message from PIR sidecar: {}", err))?;
    if ok == 1 {
        Ok(())
    } else if message.is_empty() {
        Err("PIR sidecar returned an error without a message".to_string())
    } else {
        Err(message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;

    struct RecordingBackend {
        boot_id: AtomicU64,
        catalog_size: u64,
        item_size: usize,
        load_snapshots: Mutex<Vec<Vec<(u64, Vec<u8>)>>>,
        delta_calls: Mutex<Vec<(Vec<u64>, Vec<(u64, Vec<u8>)>)>>,
        updates: Mutex<Vec<(u64, Vec<u8>)>>,
        clears: Mutex<Vec<u64>>,
    }

    impl RecordingBackend {
        fn new(catalog_size: u64, item_size: usize) -> Self {
            Self {
                boot_id: AtomicU64::new(1),
                catalog_size,
                item_size,
                load_snapshots: Mutex::new(Vec::new()),
                delta_calls: Mutex::new(Vec::new()),
                updates: Mutex::new(Vec::new()),
                clears: Mutex::new(Vec::new()),
            }
        }
    }

    impl PirBackend for RecordingBackend {
        fn describe(&self) -> Result<SidecarHello, String> {
            Ok(SidecarHello {
                boot_id: self.boot_id.load(Ordering::Relaxed),
                catalog_size: self.catalog_size,
                item_size: self.item_size,
            })
        }

        fn load_snapshot(&self, entries: &[(u64, Vec<u8>)]) -> Result<(), String> {
            self.load_snapshots.lock().unwrap().push(entries.to_vec());
            Ok(())
        }

        fn setup(
            &self,
            _session: &PirSession,
            _galois_blob: &[u8],
            _gsw_blob: &[u8],
        ) -> Result<(), String> {
            Ok(())
        }

        fn query_full(&self, _session_id: u64, _query_blob: &[u8]) -> Result<Vec<u8>, String> {
            Ok(Vec::new())
        }

        fn query_subset(
            &self,
            _session_id: u64,
            _subset_indices: &[u64],
            _query_blob: &[u8],
        ) -> Result<Vec<u8>, String> {
            Ok(Vec::new())
        }

        fn update_entry(&self, logical_index: u64, value: &[u8]) -> Result<(), String> {
            self.updates
                .lock()
                .unwrap()
                .push((logical_index, value.to_vec()));
            Ok(())
        }

        fn clear_entry(&self, logical_index: u64) -> Result<(), String> {
            self.clears.lock().unwrap().push(logical_index);
            Ok(())
        }

        fn apply_delta(
            &self,
            cleared_slots: &[u64],
            updated_entries: &[(u64, Vec<u8>)],
        ) -> Result<(), String> {
            self.delta_calls
                .lock()
                .unwrap()
                .push((cleared_slots.to_vec(), updated_entries.to_vec()));
            for logical_index in cleared_slots {
                self.clears.lock().unwrap().push(*logical_index);
            }
            for (logical_index, value) in updated_entries {
                self.updates
                    .lock()
                    .unwrap()
                    .push((*logical_index, value.clone()));
            }
            Ok(())
        }
    }

    fn test_origin() -> OriginConfig {
        OriginConfig {
            name: "origin1".to_string(),
            host: "127.0.0.1".to_string(),
            port: 50001,
            mode: crate::config::OriginMode::PirFull,
            cache_type: crate::config::CacheType::DPLFU,
            cache_capacity: 4,
            dp_epsilon: Some(1.0),
            reset_frequency_estimator: true,
            pir_subset_rounds: 1,
            dp_domain_size: Some(10000),
            pir_enabled: true,
            pir_catalog_size: Some(4),
            pir_item_size: Some(8),
            pir_sidecar_host: Some("127.0.0.1".to_string()),
            pir_sidecar_port: Some(9091),
            pir_modes: Some(vec![PirMode::Full, PirMode::Subset]),
            request_on_miss: None,
            miss_batch_fraction: None,
            origin_public_key_path: None,
            batch_update_token: None,
            pir_promotion_mode: crate::config::PromotionMode::default(),
        }
    }

    fn build_state() -> (PirOriginState, Arc<RecordingBackend>) {
        let backend = Arc::new(RecordingBackend::new(4, 8));
        let state = PirOriginState::new_with_backend(&test_origin(), 4, backend.clone())
            .expect("test PIR state should build");
        (state, backend)
    }

    fn make_snapshot(entries: &[(&str, &[u8])]) -> Vec<(String, Vec<u8>)> {
        entries
            .iter()
            .map(|(item_id, value)| (format!("/origin1/item/{}", item_id), value.to_vec()))
            .collect()
    }

    #[test]
    fn meta_json_uses_item_to_pir_index() {
        let mut item_to_pir_index = BTreeMap::new();
        item_to_pir_index.insert("42".to_string(), 1);
        let meta = PirMeta {
            node_name: "edge".to_string(),
            metadata_version: 7,
            catalog_size: 4,
            item_size: 8,
            supported_modes: vec![PirMode::Full],
            dp_epsilon: 2.0,
            subset_rounds: 1,
            item_to_pir_index,
            request_on_miss: Some("encrypted_request".to_string()),
            origin_public_key: Some("abcd".to_string()),
            miss_batch_size: Some(2),
        };
        let json = meta.to_json();
        assert!(json.contains("\"node_name\":\"edge\""));
        assert!(json.contains("\"metadata_version\":7"));
        assert!(json.contains("\"item_to_pir_index\":{\"42\":1}"));
        assert!(json.contains("\"dp_protocol\":\"OUE\""));
        assert!(json.contains("\"subset_rounds\":1"));
        assert!(!json.contains("resident_bitmap"));
        assert!(json.contains("\"request_on_miss\":\"encrypted_request\""));
        assert!(json.contains("\"miss_batch_size\":2"));
    }

    #[test]
    fn assigns_lowest_free_slot_for_new_item() {
        let (state, backend) = build_state();
        state
            .sync_snapshot(&make_snapshot(&[("3600", b"hello")]))
            .expect("sync should succeed");

        assert_eq!(state.meta().item_to_pir_index.get("3600"), Some(&0));
        let updates = backend.updates.lock().unwrap();
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].0, 0);
        let delta_calls = backend.delta_calls.lock().unwrap();
        assert_eq!(delta_calls.len(), 1);
    }

    #[test]
    fn reuses_freed_slot_after_eviction() {
        let (state, backend) = build_state();
        state
            .sync_snapshot(&make_snapshot(&[("3600", b"a"), ("42", b"b")]))
            .expect("initial sync should succeed");
        backend.updates.lock().unwrap().clear();
        backend.clears.lock().unwrap().clear();

        state
            .sync_snapshot(&make_snapshot(&[("42", b"b"), ("99", b"c")]))
            .expect("follow-up sync should succeed");

        let meta = state.meta();
        assert_eq!(meta.item_to_pir_index.get("42"), Some(&1));
        assert_eq!(meta.item_to_pir_index.get("99"), Some(&0));

        let clears = backend.clears.lock().unwrap();
        assert_eq!(&*clears, &[0]);
        let updates = backend.updates.lock().unwrap();
        assert!(updates.iter().any(|(slot, _)| *slot == 0));
        assert!(!updates.iter().any(|(slot, _)| *slot == 1));
        let delta_calls = backend.delta_calls.lock().unwrap();
        assert_eq!(delta_calls.len(), 2);
    }

    #[test]
    fn resident_item_keeps_slot_when_value_changes() {
        let (state, backend) = build_state();
        state
            .sync_snapshot(&make_snapshot(&[("3600", b"aaaa")]))
            .expect("initial sync should succeed");
        backend.updates.lock().unwrap().clear();

        state
            .sync_snapshot(&make_snapshot(&[("3600", b"bbbb")]))
            .expect("value update should succeed");

        assert_eq!(state.meta().item_to_pir_index.get("3600"), Some(&0));
        let updates = backend.updates.lock().unwrap();
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].0, 0);
    }

    #[test]
    fn boot_restart_reloads_snapshot_without_changing_slots() {
        let (state, backend) = build_state();
        state
            .sync_snapshot(&make_snapshot(&[("3600", b"a"), ("42", b"b")]))
            .expect("initial sync should succeed");

        backend.boot_id.store(2, Ordering::Relaxed);
        backend.load_snapshots.lock().unwrap().clear();
        backend.updates.lock().unwrap().clear();
        backend.clears.lock().unwrap().clear();

        state
            .sync_snapshot(&make_snapshot(&[("3600", b"a"), ("42", b"b")]))
            .expect("boot-resync should succeed");

        let snapshots = backend.load_snapshots.lock().unwrap();
        assert_eq!(snapshots.len(), 1);
        assert_eq!(
            snapshots[0]
                .iter()
                .map(|(slot, _)| *slot)
                .collect::<Vec<_>>(),
            vec![0, 1]
        );
        assert_eq!(state.meta().item_to_pir_index.get("3600"), Some(&0));
        assert_eq!(state.meta().item_to_pir_index.get("42"), Some(&1));
    }

    #[test]
    fn boot_id_changed_reports_restart_without_mutating_assignments() {
        let (state, backend) = build_state();
        state
            .sync_snapshot(&make_snapshot(&[("3600", b"a")]))
            .expect("initial sync should succeed");
        assert!(!state.boot_id_changed().expect("boot check should succeed"));

        backend.boot_id.store(9, Ordering::Relaxed);
        assert!(state
            .boot_id_changed()
            .expect("boot check should detect restart"));
        assert_eq!(state.meta().item_to_pir_index.get("3600"), Some(&0));
    }

    // ---- Protocol-flow tests for session registration + query dispatch.
    //
    // The sidecar protocol ties each PIR session to one mode; once a
    // session is established, queries sent under a different mode
    // must fail loudly. These paths run on every client request, so
    // regressions here would silently accept mis-routed queries
    // and corrupt PIR answers.

    #[test]
    fn register_session_rejects_mode_not_in_supported_modes() {
        let backend = Arc::new(RecordingBackend::new(4, 8));
        let mut origin = test_origin();
        // This origin only supports Full; asking for Subset must fail.
        origin.pir_modes = Some(vec![PirMode::Full]);
        let state = PirOriginState::new_with_backend(&origin, 4, backend).unwrap();
        let err = state
            .register_session(PirMode::Subset, b"g", b"k")
            .expect_err("subset session should be rejected");
        assert!(err.contains("does not support"), "err: {}", err);
    }

    #[test]
    fn register_session_assigns_monotonic_ids_starting_at_one() {
        let (state, _backend) = build_state();
        let s1 = state.register_session(PirMode::Full, b"g", b"k").unwrap();
        let s2 = state.register_session(PirMode::Full, b"g", b"k").unwrap();
        assert_eq!(s1.session_id, 1);
        assert_eq!(s2.session_id, 2);
    }

    #[test]
    fn query_full_rejects_session_registered_as_subset() {
        let (state, _backend) = build_state();
        let s = state.register_session(PirMode::Subset, b"g", b"k").unwrap();
        let err = state
            .query_full(s.session_id, b"blob")
            .expect_err("full query on subset session should fail");
        assert!(err.contains("not 'full'"), "err: {}", err);
    }

    #[test]
    fn query_subset_rejects_session_registered_as_full() {
        let (state, _backend) = build_state();
        let s = state.register_session(PirMode::Full, b"g", b"k").unwrap();
        let err = state
            .query_subset(s.session_id, &[0], b"blob")
            .expect_err("subset query on full session should fail");
        assert!(err.contains("not 'subset'"), "err: {}", err);
    }

    #[test]
    fn query_full_rejects_unknown_session_id() {
        let (state, _backend) = build_state();
        let err = state.query_full(9999, b"blob").unwrap_err();
        assert!(err.contains("unknown PIR session"), "err: {}", err);
    }

    #[test]
    fn query_subset_rejects_out_of_range_index() {
        // Catalog is 4 entries (see test_origin()). Index 4 is out
        // of range. The guard must fire BEFORE looking up the
        // session — so even without an unregistered session we get
        // the range error.
        let (state, _backend) = build_state();
        let err = state
            .query_subset(1, &[4], b"blob")
            .expect_err("out-of-range subset index must be rejected");
        assert!(err.contains("out of range"), "err: {}", err);
    }

    // ---- sync_snapshot in the presence of mixed add/remove/update.

    #[test]
    fn sync_snapshot_mixed_adds_removes_and_updates_preserve_slots_for_survivors() {
        let (state, backend) = build_state();
        // Initial: item A at slot 0, item B at slot 1.
        state
            .sync_snapshot(&make_snapshot(&[("A", b"v1"), ("B", b"v1")]))
            .unwrap();
        backend.updates.lock().unwrap().clear();
        backend.clears.lock().unwrap().clear();

        // Sync: keep A with a new value, drop B, add C.
        state
            .sync_snapshot(&make_snapshot(&[("A", b"v2"), ("C", b"v1")]))
            .unwrap();
        let meta = state.meta();
        assert_eq!(
            meta.item_to_pir_index.get("A"),
            Some(&0),
            "resident item A must keep its original slot"
        );
        assert!(
            meta.item_to_pir_index.get("B").is_none(),
            "removed item B must be gone from the index"
        );
        // C should reuse the slot that B freed (the lowest available).
        assert_eq!(
            meta.item_to_pir_index.get("C"),
            Some(&1),
            "new item C should reuse slot 1 vacated by B"
        );

        let clears = backend.clears.lock().unwrap();
        assert_eq!(*clears, vec![1u64], "only slot 1 (old B) should be cleared");
        let updates = backend.updates.lock().unwrap();
        // At least one update for A (changed value) and one for C (new).
        let updated_slots: std::collections::HashSet<u64> =
            updates.iter().map(|(s, _)| *s).collect();
        assert!(updated_slots.contains(&0), "A's slot should be rewritten");
        assert!(updated_slots.contains(&1), "C's new slot should be written");
    }

    #[test]
    fn sync_snapshot_empty_clears_every_slot() {
        let (state, backend) = build_state();
        state
            .sync_snapshot(&make_snapshot(&[("A", b"x"), ("B", b"y")]))
            .unwrap();
        backend.clears.lock().unwrap().clear();

        state.sync_snapshot(&[]).unwrap();
        let meta = state.meta();
        assert!(meta.item_to_pir_index.is_empty());
        // Both slots should have been cleared.
        let mut clears = backend.clears.lock().unwrap().clone();
        clears.sort();
        assert_eq!(clears, vec![0u64, 1u64]);
    }

    #[test]
    fn force_load_snapshot_rejects_oversized_input() {
        let (state, _backend) = build_state();
        // catalog_size is 4; passing 5 entries must be rejected.
        let too_many = make_snapshot(&[
            ("a", b"1"),
            ("b", b"2"),
            ("c", b"3"),
            ("d", b"4"),
            ("e", b"5"),
        ]);
        let err = state.force_load_snapshot(&too_many).unwrap_err();
        assert!(err.contains("exceeds PIR catalog size"), "err: {}", err);
    }

    // ---- PirMeta JSON schema: verifies the wire format the C++
    // client parses. Any rename/removal here breaks that client.

    #[test]
    fn pir_meta_json_exposes_subset_rounds_and_oue_protocol() {
        let meta = PirMeta {
            node_name: "edge".to_string(),
            metadata_version: 3,
            catalog_size: 100,
            item_size: 1024,
            supported_modes: vec![PirMode::Subset],
            dp_epsilon: 2.5,
            subset_rounds: 8,
            item_to_pir_index: BTreeMap::new(),
            request_on_miss: None,
            origin_public_key: None,
            miss_batch_size: None,
        };
        let json = meta.to_json();
        // Required fields consumed by pir_http_client_main.cpp.
        assert!(json.contains("\"dp_epsilon\":2.5"), "json: {}", json);
        assert!(json.contains("\"subset_rounds\":8"), "json: {}", json);
        assert!(json.contains("\"dp_protocol\":\"OUE\""), "json: {}", json);
        assert!(
            json.contains("\"supported_modes\":[\"subset\"]"),
            "json: {}",
            json
        );
        // Optional fields must serialise as the JSON literal null
        // when absent so the C++ parser's default fallback fires.
        assert!(json.contains("\"request_on_miss\":null"), "json: {}", json);
        assert!(
            json.contains("\"origin_public_key\":null"),
            "json: {}",
            json
        );
        assert!(json.contains("\"miss_batch_size\":null"), "json: {}", json);
    }

    #[test]
    fn pir_meta_json_escapes_special_characters_in_item_ids() {
        // Item IDs can contain backslashes and quotes; the JSON
        // serializer must escape them so the C++ parser doesn't
        // choke.
        let mut item_to_pir_index = BTreeMap::new();
        item_to_pir_index.insert("weird\"key\\name".to_string(), 0);
        let meta = PirMeta {
            node_name: "edge".to_string(),
            metadata_version: 1,
            catalog_size: 4,
            item_size: 8,
            supported_modes: vec![PirMode::Full],
            dp_epsilon: 1.0,
            subset_rounds: 1,
            item_to_pir_index,
            request_on_miss: None,
            origin_public_key: None,
            miss_batch_size: None,
        };
        let json = meta.to_json();
        assert!(
            json.contains("weird\\\"key\\\\name"),
            "special chars should be escaped; json: {}",
            json
        );
    }
}
