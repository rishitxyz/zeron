//! T3 mode runs a single connection off the ZGX UI thread. Only the built-in
//! T3 screen receives these actions. No Zeron engine or plugin host is started.
mod activity;
mod assets;
mod transcript;
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value as Json, json};
use std::{
    collections::{HashMap, HashSet},
    env,
    path::PathBuf,
    time::Duration,
};
use tokio::sync::{mpsc, oneshot};
use zeron_t3_client::{
    Access, Activity, Approval, Client, Decision, Event, History, InputRequest, Message, Provider, Request, Run, Selection,
    Subscription, Workspace,
};
use zgx_desktop::WindowContext;
use zgx_script::{ScriptHost, Value};

use crate::plugins::json_value;

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "lowercase")]
enum Action {
    AddProject {
        path: PathBuf,
    },
    RenameProject {
        project: String,
        title: String,
    },
    ProjectModel {
        project: String,
        model: Option<Selection>,
    },
    ArchiveProject {
        project: String,
        archived: bool,
    },
    Rename {
        thread: String,
        title: String,
    },
    Archive {
        thread: String,
        archived: bool,
    },
    Archived,
    Answer {
        thread: String,
        request: String,
        answers: serde_json::Map<String, Json>,
    },
    Send {
        project: String,
        thread: Option<String>,
        text: String,
        model: Selection,
        queue: bool,
        #[serde(default)]
        files: Vec<PathBuf>,
    },
    Stop {
        thread: String,
        run: String,
    },
    Respond {
        thread: String,
        request: String,
        accept: bool,
    },
}

enum Input {
    Open(String),
    Read(assets::Read, oneshot::Sender<Result<String>>),
    Refresh,
    Call(Action, oneshot::Sender<Result<Json>>),
}

enum Update {
    State(&'static str, Json),
    History(String, Vec<Message>, Vec<Activity>, HashSet<String>),
    DiffReady(String, String),
    Activity(String, Box<Activity>),
    Message(String, Message),
}

pub fn install(cx: &mut WindowContext, host: &ScriptHost) {
    let (tx, rx) = mpsc::channel(32);
    let (out, mut updates) = mpsc::channel(64);
    assets::install(host, tx.clone());
    let dialogs = cx.dialogs.clone();
    host.async_action("t3.folder", move |_| {
        let dialogs = dialogs.clone();
        async move {
            let folder = dialogs
                .open_folder(zgx_desktop::FileDialogOptions::new("Add project to T3"))
                .await
                .map_err(|e| e.to_string())?;
            Ok(folder.map_or(Value::Nil, |path| Value::from(path.to_string_lossy().as_ref())))
        }
    });
    let open = tx.clone();
    host.action("t3.open", move |id| {
        let _ = open.try_send(Input::Open(crate::auth::text(&id)));
    });
    let refresh = tx.clone();
    host.action("t3.refresh", move |_| {
        let _ = refresh.try_send(Input::Refresh);
    });
    host.async_action("t3.command", move |arg| {
        let tx = tx.clone();
        async move {
            let action = serde_json::from_str(&arg.to_json()).map_err(|e| e.to_string())?;
            let (reply, answer) = oneshot::channel();
            tx.send(Input::Call(action, reply)).await.map_err(|_| "T3 disconnected")?;
            let response = answer.await.map_err(|_| "T3 disconnected")?.map_err(|e| e.to_string())?;
            Ok(json_value(&response))
        }
    });
    let states = ["connection", "projects", "catalog", "chat"].map(|key| (key, host.shared(&format!("t3.{key}"), Value::Nil)));
    let messages = host.shared("t3.messages", Value::List(Default::default()));
    cx.tasks.spawn(async move {
        let mut current = String::new();
        let mut transcript = transcript::Transcript::default();
        while let Some(update) = updates.recv().await {
            match update {
                Update::State(key, data) => {
                    if let Some((_, state)) = states.iter().find(|(name, _)| *name == key) {
                        state.set(json_value(&data));
                    }
                    if key != "chat" {
                        continue;
                    }
                    transcript.state(&data);
                }
                Update::History(id, rows, work, diff_runs) => {
                    current = id.clone();
                    transcript = transcript::Transcript::history(id, rows, work, diff_runs);
                }
                Update::DiffReady(id, run) if id == current => transcript.diff_ready(run),
                Update::Message(id, m) if id == current => transcript.message(m),
                Update::Activity(id, a) if id == current => transcript.tool(*a),
                _ => continue,
            }
            messages.set(transcript.value());
        }
    });
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("T3 runtime");
        runtime.block_on(supervise(rx, out));
    });
}

