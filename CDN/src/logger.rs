use std::fs::OpenOptions;
use std::io::{BufWriter, Write};
use std::sync::Mutex;
use std::time::SystemTime;

pub struct Logger {
    file: Mutex<BufWriter<std::fs::File>>,
    /// When false, log_debug is a no-op to avoid hot-path I/O
    verbose: bool,
}

impl Logger {
    pub fn new(log_file: &str) -> Result<Self, Box<dyn std::error::Error>> {
        Self::new_with_verbose(log_file, true)
    }

    pub fn new_with_verbose(
        log_file: &str,
        verbose: bool,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        std::fs::create_dir_all("logs")?;
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(format!("logs/{}", log_file))?;
        Ok(Self {
            file: Mutex::new(BufWriter::new(file)),
            verbose,
        })
    }

    fn format_timestamp() -> String {
        let now = SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap();
        let secs = now.as_secs();
        let nanos = now.subsec_nanos();
        let millis = nanos / 1_000_000;
        format!("{}.{:03}", secs, millis)
    }

    pub fn log(&self, message: &str) {
        let timestamp = Self::format_timestamp();
        let log_line = format!("[{}] {}\n", timestamp, message);
        print!("{}", log_line);
        if let Ok(mut file) = self.file.lock() {
            let _ = file.write_all(log_line.as_bytes());
        }
    }

    /// No-op when verbose is false; use for high-frequency debug logs.
    pub fn log_debug(&self, message: &str) {
        if !self.verbose {
            return;
        }
        self.log(message);
    }
}
