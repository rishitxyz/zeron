use crate::{Client, Project, Thread, Workspace, rpc};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{from_value, json};

#[derive(Debug, Deserialize, Serialize, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Selection {
    pub instance_id: String,
    pub model: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Provider {
    pub instance_id: String,
    pub driver: String,
    pub display_name: Option<String>,
    pub enabled: bool,
    pub installed: bool,
    pub status: String,
    pub models: Vec<Model>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Model {
    pub slug: String,
    pub name: String,
    #[serde(default)]
    pub is_default: bool,
}

pub struct WorkspaceStream(rpc::Stream);

pub struct ProviderStream(rpc::Stream);

impl ProviderStream {
    /// Provider discovery may still be running when T3 sends the first snapshot.
    pub async fn next(&mut self) -> Result<Vec<Provider>> {
        loop {
            let mut event = self.0.next().await?;
            match event["type"].as_str() {
                Some("providerStatuses") => {
                    return Ok(from_value(event["payload"]["providers"].take())?);
                }
                Some("snapshot") => return Ok(from_value(event["config"]["providers"].take())?),
                _ => {}
            }
        }
    }
}

impl Client {
    pub async fn watch_providers(&self) -> Result<(Vec<Provider>, ProviderStream)> {
        let mut stream = self.0.request(
            "subscribeServerConfig",
            json!({
                "omitKeybindings":true, "workspaceSnapshotsOnDemand":true
            }),
        )?;
        let mut event = stream.first().await?;
        ensure!(event["type"] == "snapshot", "expected T3 config snapshot");
        Ok((
            from_value(event["config"]["providers"].take())?,
            ProviderStream(stream),
        ))
    }

    pub async fn watch_workspace(&self) -> Result<(Workspace, WorkspaceStream)> {
        let mut stream = self.0.request("orchestration.subscribeShell", json!({}))?;
        let mut item = stream.first().await?;
        ensure!(item["kind"] == "snapshot", "expected T3 workspace snapshot");
        Ok((
            from_value(item["snapshot"].take())?,
            WorkspaceStream(stream),
        ))
    }
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all_fields = "camelCase")]
enum Change {
    #[serde(rename = "snapshot")]
    Snapshot { snapshot: Workspace },
    #[serde(rename = "project.updated")]
    ProjectUpdated { project: Project },
    #[serde(rename = "project.removed")]
    ProjectRemoved { project_id: String },
    #[serde(rename = "thread.updated")]
    ThreadUpdated {
        thread: Box<Thread>,
        location: String,
    },
    #[serde(rename = "thread.removed")]
    ThreadRemoved { thread_id: String, location: String },
    #[serde(other)]
    Other,
}

fn decode_change(event: serde_json::Value) -> Result<Change> {
    // After resolving repository identities, T3 sends a second snapshot with
    // only those projects and no threads. We do not display identity metadata.
    if event["kind"] == "snapshot" && event["resolvedRepositoryIdentityRoots"].is_array() {
        return Ok(Change::Other);
    }
    Ok(from_value(event)?)
}

impl WorkspaceStream {
    /// Uses full rows. Do not opt into compact shell patches without merging those too.
    pub async fn update(&mut self, workspace: &mut Workspace) -> Result<()> {
        loop {
            let change = decode_change(self.0.next().await?)?;
            match change {
                Change::Snapshot { snapshot } => *workspace = snapshot,
                Change::ProjectUpdated { project } => {
                    if let Some(row) = workspace.projects.iter_mut().find(|p| p.id == project.id) {
                        *row = project;
                    } else {
                        workspace.projects.push(project);
                    }
                }
                Change::ProjectRemoved { project_id } => {
                    workspace.projects.retain(|p| p.id != project_id);
                    workspace.threads.retain(|t| t.project_id != project_id);
                    workspace
                        .archived_threads
                        .retain(|t| t.project_id != project_id);
                }
                Change::ThreadUpdated { thread, location } => {
                    workspace.threads.retain(|t| t.id != thread.id);
                    workspace.archived_threads.retain(|t| t.id != thread.id);
                    if location == "active" {
                        workspace.threads.push(*thread);
                    } else {
                        workspace.archived_threads.push(*thread);
                    }
                }
                Change::ThreadRemoved {
                    thread_id,
                    location,
                } => {
                    let rows = if location == "active" {
                        &mut workspace.threads
                    } else {
                        &mut workspace.archived_threads
                    };
                    rows.retain(|t| t.id != thread_id);
                }
                Change::Other => continue,
            }
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repository_identity_updates_do_not_replace_the_sidebar() {
        let mut event = json!({
            "kind":"snapshot", "resolvedRepositoryIdentityRoots":["/a"],
            "snapshot":{"projects":[{"id":"p","title":"A","workspaceRoot":"/a"}],
                "threads":[], "archivedThreads":[]}
        });
        assert!(matches!(
            decode_change(event.clone()).unwrap(),
            Change::Other
        ));
        event
            .as_object_mut()
            .unwrap()
            .remove("resolvedRepositoryIdentityRoots");
        assert!(matches!(
            decode_change(event).unwrap(),
            Change::Snapshot { .. }
        ));
    }
}
