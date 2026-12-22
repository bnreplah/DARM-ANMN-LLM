//! Optional mirror to a DARM-ANN archive node (`darm-node`, in the DARM-ANN
//! infrastructure repository). Every interval it pushes finalized blocks the
//! archive does not have yet and mesh-scoped memories it has not accepted.
//! The archive re-verifies everything; the token only authorizes writing.

use crate::SharedNode;
use anyhow::{Context, bail};
use std::path::Path;
use std::time::Duration;

const INTERVAL: Duration = Duration::from_secs(30);
const BATCH: usize = 64;

pub struct ArchiveMirror {
    base: String,
    token: String,
    client: reqwest::Client,
}

impl ArchiveMirror {
    pub fn new(
        base: String,
        token_file: Option<&Path>,
        ca_file: Option<&Path>,
    ) -> anyhow::Result<Self> {
        let Some(token_file) = token_file else {
            bail!(
                "DARM_ARCHIVE_URL is set but DARM_ARCHIVE_TOKEN_FILE is not: mirroring to an \
                 archive needs the archive's write token. Joining nodes do not need \
                 DARM_ARCHIVE_URL at all (unset it); operators set both"
            );
        };
        let token = std::fs::read_to_string(token_file)
            .with_context(|| format!("reading {}", token_file.display()))?
            .trim()
            .to_string();
        if token.len() < 32 {
            bail!("archive token must be at least 32 characters");
        }
        let mut builder = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            // Never follow a redirect: it could carry the token elsewhere.
            .redirect(reqwest::redirect::Policy::none());
        if let Some(ca_file) = ca_file {
            // A private CA is the only root that may vouch for the archive, so
            // the write token can never be presented to a public-CA look-alike.
            let pem =
                std::fs::read(ca_file).with_context(|| format!("reading {}", ca_file.display()))?;
            let mut certs = reqwest::Certificate::from_pem_bundle(&pem)
                .with_context(|| format!("{} is not a PEM certificate", ca_file.display()))?;
            if certs.len() != 1 {
                bail!(
                    "{} is not a PEM certificate: it must hold exactly one root, found {}",
                    ca_file.display(),
                    certs.len()
                );
            }
            let cert = certs.remove(0);
            builder = builder.tls_certs_only([cert]);
        }
        let client = builder.build()?;
        Ok(Self {
            base,
            token,
            client,
        })
    }

    async fn archive_height(&self) -> anyhow::Result<u64> {
        let info: serde_json::Value = self
            .client
            .get(format!("{}/v1/info", self.base))
            .bearer_auth(&self.token)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        info["height"]
            .as_u64()
            .context("archive info without height")
    }

    /// One mirror pass. Returns `(blocks pushed, memories accepted)`.
    pub async fn sync_once(&self, node: &SharedNode) -> anyhow::Result<(usize, usize)> {
        let height = self.archive_height().await?;
        let blocks = node
            .lock()
            .expect("darm node lock")
            .blocks_after(height, BATCH);
        if !blocks.is_empty() {
            self.client
                .post(format!("{}/v1/ledger/blocks", self.base))
                .bearer_auth(&self.token)
                .json(&blocks)
                .send()
                .await?
                .error_for_status()?;
        }
        let memories = node
            .lock()
            .expect("darm node lock")
            .unarchived_memories(BATCH);
        let mut accepted = 0;
        if !memories.is_empty() {
            let results: Vec<serde_json::Value> = self
                .client
                .post(format!("{}/v1/memories", self.base))
                .bearer_auth(&self.token)
                .json(&memories)
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
            // Stored or already known both count as archived; rejected
            // records are retried on a later pass.
            let ids: Vec<darm_core::Hash32> = results
                .iter()
                .filter(|r| r.get("error").is_none())
                .filter_map(|r| r["id"].as_str())
                .filter_map(|id| darm_core::Hash32::from_hex(id).ok())
                .collect();
            accepted = ids.len();
            node.lock().expect("darm node lock").mark_archived(ids);
        }
        Ok((blocks.len(), accepted))
    }

    pub async fn run(self, node: SharedNode) {
        let mut interval = tokio::time::interval(INTERVAL);
        loop {
            interval.tick().await;
            match self.sync_once(&node).await {
                Ok((0, 0)) => {}
                Ok((blocks, memories)) => {
                    tracing::debug!(blocks, memories, "darm mirrored to archive");
                }
                Err(error) => tracing::warn!(%error, "darm archive mirror failed"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mirror_without_a_token_explains_what_to_do() {
        let error = ArchiveMirror::new("https://archive.example".into(), None, None)
            .err()
            .expect("no token file is refused")
            .to_string();
        assert!(error.contains("DARM_ARCHIVE_TOKEN_FILE"), "{error}");
        assert!(error.contains("unset it"), "{error}");
    }

    #[test]
    fn a_short_token_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("t");
        std::fs::write(&file, "short").unwrap();
        let error = ArchiveMirror::new("https://archive.example".into(), Some(&file), None)
            .err()
            .expect("short token is refused")
            .to_string();
        assert!(error.contains("32 characters"), "{error}");
    }

    #[test]
    fn a_ca_file_that_is_not_a_certificate_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let token = dir.path().join("t");
        std::fs::write(&token, "x".repeat(40)).unwrap();
        let ca = dir.path().join("ca.pem");
        std::fs::write(&ca, "not a certificate").unwrap();
        let error = ArchiveMirror::new("https://archive.example".into(), Some(&token), Some(&ca))
            .err()
            .expect("garbage CA is refused")
            .to_string();
        assert!(error.contains("not a PEM certificate"), "{error}");
        let missing = dir.path().join("missing.pem");
        assert!(
            ArchiveMirror::new("https://a.example".into(), Some(&token), Some(&missing)).is_err()
        );
    }
}