// Zeron shows its working animation below the prompt until a reply arrives.
fn mark_waiting(last: Option<&mut Value>, prompt: Option<&str>) {
    let Some(row) = last else { return };
    let Some(Value::Str(id)) = row.field("id") else { return };
    let waiting = Some(id.as_ref()) == prompt;
    if waiting != row.field("waiting").is_some()
        && let Value::Map(fields) = row
    {
        let mut next = fields.to_vec();
        next.retain(|(k, _)| k.as_ref() != "waiting");
        if waiting {
            next.push(("waiting".into(), Value::from("working")));
        }
        *row = Value::record(next);
    }
}

type Output = mpsc::Sender<Update>;

async fn publish(out: &Output, name: &'static str, data: Json) -> Result<()> {
    out.send(Update::State(name, data))
        .await
        .map_err(|_| anyhow::anyhow!("window closed"))
}

async fn supervise(mut input: mpsc::Receiver<Input>, out: Output) {
    let mut selected = String::new();
    let cache = tempfile::tempdir().ok().map(std::sync::Arc::new);
    while !out.is_closed() {
        let _ = publish(&out, "connection", json!({"connecting":true})).await;
        let started = std::time::Instant::now();
        match session(&mut input, &out, &mut selected, &cache).await {
            Ok(()) if input.is_closed() => break,
            Ok(()) => continue,
            // A short-lived session can expire while a conversation is open.
            // Re-subscribe once after a healthy connection. Never replay a command.
            Err(_) if started.elapsed() >= Duration::from_secs(30) => continue,
            Err(error) => {
                let _ = publish(&out, "connection", json!({"error":error.to_string()})).await;
                loop {
                    match input.recv().await {
                        None => return,
                        Some(Input::Refresh) => break,
                        Some(Input::Open(id)) => selected = id,
                        Some(Input::Read(_, reply)) => {
                            let _ = reply.send(Err(anyhow::anyhow!("Reconnect to T3 first")));
                        }
                        Some(Input::Call(_, reply)) => {
                            let _ = reply.send(Err(anyhow::anyhow!("Reconnect to T3 first")));
                        }
                    }
                }
            }
        }
    }
}

