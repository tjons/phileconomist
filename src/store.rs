//! On-disk state: raw downloads, the last good normalized data per source,
//! and the per-source run ledger. Nothing in here is web-served.
//!
//! ```text
//! <data-dir>/
//!   raw/<source>/<sha256>.<ext>  (+ .meta.json)   what was downloaded
//!   norm/<source>.json                            last accepted series
//!   state.json                                    when each source was checked
//!   lock                                          held for the whole run
//! ```

use std::collections::BTreeMap;
use std::fs::{self, File, TryLockError};
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::fetch::Ledger;
use crate::model::SourceData;

pub struct Store {
    root: PathBuf,
}

/// Held for as long as a run is in progress. The operating system releases
/// the lock when the process exits, so a crash cannot leave it stuck.
pub struct RunLock {
    _file: File,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct State {
    #[serde(default)]
    pub sources: BTreeMap<String, SourceState>,
    /// Requests sent today to hosts with a daily budget.
    #[serde(default)]
    pub quotas: Ledger,
}

/// Timestamps are RFC 3339 UTC strings.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SourceState {
    /// Last time a fetch was attempted, successful or not.
    pub last_checked: Option<String>,
    /// Last time a fetch produced data that passed validation.
    pub last_success: Option<String>,
    /// Last time the accepted data actually differed from what was stored.
    pub last_changed: Option<String>,
    /// Set while the most recent attempt failed; cleared on success.
    pub last_error: Option<String>,
    /// Hash of the raw documents behind the current normalized data.
    pub raw_sha256: Option<String>,
    pub data_through: Option<String>,
    /// Last time the source's whole history was fetched, for sources that
    /// usually fetch only a recent window.
    #[serde(default)]
    pub last_full: Option<String>,
    /// Whatever the source uses to tell that nothing new has been published
    /// (a release name, a file's entity tag, the list of report links), so
    /// a large download is not repeated to learn that.
    #[serde(default)]
    pub marker: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RawMeta {
    pub name: String,
    pub url: String,
    pub fetched_at: String,
    pub sha256: String,
    pub bytes: u64,
}

impl Store {
    pub fn open(root: &Path) -> Result<Self> {
        for sub in ["raw", "norm"] {
            let dir = root.join(sub);
            fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        Ok(Store {
            root: root.to_path_buf(),
        })
    }

    /// Take the run lock, or fail at once if another run holds it.
    pub fn lock(&self) -> Result<RunLock> {
        let path = self.root.join("lock");
        let file = File::create(&path).with_context(|| format!("opening {}", path.display()))?;
        match file.try_lock() {
            Ok(()) => Ok(RunLock { _file: file }),
            Err(TryLockError::WouldBlock) => {
                bail!("another run holds {}; not starting a second one", path.display())
            }
            Err(TryLockError::Error(e)) => Err(e).with_context(|| format!("locking {}", path.display())),
        }
    }

    pub fn load_state(&self) -> Result<State> {
        let path = self.root.join("state.json");
        if !path.exists() {
            return Ok(State::default());
        }
        let text = fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
        serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))
    }

    pub fn save_state(&self, state: &State) -> Result<()> {
        let bytes = serde_json::to_vec_pretty(state)?;
        write_atomic(&self.root.join("state.json"), &bytes)
    }

    fn norm_path(&self, source: &str) -> PathBuf {
        self.root.join("norm").join(format!("{source}.json"))
    }

    /// The last accepted data for a source, if it has ever been accepted.
    pub fn load_norm(&self, source: &str) -> Result<Option<SourceData>> {
        let path = self.norm_path(source);
        if !path.exists() {
            return Ok(None);
        }
        let text = fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
        let data = serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
        Ok(Some(data))
    }

    /// Replace a source's last good data. Call only after validation passed.
    pub fn save_norm(&self, data: &SourceData) -> Result<()> {
        let bytes = serde_json::to_vec(data)?;
        write_atomic(&self.norm_path(&data.source), &bytes)
    }

    /// Keep a downloaded document, addressed by its content hash.
    pub fn save_raw(&self, source: &str, name: &str, url: &str, fetched_at: &str, bytes: &[u8]) -> Result<RawMeta> {
        let dir = self.root.join("raw").join(source);
        fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        let sha256 = sha256_hex(bytes);
        let ext = Path::new(name).extension().and_then(|e| e.to_str()).unwrap_or("bin");
        let meta = RawMeta {
            name: name.to_string(),
            url: url.to_string(),
            fetched_at: fetched_at.to_string(),
            sha256: sha256.clone(),
            bytes: bytes.len() as u64,
        };
        write_atomic(&dir.join(format!("{sha256}.{ext}")), bytes)?;
        write_atomic(
            &dir.join(format!("{sha256}.meta.json")),
            &serde_json::to_vec_pretty(&meta)?,
        )?;
        Ok(meta)
    }
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex(&hasher.finalize())
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Write a file so that readers see either the old content or the new,
/// never a partial write.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .context("path has no file name")?;
    let tmp = path.with_file_name(format!(".{name}.tmp-{}", std::process::id()));
    {
        let mut file = File::create(&tmp).with_context(|| format!("creating {}", tmp.display()))?;
        file.write_all(bytes)
            .with_context(|| format!("writing {}", tmp.display()))?;
        file.sync_all().with_context(|| format!("syncing {}", tmp.display()))?;
    }
    fs::rename(&tmp, path).with_context(|| format!("renaming {} into place", tmp.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::SourceData;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("phillydata-test-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn norm_data_round_trips_and_missing_is_none() {
        let dir = temp_dir("norm");
        let store = Store::open(&dir).unwrap();
        assert!(store.load_norm("nothing").unwrap().is_none());
        let data = SourceData {
            source: "demo".into(),
            fetched_at: "2026-12-09T00:00:00Z".into(),
            series: Vec::new(),
        };
        store.save_norm(&data).unwrap();
        assert_eq!(store.load_norm("demo").unwrap().unwrap(), data);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn second_lock_is_refused_while_first_is_held() {
        let dir = temp_dir("lock");
        let store = Store::open(&dir).unwrap();
        let first = store.lock().unwrap();
        assert!(store.lock().is_err());
        drop(first);
        assert!(store.lock().is_ok());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn raw_documents_are_addressed_by_hash() {
        let dir = temp_dir("raw");
        let store = Store::open(&dir).unwrap();
        let meta = store
            .save_raw("demo", "file.csv", "https://example.org/file.csv", "now", b"a,b\n1,2\n")
            .unwrap();
        assert_eq!(meta.sha256, sha256_hex(b"a,b\n1,2\n"));
        assert!(dir.join("raw/demo").join(format!("{}.csv", meta.sha256)).exists());
        fs::remove_dir_all(&dir).unwrap();
    }
}
