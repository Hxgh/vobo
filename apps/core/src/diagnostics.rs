use crate::{now, store::redact};
use anyhow::Result;
use std::{collections::VecDeque, fs, io::Write, path::PathBuf};
use zelu_proto::*;
const LIMIT: u64 = 10 * 1024 * 1024;
#[derive(Default)]
pub struct Diagnostics {
    logs: VecDeque<LogEntry>,
    traffic: VecDeque<TrafficSnapshot>,
    dir: PathBuf,
}
impl Diagnostics {
    pub fn open(dir: PathBuf) -> Result<Self> {
        fs::create_dir_all(&dir)?;
        let d = Self {
            dir,
            ..Default::default()
        };
        d.prune(0)?;
        Ok(d)
    }
    fn prune(&self, extra: u64) -> Result<()> {
        let mut files = vec![];
        let mut size = extra;
        for f in fs::read_dir(&self.dir)? {
            let f = f?;
            if let Some(ts) = f
                .file_name()
                .to_str()
                .and_then(|n| n.strip_suffix(".log"))
                .and_then(|s| s.parse::<u64>().ok())
            {
                let len = f.metadata()?.len();
                files.push((ts, f.path(), len));
                size += len;
            }
        }
        files.sort();
        for (ts, path, len) in files {
            if size > LIMIT || now().saturating_sub(ts) >= 604800 {
                fs::remove_file(path)?;
                size -= len;
            }
        }
        Ok(())
    }
    pub fn log(&mut self, level: &str, msg: &str) -> Result<()> {
        let entry = LogEntry {
            timestamp: now(),
            level: redact(level),
            message: redact(msg),
        };
        let mut bytes = serde_json::to_vec(&entry)?;
        bytes.push(b'\n');
        anyhow::ensure!(bytes.len() <= LIMIT as usize, "log too large");
        self.prune(bytes.len() as u64)?;
        let path = self
            .dir
            .join(format!("{}.log", entry.timestamp / 86400 * 86400));
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)?;
        file.write_all(&bytes)?;
        if self.logs.len() == 512 {
            self.logs.pop_front();
        }
        self.logs.push_back(entry);
        Ok(())
    }
    pub fn record(&mut self, t: TrafficSnapshot) {
        if self.traffic.len() == 300 {
            self.traffic.pop_front();
        }
        self.traffic.push_back(t);
    }
    pub fn history(&self) -> Vec<TrafficSnapshot> {
        self.traffic.iter().cloned().collect()
    }
    pub fn logs(&self) -> Vec<LogEntry> {
        self.logs.iter().cloned().collect()
    }
    pub fn clear_logs(&mut self) -> Result<()> {
        self.logs.clear();
        for f in fs::read_dir(&self.dir)? {
            let f = f?;
            if f.file_name().to_str().is_some_and(|n| n.ends_with(".log")) {
                let _ = fs::remove_file(f.path());
            }
        }
        Ok(())
    }
}