async fn session(
    input: &mut mpsc::Receiver<Input>,
    out: &Output,
    selected: &mut String,
    cache: &Option<std::sync::Arc<tempfile::TempDir>>,
) -> Result<()> {
    let base = env::var_os("T3CODE_HOME")
        .map(PathBuf::from)
        .or_else(|| env::home_dir().map(|home| home.join(".t3")))
        .context("Set T3CODE_HOME to the T3 data directory")?;
    let client = Client::local(base, Access::Operate).await?;
    let (mut workspace, mut shell) = client.watch_workspace().await?;
    publish(out, "projects", projects(&workspace)).await?;
    let (providers, mut config) = client.watch_providers().await?;
    publish(out, "catalog", catalog(providers)).await?;
    let mut active = open(&client, out, selected).await?;
    publish(out, "connection", json!({"ready":true})).await?;
    let mut dirty = false;
    let mut redraw = tokio::time::interval(Duration::from_millis(200));
    loop {
        tokio::select! {
            next = input.recv() => match next {
                None | Some(Input::Refresh) => return Ok(()),
                Some(Input::Open(id)) => {
                    *selected = id;
                    active = open(&client, out, selected).await?;
                }
                Some(Input::Read(read, reply)) => {
                    let client = client.clone();
                    let cache = cache.clone();
                    tokio::spawn(async move {
                        let _ = reply.send(read.load(client, cache).await);
                    });
                }
                Some(Input::Call(action, reply)) => {
                    let result = dispatch(&client, &workspace, active.as_ref(), action).await;
                    let _ = reply.send(result);
                }
            },
            providers = config.next() => {
                publish(out, "catalog", catalog(providers?)).await?;
            }
            updated = shell.update(&mut workspace) => {
                updated?;
                dirty = true;
            }
            _ = redraw.tick(), if dirty => {
                publish(out, "projects", projects(&workspace)).await?;
                dirty = false;
            }
            event = async { active.as_mut().unwrap().events.next().await }, if active.is_some() => {
                let chat = active.as_mut().unwrap();
                match event? {
                    Event::Activity(a) => {
                        out.send(Update::Activity(selected.clone(), a)).await
                            .map_err(|_| anyhow::anyhow!("window closed"))?;
                        continue;
                    }
                    Event::Message(m) => {
                        out.send(Update::Message(selected.clone(), m)).await
                            .map_err(|_| anyhow::anyhow!("window closed"))?;
                        continue;
                    }
                    Event::Run(r) => {
                        if supports_diff(&r) {
                            out.send(Update::DiffReady(selected.clone(), r.id.clone())).await
                                .map_err(|_| anyhow::anyhow!("window closed"))?;
                        }
                        chat.run(r);
                    }
                    Event::Request(r) => chat.request(r),
                    Event::Input(i) => {
                        chat.inputs.insert(i.request_id.clone(), i);
                    }
                    Event::Approval(a) => {
                        chat.approvals.insert(a.request_id.clone(), a);
                    }
                    Event::ModelChanged(model) => chat.model = model,
                }
                chat.publish(out).await?;
            }
        }
    }
}

fn projects(workspace: &Workspace) -> Json {
    let mut grouped = HashMap::<_, Vec<_>>::new();
    for t in &workspace.threads {
        let time = chrono::DateTime::parse_from_rfc3339(&t.updated_at)
            .ok()
            .map(|t| t.timestamp());
        let status = match t.status.as_deref() {
            _ if let Some(request) = &t.pending_runtime_request => {
                Some(if request.kind == "user_input" { "input" } else { "approval" })
            }
            Some("failed") => Some("failed"),
            Some("waiting") => Some("waiting"),
            _ if t.active_run_id.is_some() => Some("working"),
            _ => None,
        };
        grouped.entry(&t.project_id).or_default().push(json!({
            "id":t.id,"title":t.title,"time":time,"status":status,"branch":t.branch,
            "model":t.model_selection,"mode":t.runtime_mode,"error":t.last_error,"worktree":t.worktree_path.is_some()
        }));
    }
    let cwd = env::current_dir().ok();
    let here = cwd.as_ref().and_then(|dir| {
        workspace
            .projects
            .iter()
            .filter(|p| dir.starts_with(&p.workspace_root))
            .max_by_key(|p| p.workspace_root.len())
    });
    Json::Array(
        workspace
            .projects
            .iter()
            .map(|p| {
                let mut sessions = grouped.remove(&p.id).unwrap_or_default();
                sessions.sort_by_key(|s| std::cmp::Reverse(s["time"].as_i64()));
                json!({"id":p.id,"name":p.title,"path":p.workspace_root,"sessions":sessions,"archived":p.archived_at.is_some(),
            "here":here.is_some_and(|v|v.id==p.id),"model":p.default_model_selection})
            })
            .collect(),
    )
}

