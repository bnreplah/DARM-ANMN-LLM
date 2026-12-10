//! Records and their content-addressed ids.

use crate::db::EffectiveSpec;
use crate::error::{Result, VectorError};
use crate::limits::VectorLimits;
use crate::space::VectorValue;
use darm_core::Hash32;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct RecordId(pub Hash32);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordBody {
    pub key: String,
    #[serde(default)]
    pub payload: Option<Hash32>,
    #[serde(default)]
    pub attrs: BTreeMap<String, String>,
    #[serde(default)]
    pub vectors: BTreeMap<String, VectorValue>,
}

impl RecordBody {
    /// Canonical bytes, domain `vector-record` (architecture A.2).
    pub fn canonical(&self) -> Result<Vec<u8>> {
        Err(VectorError::Unimplemented("RecordBody::canonical"))
    }

    pub fn id(&self) -> Result<RecordId> {
        Err(VectorError::Unimplemented("RecordBody::id"))
    }

    pub fn validate(&self, _spec: &EffectiveSpec, _limits: &VectorLimits) -> Result<()> {
        Err(VectorError::Unimplemented("RecordBody::validate"))
    }
}
