//! health\issues.json (IssueStateFile.cs), written by JsonStore in camelCase. The issues themselves
//! are not kept: they are read off the running log and the checks, and a problem that is still
//! there shows up again by itself. What has to survive a restart is what the user decided about
//! them, and the repairs that were run.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tracing::debug;

use super::RepairAttempt;
use crate::configuration::JsonStore;
use crate::json::Stamp;

/// An issue the user said never to raise again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IgnoredIssue {
    pub key: String,
    pub title: String,
    pub at: Stamp,
}

/// What the issue list remembers between runs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct IssueStateData {
    pub ignored: Vec<IgnoredIssue>,
    /// The repairs that were run. They outlive the run because the policy counts them: a repair
    /// that did not help yesterday evening is not tried again this morning as if it were new.
    pub attempts: Vec<RepairAttempt>,
}

pub struct IssueStateFile {
    store: Arc<JsonStore>,
    path: PathBuf,
}

impl IssueStateFile {
    pub fn new(store: Arc<JsonStore>, path: impl Into<PathBuf>) -> Self {
        Self { store, path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn load(&self) -> IssueStateData {
        match self.store.load(&self.path) {
            Ok(data) => data.unwrap_or_default(),
            Err(e) => {
                debug!(error = %e, "The issue state could not be read; starting without it");
                IssueStateData::default()
            }
        }
    }

    pub fn save(&self, data: &IssueStateData) {
        // Not being able to remember an ignore is not worth an error of its own.
        if let Err(e) = self.store.save(&self.path, data) {
            debug!(error = %e, "The issue state could not be saved");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json;

    fn golden(name: &str) -> Vec<u8> {
        std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden").join(name)).unwrap()
    }

    /// Written by 0.8.8's own JsonStore (a throwaway console over Optima.Core): every tier,
    /// trigger and outcome, a fraction of a second and characters the encoder escapes.
    #[test]
    fn issues_json_reads_and_writes_as_0_8_8_does() {
        for name in ["health-issues.json", "health-issues-empty.json"] {
            let bytes = golden(name);
            let data: IssueStateData = json::from_slice(&bytes).unwrap().unwrap();
            assert_eq!(String::from_utf8(json::to_indented(&data)).unwrap(), String::from_utf8(bytes).unwrap(), "{name}");
        }
        let data: IssueStateData = json::from_slice(&golden("health-issues.json")).unwrap().unwrap();
        assert_eq!(data.ignored.len(), 2);
        assert_eq!(data.attempts.len(), 4);
        assert_eq!(data.ignored[1].at.0, "2026-10-06T21:05:00.1234567+03:00");
    }

    #[test]
    fn an_unreadable_file_is_an_empty_state() {
        let dir = crate::configuration::store::tests::TempDir::new("issue-state");
        let file = IssueStateFile::new(Arc::new(JsonStore::new()), dir.0.join("issues.json"));
        assert_eq!(file.load(), IssueStateData::default());

        std::fs::write(file.path(), "{ not json").unwrap();
        assert_eq!(file.load(), IssueStateData::default());
    }
}