fn catalog(providers: Vec<Provider>) -> Json {
    let statuses: Vec<_> = providers
        .iter()
        .map(|p| {
            json!({
                "label":p.display_name.as_ref().unwrap_or(&p.instance_id),
                "status": if !p.enabled {"disabled"} else if !p.installed {"not installed"} else {p.status.as_str()}
            })
        })
        .collect();
    let mut harnesses = Vec::new();
    let mut models = Vec::new();
    for p in providers
        .into_iter()
        .filter(|p| p.enabled && p.installed && p.status != "error" && !p.models.is_empty())
    {
        let mark = match p.driver.as_str() {
            "codex" => "openai",
            "claudeAgent" => "claude",
            other => other,
        };
        harnesses.push(json!({"id":p.instance_id,"mark":mark,"label":p.display_name.as_ref().unwrap_or(&p.instance_id)}));
        for m in p.models {
            models.push(json!({"value":format!("{}/{}",p.instance_id,m.slug),"label":m.name,
                "harness":p.instance_id,"default":m.is_default,"slug":m.slug}));
        }
    }
    json!({"harnesses":harnesses,"models":models,"providers":statuses})
}

struct Chat {
    id: String,
    events: Subscription,
    model: Selection,
    active: Option<String>,
    prompt: Option<String>,
    failed: bool,
    pending: Vec<Request>,
    inputs: HashMap<String, InputRequest>,
    approvals: HashMap<String, Approval>,
}

impl Chat {
    fn run(&mut self, run: Run) {
        match run.status.as_str() {
            "preparing" | "starting" | "running" | "waiting" => {
                self.active = Some(run.id);
                self.prompt = Some(run.user_message_id);
                self.failed = false;
            }
            "queued" => {}
            _ if self.active.as_ref().is_none_or(|id| *id == run.id) => {
                self.active = None;
                self.prompt = None;
                self.failed = run.status == "failed";
            }
            _ => {}
        }
    }

    fn request(&mut self, request: Request) {
        self.pending.retain(|r| r.id != request.id);
        if request.status == "pending" {
            self.pending.push(request);
        }
    }

    fn input(&self) -> Option<&InputRequest> {
        self.pending
            .iter()
            .filter(|r| r.kind == "user_input" && r.capability.as_ref().is_none_or(|c| c.kind != "not_resumable"))
            .find_map(|r| self.inputs.get(&r.id).filter(|i| !i.questions.is_empty()))
    }

    async fn publish(&self, out: &Output) -> Result<()> {
        let approval = self.pending.iter().find_map(|r| self.approvals.get(&r.id)).map(|a| {
            json!({"id":a.request_id,"title":format!("Approve {}?",a.request_kind),
                "command":a.prompt,"detail":a.reason})
        });
        publish(
            out,
            "chat",
            json!({"id":self.id,"model":self.model,"run":self.active,"prompt":self.prompt,"approval":approval,
            "input":if approval.is_none() {self.input()} else {None}, "pending":!self.pending.is_empty(),"failed":self.failed}),
        )
        .await
    }
}

// T3 can retain stats for failed runs, but getTurnDiff excludes them.
fn supports_diff(run: &Run) -> bool {
    matches!(run.status.as_str(), "completed" | "interrupted" | "cancelled")
}

async fn open(client: &Client, out: &Output, id: &str) -> Result<Option<Chat>> {
    publish(out, "chat", Json::Null).await?;
    if id.is_empty() {
        out.send(Update::History(String::new(), vec![], vec![], HashSet::new()))
            .await
            .map_err(|_| anyhow::anyhow!("window closed"))?;
        return Ok(None);
    }
    let (
        History {
            thread,
            messages,
            runs,
            runtime_requests,
            approvals,
            inputs,
            activities,
        },
        events,
    ) = match client.watch_thread(id).await {
        Ok(result) => result,
        Err(error) => {
            publish(out, "chat", json!({"id":id,"error":error.to_string()})).await?;
            return Ok(None);
        }
    };
    let mut chat = Chat {
        id: thread.id,
        events,
        model: thread.model_selection,
        active: None,
        prompt: None,
        failed: false,
        pending: vec![],
        inputs: inputs.into_iter().map(|i| (i.request_id.clone(), i)).collect(),
        approvals: approvals.into_iter().map(|a| (a.request_id.clone(), a)).collect(),
    };
    let diff_runs = runs.iter().filter(|r| supports_diff(r)).map(|r| r.id.clone()).collect();
    for run in runs {
        chat.run(run);
    }
    for request in runtime_requests {
        chat.request(request);
    }
    out.send(Update::History(id.to_owned(), messages, activities, diff_runs))
        .await
        .map_err(|_| anyhow::anyhow!("window closed"))?;
    chat.publish(out).await?;
    Ok(Some(chat))
}

