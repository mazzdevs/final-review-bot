use crate::{credential_check, Result};
use serde_json::{json, Value};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

pub struct Journal {
    file: File,
    sequence: u64,
    started: Instant,
}
impl Journal {
    pub fn create(directory: &Path) -> Result<Self> {
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(directory.join("events.jsonl"))
            .map_err(|_| "cannot create private run journal")?;
        Ok(Self {
            file,
            sequence: 0,
            started: Instant::now(),
        })
    }
    pub fn record(&mut self, event: &str, data: Value) -> Result<()> {
        self.sequence += 1;
        let record = json!({"sequence":self.sequence,"timestamp_unix_ms":SystemTime::now().duration_since(UNIX_EPOCH).map_err(|_|"system clock error")?.as_millis(),"elapsed_ms":self.started.elapsed().as_millis(),"event":event,"data":data});
        let mut line = serde_json::to_vec(&record).map_err(|_| "cannot encode journal event")?;
        credential_check(std::str::from_utf8(&line).map_err(|_| "invalid journal event")?)?;
        line.push(b'\n');
        self.file
            .write_all(&line)
            .and_then(|_| self.file.sync_data())
            .map_err(|_| "cannot persist run journal".to_owned())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn events_are_visible_before_writer_is_dropped_and_private() {
        use std::os::unix::fs::PermissionsExt;
        let path = std::path::PathBuf::from(std::env::var_os("HOME").unwrap()).join(format!(
            "frb-journal-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&path).unwrap();
        let mut log = Journal::create(&path).unwrap();
        log.record("started", json!({"paid_calls":0})).unwrap();
        let first = std::fs::read_to_string(path.join("events.jsonl")).unwrap();
        assert_eq!(first.lines().count(), 1);
        log.record("completed", json!({"outcome":"planned"}))
            .unwrap();
        let lines = std::fs::read_to_string(path.join("events.jsonl")).unwrap();
        let rows: Vec<Value> = lines
            .lines()
            .map(|s| serde_json::from_str(s).unwrap())
            .collect();
        assert_eq!(rows[1]["sequence"], 2);
        assert!(rows[1]["timestamp_unix_ms"].as_u64() >= rows[0]["timestamp_unix_ms"].as_u64());
        assert_eq!(
            std::fs::metadata(path.join("events.jsonl"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        drop(log);
        std::fs::remove_dir_all(path).unwrap();
    }
}
