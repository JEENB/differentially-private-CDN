use std::fs::OpenOptions;
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use crate::pir::{OnionPirSidecarBackend, PirBackend};

pub struct ManagedPirSidecar {
    child: Option<Child>,
    catalog_size: u64,
    item_size: usize,
}

impl ManagedPirSidecar {
    pub fn ensure(
        node_name: &str,
        host: &str,
        port: u16,
        catalog_size: u64,
        item_size: usize,
        quiet: bool,
    ) -> Result<Self, String> {
        if let Some((live_catalog_size, live_item_size)) = current_sidecar_shape(host, port) {
            if is_local_sidecar_host(host) {
                stop_existing_sidecar(
                    host,
                    port,
                    live_catalog_size,
                    live_item_size,
                    catalog_size,
                    item_size,
                )?;
            } else if sidecar_shape_matches(
                live_catalog_size,
                live_item_size,
                catalog_size,
                item_size,
            ) {
                return Ok(Self {
                    child: None,
                    catalog_size: live_catalog_size,
                    item_size: live_item_size,
                });
            } else {
                return Err(format!(
                    "existing PIR sidecar at {}:{} has catalog_size={} item_size={}, expected catalog_size={} item_size={}; automatic replacement is only supported for localhost sidecars",
                    host, port, live_catalog_size, live_item_size, catalog_size, item_size
                ));
            }
        }

        let build_dir = ensure_variant_build(catalog_size, item_size)?;
        let gateway_binary = build_dir.join("Onion-PIR-Gateway");
        if !gateway_binary.is_file() {
            return Err(format!(
                "expected PIR gateway binary '{}' was not produced by the Onion build",
                gateway_binary.display()
            ));
        }

        let log_path = gateway_log_path(node_name, port, catalog_size, item_size);
        let stdout = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
            .map_err(|err| {
                format!(
                    "failed to open PIR gateway log '{}': {}",
                    log_path.display(),
                    err
                )
            })?;
        let stderr = stdout.try_clone().map_err(|err| {
            format!(
                "failed to clone PIR gateway log handle '{}': {}",
                log_path.display(),
                err
            )
        })?;

        let child = Command::new(&gateway_binary)
            .arg(host)
            .arg(port.to_string())
            .stdout(Stdio::from(stdout))
            .stderr(Stdio::from(stderr))
            .spawn()
            .map_err(|err| {
                format!(
                    "failed to launch PIR gateway '{}' on {}:{}: {}",
                    gateway_binary.display(),
                    host,
                    port,
                    err
                )
            })?;

        let (actual_catalog_size, actual_item_size) =
            wait_for_sidecar_shape(host, port, catalog_size, item_size, Duration::from_secs(30))?;
        if !quiet {
            println!(
                "Managed PIR gateway for node '{}' is ready on {}:{} (catalog_size={}, item_size={}, log={})",
                node_name,
                host,
                port,
                actual_catalog_size,
                actual_item_size,
                log_path.display()
            );
        }
        Ok(Self {
            child: Some(child),
            catalog_size: actual_catalog_size,
            item_size: actual_item_size,
        })
    }

    pub fn catalog_size(&self) -> u64 {
        self.catalog_size
    }

    pub fn item_size(&self) -> usize {
        self.item_size
    }
}

impl Drop for ManagedPirSidecar {
    fn drop(&mut self) {
        if let Some(child) = self.child.as_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn current_sidecar_shape(host: &str, port: u16) -> Option<(u64, usize)> {
    if TcpStream::connect((host, port)).is_err() {
        return None;
    }
    let backend = OnionPirSidecarBackend::new(host.to_string(), port);
    backend
        .describe()
        .ok()
        .map(|hello| (hello.catalog_size, hello.item_size))
}

fn wait_for_sidecar_shape(
    host: &str,
    port: u16,
    catalog_size: u64,
    item_size: usize,
    timeout: Duration,
) -> Result<(u64, usize), String> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Some((live_catalog_size, live_item_size)) = current_sidecar_shape(host, port) {
            if sidecar_shape_matches(live_catalog_size, live_item_size, catalog_size, item_size) {
                return Ok((live_catalog_size, live_item_size));
            }
        }
        thread::sleep(Duration::from_millis(200));
    }
    Err(format!(
        "timed out waiting for PIR sidecar on {}:{} to advertise catalog_size={} item_size={}",
        host, port, catalog_size, item_size
    ))
}

fn sidecar_shape_matches(
    live_catalog_size: u64,
    live_item_size: usize,
    expected_catalog_size: u64,
    expected_item_size: usize,
) -> bool {
    live_catalog_size >= expected_catalog_size
        && (expected_item_size == 0 || live_item_size == expected_item_size)
}

