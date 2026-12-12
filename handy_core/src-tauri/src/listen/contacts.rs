// Contact directory access behind a provider trait (FR-12).
//
// The directory UI never talks to storage directly: it goes through
// `ContactProvider` so a future Google contact source can be added without
// touching the UI. The only implementation today is local (the speakers
// table); no Google/OAuth code exists by design.

use std::sync::Arc;

use serde::Serialize;
use specta::Type;

use super::storage::StorageManager;

/// One directory entry as seen by the UI. `kind` is 'person' or 'shared' (a
/// meeting-room account behind several people); `is_self` marks the local user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct ContactEntry {
    pub id: i64,
    pub name: String,
    pub kind: String,
    pub is_self: bool,
}

/// Read/write surface for the speaker directory (FR-12). `delete` must fall
/// back deleted speakers' segments to the Unknown Speaker (P4).
pub trait ContactProvider: Send + Sync {
    fn list(&self) -> anyhow::Result<Vec<ContactEntry>>;
    fn create(&self, name: &str) -> anyhow::Result<i64>;
    fn rename(&self, id: i64, name: &str) -> anyhow::Result<()>;
    fn delete(&self, id: i64) -> anyhow::Result<()>;
}

/// Local implementation backed by the listen database's speakers table.
pub struct LocalContactProvider {
    storage: Arc<StorageManager>,
}

impl LocalContactProvider {
    pub fn new(storage: Arc<StorageManager>) -> Self {
        Self { storage }
    }
}

impl ContactProvider for LocalContactProvider {
    fn list(&self) -> anyhow::Result<Vec<ContactEntry>> {
        Ok(self
            .storage
            .list_speakers()?
            .into_iter()
            .map(|p| ContactEntry { id: p.id, name: p.name, kind: p.kind, is_self: p.is_self })
            .collect())
    }

    fn create(&self, name: &str) -> anyhow::Result<i64> {
        self.storage.ensure_speaker(name)
    }

    fn rename(&self, id: i64, name: &str) -> anyhow::Result<()> {
        self.storage.rename_speaker(id, name)
    }

    fn delete(&self, id: i64) -> anyhow::Result<()> {
        self.storage.delete_speaker(id)
    }
}
