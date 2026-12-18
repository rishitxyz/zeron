use crate::{Client, Project, Selection};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::path::Path;
use uuid::Uuid;

impl Client {
    pub async fn archived_threads(&self) -> Result<Vec<crate::Thread>> {
        let mut req = self
            .0
            .request("orchestration.getArchivedShellSnapshot", json!({}))?;
        Ok(serde_json::from_value(
            req.first().await?["threads"].take(),
        )?)
    }

    async fn project_mutation(&self, mut command: Value) -> Result<Project> {
        command["commandId"] = json!(Uuid::new_v4());
        let mut req = self.0.request("projects.mutate", command)?;
        Ok(serde_json::from_value(req.first().await?)?)
    }

    pub async fn add_project(&self, path: &Path) -> Result<Project> {
        let root = tokio::fs::canonicalize(path)
            .await
            .context("Cannot open that project folder")?;
        ensure!(
            tokio::fs::metadata(&root).await?.is_dir(),
            "Choose a folder"
        );
        let name = root
            .file_name()
            .and_then(|n| n.to_str())
            .context("Choose a project folder")?;
        self.project_mutation(json!({"type":"project.create","projectId":Uuid::new_v4(),
            "title":name,"workspaceRoot":root,"createWorkspaceRootIfMissing":false}))
            .await
    }

    pub async fn rename_project(&self, project: &str, title: &str) -> Result<Project> {
        ensure!(!title.trim().is_empty(), "Enter a project name");
        self.project_mutation(
            json!({"type":"project.update","projectId":project,"title":title.trim()}),
        )
        .await
    }

    pub async fn set_project_model(
        &self,
        project: &str,
        model: Option<&Selection>,
    ) -> Result<Project> {
        self.project_mutation(
            json!({"type":"project.update","projectId":project,"defaultModelSelection":model}),
        )
        .await
    }

    pub async fn archive_project(&self, project: &str, archived: bool) -> Result<Project> {
        self.project_mutation(
            json!({"type":"project.update","projectId":project,"archived":archived}),
        )
        .await
    }

    pub async fn rename_thread(&self, thread: &str, title: &str) -> Result<()> {
        ensure!(!title.trim().is_empty(), "Enter a chat name");
        self.dispatch(
            json!({"type":"thread.metadata.update","threadId":thread,"title":title.trim()}),
        )
        .await
    }

    pub async fn archive_thread(&self, thread: &str, archived: bool) -> Result<()> {
        self.dispatch(json!({"type":if archived {"thread.archive"} else {"thread.unarchive"},"threadId":thread})).await
    }
}
