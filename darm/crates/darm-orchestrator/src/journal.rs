use crate::error::{OrchError, Result};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum JournalEvent {
    Submitted {
        run: String,
        at_ms: u64,
    },
    Dispatched {
        run: String,
        task: String,
        attempt: u8,
        at_ms: u64,
    },
    Completed {
        run: String,
        task: String,
        attempt: u8,
        at_ms: u64,
    },
    Failed {
        run: String,
        task: String,
        attempt: u8,
        at_ms: u64,
        detail: String,
    },
    Approved {
        run: String,
        task: String,
        allow: bool,
        at_ms: u64,
    },
    Cancelled {
        run: String,
        at_ms: u64,
    },
}

pub trait Journal: Send {
    fn append(&mut self, event: &JournalEvent) -> Result<()>;
    fn replay(&mut self) -> Result<Vec<JournalEvent>>;
}

/// Checksummed frames, file mode 0600, size-capped.
#[derive(Debug)]
pub struct FileJournal {
    path: PathBuf,
}

impl FileJournal {
    pub fn open(path: PathBuf) -> Result<Self> {
        Ok(Self { path })
    }
    pub fn path(&self) -> &PathBuf {
        &self.path
    }
}

impl Journal for FileJournal {
    fn append(&mut self, _event: &JournalEvent) -> Result<()> {
        Err(OrchError::Unimplemented("FileJournal::append"))
    }
    fn replay(&mut self) -> Result<Vec<JournalEvent>> {
        Err(OrchError::Unimplemented("FileJournal::replay"))
    }
}

#[derive(Debug, Default)]
pub struct MemoryJournal {
    events: Vec<JournalEvent>,
}

impl Journal for MemoryJournal {
    fn append(&mut self, event: &JournalEvent) -> Result<()> {
        self.events.push(event.clone());
        Ok(())
    }
    fn replay(&mut self) -> Result<Vec<JournalEvent>> {
        Ok(self.events.clone())
    }
}