async fn dispatch(client: &Client, workspace: &Workspace, active: Option<&Chat>, action: Action) -> Result<Json> {
    let current = |id: &str| {
        active
            .filter(|chat| chat.id == id)
            .context("Open this thread again before continuing")
    };
    match action {
        Action::AddProject { path } => {
            let root = tokio::fs::canonicalize(path).await.context("Cannot open that folder")?;
            if let Some(p) = workspace
                .projects
                .iter()
                .find(|p| root == std::path::Path::new(&p.workspace_root))
            {
                ensure!(p.archived_at.is_none(), "Restore this project from the archive first");
                return Ok(json!({"id":p.id}));
            }
            let project = client.add_project(&root).await?;
            return Ok(json!({"id":project.id}));
        }
        Action::RenameProject { project, title } => {
            client.rename_project(&project, &title).await?;
        }
        Action::ProjectModel { project, model } => {
            client.set_project_model(&project, model.as_ref()).await?;
        }
        Action::ArchiveProject { project, archived } => {
            client.archive_project(&project, archived).await?;
        }
        Action::Rename { thread, title } => client.rename_thread(&thread, &title).await?,
        Action::Archive { thread, archived } => {
            if archived && let Some(t) = workspace.threads.iter().find(|t| t.id == thread) {
                ensure!(
                    t.active_run_id.is_none() && t.pending_runtime_request.is_none(),
                    "Finish the current run before archiving this chat"
                );
            }
            client.archive_thread(&thread, archived).await?;
        }
        Action::Archived => {
            let mut chats = client.archived_threads().await?;
            chats.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
            let list: Vec<_> = chats
                .into_iter()
                .map(|t| json!({"id":t.id,"title":t.title,"project":t.project_id}))
                .collect();
            return Ok(json!({"chats":list}));
        }
        Action::Answer {
            thread,
            request,
            answers,
        } => {
            let input = current(&thread)?
                .input()
                .filter(|i| i.request_id == request)
                .context("This question is no longer pending")?;
            client.answer(&thread, input, &answers).await?;
        }
        Action::Send {
            project,
            thread,
            text,
            model,
            queue,
            files,
        } => {
            ensure!(
                !text.trim().is_empty() || !files.is_empty(),
                "Write a message or attach a file first"
            );
            if let Some(id) = thread {
                let chat = current(&id)?;
                ensure!(
                    queue == chat.active.is_some(),
                    "Thread activity changed. Check the conversation and send again."
                );
                let changed = (model != chat.model).then_some(&model);
                let attachments = client.upload_files(&files).await?;
                client.send_attached(&id, &text, changed, queue, &attachments).await?;
                return Ok(json!({"id":id}));
            }
            let attachments = client.upload_files(&files).await?;
            let title: String = text
                .trim()
                .lines()
                .next()
                .or_else(|| attachments.first().map(|f| f.name.as_str()))
                .unwrap_or("New chat")
                .chars()
                .take(80)
                .collect();
            let id = client
                .create_thread(&project, &title, &model.instance_id, &model.model)
                .await?;
            let error = client
                .send_attached(&id, &text, None, false, &attachments)
                .await
                .err()
                .map(|e| e.to_string());
            return Ok(json!({"id":id,"error":error}));
        }
        Action::Stop { thread, run } => {
            ensure!(current(&thread)?.active.as_ref() == Some(&run), "This run has ended");
            client.interrupt(&thread, &run).await?;
        }
        Action::Respond { thread, request, accept } => {
            let chat = current(&thread)?;
            if !chat.pending.iter().any(|r| r.id == request) || !chat.approvals.contains_key(&request) {
                bail!("This approval is no longer pending");
            }
            client
                .respond(&thread, &request, if accept { Decision::Accept } else { Decision::Decline })
                .await?;
        }
    }
    Ok(Json::Null)
}

#[cfg(test)]
mod tests;