fn stop_existing_sidecar(
    host: &str,
    port: u16,
    live_catalog_size: u64,
    live_item_size: usize,
    expected_catalog_size: u64,
    expected_item_size: usize,
) -> Result<(), String> {
    if !is_local_sidecar_host(host) {
        return Err(format!(
            "existing PIR sidecar at {}:{} has catalog_size={} item_size={}, expected catalog_size={} item_size={}; automatic replacement is only supported for localhost sidecars",
            host, port, live_catalog_size, live_item_size, expected_catalog_size, expected_item_size
        ));
    }

    let mut killed = false;
    for mut command in [
        {
            let mut cmd = Command::new("fuser");
            cmd.arg("-k").arg(format!("{}/tcp", port));
            cmd
        },
        {
            let mut cmd = Command::new("pkill");
            cmd.arg("-f")
                .arg(format!("Onion-PIR-Gateway {} {}", host, port));
            cmd
        },
    ] {
        if let Ok(status) = command.status() {
            if status.success() {
                killed = true;
                break;
            }
        }
    }

    if !killed {
        return Err(format!(
            "existing PIR sidecar at {}:{} has catalog_size={} item_size={}, expected catalog_size={} item_size={}; automatic replacement failed because no local kill command succeeded",
            host, port, live_catalog_size, live_item_size, expected_catalog_size, expected_item_size
        ));
    }

    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if TcpStream::connect((host, port)).is_err() {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(200));
    }

    Err(format!(
        "killed stale PIR sidecar on {}:{}, but the port never became free",
        host, port
    ))
}

fn is_local_sidecar_host(host: &str) -> bool {
    host == "127.0.0.1" || host == "localhost"
}

fn gateway_log_path(node_name: &str, port: u16, catalog_size: u64, item_size: usize) -> PathBuf {
    // Logs go to $PIR_GATEWAY_LOG_DIR if set, otherwise the current directory.
    let dir = std::env::var("PIR_GATEWAY_LOG_DIR")
        .map(PathBuf::from)
        .unwrap_or_default();
    dir.join(format!(
        "pir_gateway_{}_{}_{}_{}.log",
        node_name, port, catalog_size, item_size
    ))
}

fn onion_root() -> PathBuf {
    if let Ok(path) = std::env::var("ONION_PIR_SOURCE_DIR") {
        return PathBuf::from(path);
    }
    let cdn_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    cdn_root
        .parent()
        .unwrap_or(cdn_root.as_path())
        .join("OnionPIRv2")
}

fn variant_build_dir(catalog_size: u64, item_size: usize) -> PathBuf {
    if let Ok(path) = std::env::var("ONION_PIR_VARIANT_DIR") {
        return PathBuf::from(path).join(format!("entries_{}_item_{}", catalog_size, item_size));
    }
    onion_root()
        .join("build_variants")
        .join(format!("entries_{}_item_{}", catalog_size, item_size))
}

fn ensure_variant_build(catalog_size: u64, item_size: usize) -> Result<PathBuf, String> {
    let onion_root = onion_root();
    let build_dir = variant_build_dir(catalog_size, item_size);
    std::fs::create_dir_all(&build_dir).map_err(|err| {
        format!(
            "failed to create Onion build dir '{}': {}",
            build_dir.display(),
            err
        )
    })?;

    run_command(
        Command::new("cmake")
            .arg("-S")
            .arg(&onion_root)
            .arg("-B")
            .arg(&build_dir)
            .arg("-DUSE_HEXL=OFF")
            .arg(format!("-DONION_PIR_NUM_ENTRIES={}", catalog_size))
            .arg(format!("-DONION_PIR_ENTRY_SIZE={}", item_size)),
        &onion_root,
        "configure Onion PIR variant",
    )?;
    run_command(
        Command::new("cmake")
            .arg("--build")
            .arg(&build_dir)
            .arg("--target")
            .arg("Onion-PIR-Gateway")
            .arg("Onion-PIR-HTTP-Client"),
        &onion_root,
        "build Onion PIR gateway/client variant",
    )?;
    Ok(build_dir)
}

fn run_command(command: &mut Command, cwd: &Path, action: &str) -> Result<(), String> {
    let output = command
        .current_dir(cwd)
        .output()
        .map_err(|err| format!("failed to {} in '{}': {}", action, cwd.display(), err))?;
    if output.status.success() {
        return Ok(());
    }
    Err(format!(
        "failed to {} (status={}):\nstdout:\n{}\nstderr:\n{}",
        action,
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::sync::{Mutex, OnceLock};

    fn env_lock() -> &'static Mutex<()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(()))
    }

    fn with_env_var<T>(key: &str, value: Option<&str>, f: impl FnOnce() -> T) -> T {
        let _guard = env_lock().lock().unwrap();
        let previous: Option<OsString> = std::env::var_os(key);
        match value {
            Some(value) => std::env::set_var(key, value),
            None => std::env::remove_var(key),
        }
        let result = f();
        match previous {
            Some(previous) => std::env::set_var(key, previous),
            None => std::env::remove_var(key),
        }
        result
    }

    #[test]
    fn onion_root_honors_source_dir_override() {
        let root = with_env_var("ONION_PIR_SOURCE_DIR", Some("/tmp/onion-src"), onion_root);
        assert_eq!(root, PathBuf::from("/tmp/onion-src"));
    }

    #[test]
    fn variant_build_dir_honors_variant_dir_override() {
        let path = with_env_var("ONION_PIR_VARIANT_DIR", Some("/tmp/onion-builds"), || {
            variant_build_dir(5000, 23040)
        });
        assert_eq!(
            path,
            PathBuf::from("/tmp/onion-builds/entries_5000_item_23040")
        );
    }
}
