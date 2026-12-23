//! Documents agents publish (`crate::artifacts`): from a sandbox's pipe,
//! and to the app.

use super::{Daemon, now_ms};
use crate::artifacts::{Begin, Publish, Publisher};
use crate::authz::Principal;
use dine_proto::Response;
use dine_proto::artifacts::{Artifact, RunRef};
use dine_proto::delegate::Caller;

impl Daemon {
    /// The sandbox `caller` as its own machine knows it. Only the sandbox's
    /// own machine takes a document, so it is kept where the sandbox ran.
    fn publisher(&self, caller: &Caller, from: Option<String>) -> anyhow::Result<Publisher> {
        let w = self
            .get(&caller.workspace)
            .ok_or_else(|| anyhow::anyhow!("this sandbox is being removed"))?;
        let agent = super::notify::asking_agent(&w, from);
        let run = self
            .run_of(&w.id)
            .map(|(schedule, run)| RunRef { schedule, run });
        Ok(Publisher {
            workspace: w.id.clone(),
            agent: agent.map(|a| w.agent_id(a)),
            agent_title: agent.map_or_else(|| w.name.clone(), |a| super::notify::title_of(&w, a)),
            owner: w.owner().map(str::to_owned),
            run,
            untrusted: w.bare.is_some(),
        })
    }

    fn published(&self, artifact: Artifact) -> Response {
        tracing::info!("{} published document {}", artifact.workspace, artifact.id);
        let url = format!("{}/artifacts/{}", self.link_base(), artifact.id);
        let removed_links = self.artifacts.removed_links(&artifact);
        Response::ArtifactPublished {
            artifact,
            url,
            removed_links,
        }
    }

    /// Keeps a document an older `dine` sent whole.
    pub(super) fn artifact_publish(
        &self,
        caller: &Caller,
        p: Publish,
        from: Option<String>,
    ) -> anyhow::Result<Response> {
        let publisher = self.publisher(caller, from)?;
        let artifact = self
            .artifacts
            .publish(&publisher, p, now_ms())
            .map_err(anyhow::Error::msg)?;
        Ok(self.published(artifact))
    }

    /// Starts an upload of a document sent in pieces.
    pub(super) fn artifact_begin(
        &self,
        caller: &Caller,
        b: Begin,
        from: Option<String>,
    ) -> anyhow::Result<Response> {
        let publisher = self.publisher(caller, from)?;
        let upload = self
            .artifacts
            .begin(&publisher, b, now_ms())
            .map_err(anyhow::Error::msg)?;
        Ok(Response::ArtifactUpload { upload })
    }

    pub(super) fn artifact_piece(
        &self,
        caller: &Caller,
        upload: &str,
        part: u32,
        offset: u64,
        data: &str,
    ) -> anyhow::Result<Response> {
        let data = data_encoding::BASE64
            .decode(data.as_bytes())
            .map_err(|_| anyhow::anyhow!("a piece of the document is not base64"))?;
        self.artifacts
            .put(&caller.workspace, upload, part, offset, &data, now_ms())
            .map_err(anyhow::Error::msg)?;
        Ok(Response::Ok)
    }

    pub(super) fn artifact_finish(
        &self,
        caller: &Caller,
        upload: &str,
    ) -> anyhow::Result<Response> {
        let artifact = self
            .artifacts
            .finish(&caller.workspace, upload, now_ms())
            .map_err(anyhow::Error::msg)?;
        Ok(self.published(artifact))
    }

    /// Drops uploads that went quiet, even when nobody publishes again.
    pub(super) async fn artifact_sweep_loop(self: std::sync::Arc<Self>) {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            self.artifacts.sweep(now_ms());
        }
    }

    /// The sandbox's own documents on this machine.
    pub(super) fn sandbox_artifacts(&self, caller: &Caller) -> Response {
        let mut artifacts = self.artifacts.list(&Principal::Owner, &Default::default());
        artifacts.retain(|a| a.workspace == caller.workspace);
        Response::Artifacts { artifacts }
    }
}
