//! Native, loopback-only T3 Code client. No dependency on the Zeron engine.
mod rpc;
mod workspace;
pub use workspace::{Model, Provider, ProviderStream, Selection, WorkspaceStream};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, from_value, json};
use std::path::Path;
use uuid::Uuid;

#[derive(Clone)]
pub struct Client(rpc::Rpc);

#[derive(Clone, Copy)]
pub enum Access {
    ReadOnly,
    Operate,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Workspace {
    pub projects: Vec<Project>,
    pub threads: Vec<Thread>,
    pub archived_threads: Vec<Thread>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Project {
    pub id: String,
    pub title: String,
    pub workspace_root: String,
    pub default_model_selection: Option<Selection>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Thread {
    pub id: String,
    pub project_id: String,
    pub title: String,
    pub runtime_mode: String,
    pub model_selection: Selection,
    pub updated_at: String,
    pub status: Option<String>,
    pub last_error: Option<String>,
    pub active_run_id: Option<String>,
    pub branch: Option<String>,
    pub worktree_path: Option<String>,
    pub pending_runtime_request: Option<PendingRequest>,
}

#[derive(Debug, Deserialize)]
pub struct PendingRequest {
    pub kind: String,
}

#[derive(Debug)]
pub struct History {
    pub thread: Thread,
    pub messages: Vec<Message>,
    pub runs: Vec<Run>,
    pub runtime_requests: Vec<Request>,
    pub approvals: Vec<Approval>,
}

impl History {
    fn decode(projection: Value) -> Result<Self> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Projection {
            thread: Thread,
            messages: Vec<Message>,
            runs: Vec<Run>,
            runtime_requests: Vec<Request>,
            turn_items: Vec<Value>,
        }
        let Projection {
            thread,
            mut messages,
            runs,
            runtime_requests,
            turn_items,
        } = from_value(projection)?;
        let mut approvals = Vec::new();
        for item in turn_items {
            match turn_item(item)? {
                Some(Event::Approval(a)) => approvals.push(a),
                Some(Event::Message(m)) => {
                    if let Some(previous) = messages.iter_mut().find(|old| old.id == m.id) {
                        *previous = m;
                    } else {
                        messages.push(m);
                    }
                }
                _ => {}
            }
        }
        Ok(Self {
            thread,
            messages,
            runs,
            runtime_requests,
            approvals,
        })
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Message {
    pub id: String,
    pub role: String,
    pub text: String,
    pub streaming: bool,
    pub run_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Run {
    pub id: String,
    pub user_message_id: String,
    pub status: String,
}

#[derive(Debug, Deserialize)]
pub struct Request {
    pub id: String,
    pub kind: String,
    pub status: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Approval {
    pub request_id: String,
    pub request_kind: String,
    pub prompt: Option<String>,
    pub reason: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Decision {
    Accept,
    Decline,
    Cancel,
}

#[derive(Debug)]
pub enum Event {
    /// Each update replaces the message with this ID, including while streaming.
    Message(Message),
    Run(Run),
    /// An approval is actionable only while its matching request is pending.
    Approval(Approval),
    Request(Request),
    ModelChanged(Selection),
}

// While the agent is typing, T3 publishes the body on a turn item. The
// completed conversation message uses the same messageId.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PartialMessage {
    message_id: String,
    text: String,
    run_id: Option<String>,
}

fn turn_item(item: Value) -> Result<Option<Event>> {
    Ok(match item["type"].as_str() {
        Some("assistant_message") if item["streaming"] == true => {
            let m: PartialMessage = from_value(item)?;
            Some(Event::Message(Message {
                id: m.message_id,
                text: m.text,
                role: "assistant".into(),
                streaming: true,
                run_id: m.run_id,
            }))
        }
        Some("approval_request") => Some(Event::Approval(from_value(item)?)),
        _ => None,
    })
}

/// Dropping a subscription stops delivery and leaves the agent running.
pub struct Subscription(rpc::Stream);

impl Subscription {
    pub async fn next(&mut self) -> Result<Event> {
        loop {
            let mut item = self.0.next().await?;
            if item["kind"] != "event" {
                continue;
            }
            let event = &mut item["event"];
            let payload = event["payload"].take();
            match event["type"].as_str() {
                Some("thread.model-selection-updated" | "thread.provider-switched") => {
                    return Ok(Event::ModelChanged(from_value(
                        payload["modelSelection"].clone(),
                    )?));
                }
                Some("message.updated") => return Ok(Event::Message(from_value(payload)?)),
                Some("run.created" | "run.updated") => return Ok(Event::Run(from_value(payload)?)),
                Some("runtime-request.updated") => return Ok(Event::Request(from_value(payload)?)),
                Some("turn-item.updated") => {
                    if let Some(update) = turn_item(payload)? {
                        return Ok(update);
                    }
                }
                _ => {}
            }
        }
    }
}

impl Client {
    /// Connect to a running local server using a scoped bearer supplied by the caller.
    pub async fn connect(port: u16, bearer: &str) -> Result<Self> {
        Ok(Self(rpc::Rpc::connect(port, bearer).await?))
    }

    /// Discover the server and ask the installed T3 CLI for a short-lived session.
    /// The base directory is T3CODE_HOME (typically ~/.t3), not its userdata directory.
    pub async fn local(base: impl AsRef<Path>, access: Access) -> Result<Self> {
        #[derive(Deserialize)]
        struct Runtime {
            port: u16,
        }
        let base = base.as_ref();
        let state = tokio::fs::read(base.join("userdata/server-runtime.json"))
            .await
            .context("cannot find local T3 server; start T3 Code or t3 serve")?;
        let runtime: Runtime = serde_json::from_slice(&state)?;
        let mut command = tokio::process::Command::new("t3");
        command
            .kill_on_drop(true)
            .args(["auth", "session", "issue", "--base-dir"])
            .arg(base)
            .args([
                "--label",
                "Zeron",
                "--ttl",
                "5m",
                "--token-only",
                "--scope",
                "orchestration:read",
            ]);
        if matches!(access, Access::Operate) {
            command.args(["--scope", "orchestration:operate"]);
        }
        let output = tokio::time::timeout(rpc::TIMEOUT, command.output())
            .await
            .context("T3 session issue timed out")?
            .context("failed to run t3 CLI")?;
        ensure!(
            output.status.success(),
            "could not issue T3 session ({})",
            output.status
        );
        let bearer = std::str::from_utf8(&output.stdout)?.trim();
        Self::connect(runtime.port, bearer).await
    }

    pub async fn workspace(&self) -> Result<Workspace> {
        Ok(self.watch_workspace().await?.0)
    }

    pub async fn thread(&self, id: &str) -> Result<History> {
        Ok(self.watch_thread(id).await?.0)
    }

    /// The snapshot and subsequent events come from the same subscription.
    pub async fn watch_thread(&self, id: &str) -> Result<(History, Subscription)> {
        let mut stream = self
            .0
            .request("orchestration.subscribeThread", json!({"threadId":id}))?;
        let mut item = stream.first().await?;
        ensure!(item["kind"] == "snapshot", "expected T3 thread snapshot");
        ensure!(item["hasMoreHistory"] != true, "incomplete T3 history");
        Ok((
            History::decode(item["projection"].take())?,
            Subscription(stream),
        ))
    }

    async fn dispatch(&self, mut command: Value) -> Result<()> {
        command["commandId"] = json!(Uuid::new_v4());
        let mut response = self.0.request("orchestration.dispatchCommand", command)?;
        let receipt = response.first().await?;
        ensure!(receipt["sequence"].is_u64(), "missing T3 command receipt");
        Ok(())
    }

    /// Creates an approval-required thread in the project folder. T3 uses
    /// the `web` creation source for desktop UI operations.
    pub async fn create_thread(
        &self,
        project: &str,
        title: &str,
        provider: &str,
        model: &str,
    ) -> Result<String> {
        let id = Uuid::new_v4().to_string();
        self.dispatch(json!({
            "type":"thread.create", "threadId":id, "projectId":project, "title":title,
            "createdBy":"user", "creationSource":"web", "runtimeMode":"approval-required",
            "interactionMode":"default", "branch":null, "worktreePath":null,
            "modelSelection":{"instanceId":provider,"model":model}
        }))
        .await?;
        Ok(id)
    }

    /// Starts a turn on an idle thread. Returns the accepted user message ID.
    /// Watch the run for actual completion. Never automatically retry a timed-out send.
    pub async fn send(&self, thread: &str, text: &str) -> Result<String> {
        self.send_with(thread, text, None, false).await
    }

    /// Omit selection to keep the thread's provider-specific options intact.
    pub async fn send_with(
        &self,
        thread: &str,
        text: &str,
        selection: Option<&Selection>,
        queue: bool,
    ) -> Result<String> {
        let id = Uuid::new_v4().to_string();
        let mut command = json!({
            "type":"message.dispatch", "threadId":thread, "messageId":id,
            "text":text, "attachments":[], "createdBy":"user", "creationSource":"web",
            "dispatchMode":{"type":if queue {"queue_after_active"} else {"start_immediately"}}
        });
        if let Some(selection) = selection {
            command["modelSelection"] = json!(selection);
        }
        self.dispatch(command).await?;
        Ok(id)
    }

    pub async fn interrupt(&self, thread: &str, run: &str) -> Result<()> {
        self.dispatch(json!({"type":"run.interrupt","threadId":thread,"runId":run}))
            .await
    }

    pub async fn respond(&self, thread: &str, request: &str, decision: Decision) -> Result<()> {
        self.dispatch(json!({"type":"runtime-request.respond","threadId":thread,
            "requestId":request,"decision":decision}))
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot() -> Value {
        json!({
            "thread":{"id":"t","projectId":"p","title":"Test","runtimeMode":"approval-required","updatedAt":"2026-12-18T10:00:00Z","modelSelection":{"instanceId":"codex","model":"test"}},
            "runs":[], "runtimeRequests":[],
            "messages":[{"id":"a","text":"old","role":"assistant","streaming":true}],
            "turnItems":[
                {"type":"assistant_message","messageId":"a","text":"new","streaming":true},
                {"type":"approval_request","requestId":"q","requestKind":"command","prompt":"echo sandbox"},
                {"type":"unrelated"}
            ]
        })
    }

    #[test]
    fn reopen_mid_reply_keeps_live_text_without_duplicating_messages() -> Result<()> {
        let history = History::decode(snapshot())?;
        assert_eq!(history.messages.len(), 1);
        assert_eq!(history.messages[0].text, "new");
        assert_eq!(history.approvals[0].request_id, "q");
        Ok(())
    }

    #[test]
    fn completed_turn_item_does_not_duplicate_the_final_message() -> Result<()> {
        let mut data = snapshot();
        data["messages"][0]["streaming"] = json!(false);
        data["turnItems"][0]["streaming"] = json!(false);
        let history = History::decode(data)?;
        assert_eq!(history.messages.len(), 1);
        assert!(!history.messages[0].streaming);
        Ok(())
    }

    #[test]
    fn malformed_approval_is_not_silently_ignored() {
        let mut data = snapshot();
        data["turnItems"][1]["requestId"] = Value::Null;
        assert!(History::decode(data).is_err());
    }
}
