//! T3 mode runs a single connection off the ZGX UI thread. Only the built-in
//! T3 screen receives these actions. No Zeron engine or plugin host is started.
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value as Json, json};
use std::{collections::HashMap, env, path::PathBuf, time::Duration};
use tokio::sync::{mpsc, oneshot};
use zeron_t3_client::{
    Access, Approval, Client, Decision, Event, History, Message, Provider, Request, Run, Selection, Subscription, Workspace,
};
use zgx_desktop::WindowContext;
use zgx_script::{ScriptHost, Value};

use crate::plugins::json_value;

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "lowercase")]
enum Action {
    Send {
        project: String,
        thread: Option<String>,
        text: String,
        model: Selection,
        queue: bool,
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
    Refresh,
    Call(Action, oneshot::Sender<Result<Json>>),
}

enum Update {
    State(&'static str, Json),
    History(String, Vec<Message>),
    Message(String, Message),
}

pub fn install(cx: &mut WindowContext, host: &ScriptHost) {
    let (tx, rx) = mpsc::channel(32);
    let (out, mut updates) = mpsc::channel(64);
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
        let mut indices = HashMap::new();
        let mut prompt = None;
        while let Some(update) = updates.recv().await {
            match update {
                Update::State(key, data) => {
                    if key == "chat" {
                        let next = data["prompt"].as_str().map(str::to_owned);
                        if prompt != next {
                            prompt = next;
                            let mut rows = messages.with_untracked(|v| v.list().to_vec());
                            mark_waiting(rows.last_mut(), prompt.as_deref());
                            messages.set(Value::List(rows.into()));
                        }
                    }
                    if let Some((_, state)) = states.iter().find(|(name, _)| *name == key) {
                        state.set(json_value(&data));
                    }
                }
                Update::History(id, rows) => {
                    current = id;
                    indices.clear();
                    let list = rows
                        .into_iter()
                        .enumerate()
                        .map(|(i, m)| {
                            let value = message_value(&m);
                            indices.insert(m.id, i);
                            value
                        })
                        .collect();
                    messages.set(Value::List(list));
                }
                Update::Message(id, m) if id == current => {
                    let mut rows = messages.with_untracked(|v| v.list().to_vec());
                    let value = message_value(&m);
                    if let Some(index) = indices.get(&m.id) {
                        rows[*index] = value;
                    } else {
                        mark_waiting(rows.last_mut(), None);
                        indices.insert(m.id, rows.len());
                        rows.push(value);
                    }
                    mark_waiting(rows.last_mut(), prompt.as_deref());
                    messages.set(Value::List(rows.into()));
                }
                _ => {}
            }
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

fn message_value(m: &Message) -> Value {
    Value::record([
        ("id", Value::from(m.id.as_str())),
        ("role", Value::from(m.role.as_str())),
        ("text", Value::from(m.text.as_str())),
        ("streaming", Value::Bool(m.streaming)),
    ])
}

type Output = mpsc::Sender<Update>;

async fn publish(out: &Output, name: &'static str, data: Json) -> Result<()> {
    out.send(Update::State(name, data))
        .await
        .map_err(|_| anyhow::anyhow!("window closed"))
}

async fn supervise(mut input: mpsc::Receiver<Input>, out: Output) {
    let mut selected = String::new();
    while !out.is_closed() {
        let _ = publish(&out, "connection", json!({"connecting":true})).await;
        let started = std::time::Instant::now();
        match session(&mut input, &out, &mut selected).await {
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
                        Some(Input::Call(_, reply)) => {
                            let _ = reply.send(Err(anyhow::anyhow!("Reconnect to T3 first")));
                        }
                    }
                }
            }
        }
    }
}

async fn session(input: &mut mpsc::Receiver<Input>, out: &Output, selected: &mut String) -> Result<()> {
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
                Some(Input::Call(action, reply)) => {
                    let result = dispatch(&client, active.as_ref(), action).await;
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
                    Event::Message(m) => {
                        out.send(Update::Message(selected.clone(), m)).await
                            .map_err(|_| anyhow::anyhow!("window closed"))?;
                        continue;
                    }
                    Event::Run(r) => chat.run(r),
                    Event::Request(r) => chat.request(r),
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
                json!({"id":p.id,"name":p.title,"path":p.workspace_root,"sessions":sessions,
            "here":here.is_some_and(|v|v.id==p.id),"model":p.default_model_selection})
            })
            .collect(),
    )
}

fn catalog(providers: Vec<Provider>) -> Json {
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
    json!({"harnesses":harnesses,"models":models})
}

struct Chat {
    id: String,
    events: Subscription,
    model: Selection,
    active: Option<String>,
    prompt: Option<String>,
    failed: bool,
    pending: Vec<String>,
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
        self.pending.retain(|id| *id != request.id);
        if request.status == "pending" {
            self.pending.push(request.id);
        }
    }

    async fn publish(&self, out: &Output) -> Result<()> {
        let approval = self.pending.iter().find_map(|id| self.approvals.get(id)).map(|a| {
            json!({"id":a.request_id,"title":format!("Approve {}?",a.request_kind),
                "command":a.prompt,"detail":a.reason})
        });
        publish(
            out,
            "chat",
            json!({"id":self.id,"model":self.model,"run":self.active,"prompt":self.prompt,"approval":approval,
            "pending":!self.pending.is_empty(),"failed":self.failed}),
        )
        .await
    }
}

async fn open(client: &Client, out: &Output, id: &str) -> Result<Option<Chat>> {
    publish(out, "chat", Json::Null).await?;
    if id.is_empty() {
        out.send(Update::History(String::new(), vec![]))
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
        approvals: approvals.into_iter().map(|a| (a.request_id.clone(), a)).collect(),
    };
    for run in runs {
        chat.run(run);
    }
    for request in runtime_requests {
        chat.request(request);
    }
    out.send(Update::History(id.to_owned(), messages))
        .await
        .map_err(|_| anyhow::anyhow!("window closed"))?;
    chat.publish(out).await?;
    Ok(Some(chat))
}

async fn dispatch(client: &Client, active: Option<&Chat>, action: Action) -> Result<Json> {
    let current = |id: &str| {
        active
            .filter(|chat| chat.id == id)
            .context("Open this thread again before continuing")
    };
    match action {
        Action::Send {
            project,
            thread,
            text,
            model,
            queue,
        } => {
            ensure!(!text.trim().is_empty(), "Write a message first");
            if let Some(id) = thread {
                let chat = current(&id)?;
                ensure!(
                    queue == chat.active.is_some(),
                    "Thread activity changed. Check the conversation and send again."
                );
                let changed = (model != chat.model).then_some(&model);
                client.send_with(&id, &text, changed, queue).await?;
                return Ok(json!({"id":id}));
            }
            let title: String = text.trim().lines().next().unwrap().chars().take(80).collect();
            let id = client
                .create_thread(&project, &title, &model.instance_id, &model.model)
                .await?;
            let error = client.send(&id, &text).await.err().map(|e| e.to_string());
            return Ok(json!({"id":id,"error":error}));
        }
        Action::Stop { thread, run } => {
            ensure!(current(&thread)?.active.as_ref() == Some(&run), "This run has ended");
            client.interrupt(&thread, &run).await?;
        }
        Action::Respond { thread, request, accept } => {
            let chat = current(&thread)?;
            if !chat.pending.contains(&request) || !chat.approvals.contains_key(&request) {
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
mod tests {
    use super::*;
    use std::{cell::RefCell, rc::Rc};
    use zgx_script::testing::TestApp;

    #[test]
    fn native_composer_moves_with_navigation_and_preserves_unsent_text() {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let mut app = TestApp::new(|runtime| {
            let entry = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("ui/t3.luau");
            let host =
                crate::plugins::lend_design_system(ScriptHost::new(runtime, &entry).limits(crate::script_limits()), &entry);
            host.shared("t3.connection", json_value(&json!({"ready":true})));
            host.shared(
                "t3.projects",
                json_value(&json!([{
                    "id":"p", "name":"Project", "path":"/project", "here":true,
                    "sessions":[{"id":"a","title":"Test chat","mode":"approval-required"}]
                }])),
            );
            host.shared(
                "t3.catalog",
                json_value(&json!({
                    "models":[{"value":"codex/model","slug":"model","label":"Model","harness":"codex"}],
                    "harnesses":[{"id":"codex","label":"Codex","mark":"openai"}]
                })),
            );
            host.action("t3.open", |_| {});
            host.action("t3.refresh", |_| {});
            let calls = calls.clone();
            host.async_action("t3.command", move |v| {
                calls.borrow_mut().push(serde_json::from_str::<Json>(&v.to_json()).unwrap());
                async { Ok(Value::Nil) }
            });
            host
        });
        app.ui.scene.borrow_mut().resize(1200., 800.);
        app.frames(45);
        assert_eq!(app.error(), None);
        let editor = app.find("role:textbox").unwrap();
        let center = app.ui.scene.borrow().transformed_bounds(editor);
        assert!(center.y > 200. && center.y < 500., "{center:?}");
        app.fill("role:textbox", "unfinished");
        app.click("role:button \"Test chat\"");
        app.host.shared("t3.chat", Value::Nil).set(json_value(&json!({
            "id":"a","model":{"instanceId":"codex","model":"model"}
        })));
        app.frames(45);
        assert_eq!(app.error(), None);
        assert_eq!(app.find("role:textbox"), Some(editor));
        let dock = app.ui.scene.borrow().transformed_bounds(editor);
        assert!(dock.y > 600., "{dock:?}");
        app.fill("role:textbox", "hello");
        app.click("role:button \"Send message\"");
        app.frames(5);
        assert_eq!(
            &*calls.borrow(),
            &[json!({"op":"send","thread":"a","project":"p","text":"hello",
            "model":{"instanceId":"codex","model":"model"},"queue":false})]
        );
        let chat = app.host.shared("t3.chat", Value::Nil);
        chat.set(json_value(&json!({
            "id":"a","model":{"instanceId":"codex","model":"model"},"run":"run1",
            "approval":{"id":"req","title":"Approve command?","command":"echo test"}
        })));
        app.frames(30);
        app.click("role:button \"Deny\"");
        app.frames(5);
        assert_eq!(
            calls.borrow()[1],
            json!({"op":"respond","thread":"a","request":"req","accept":false})
        );
        chat.set(json_value(&json!({
            "id":"a","model":{"instanceId":"codex","model":"model"},"run":"run1"
        })));
        app.frames(30);
        app.fill("role:textbox", "follow up");
        app.click("role:button \"Queue message\"");
        app.frames(15);
        assert_eq!(calls.borrow()[2]["queue"], true);
        app.click("role:button \"Stop\"");
        app.frames(5);
        assert_eq!(calls.borrow()[3], json!({"op":"stop","thread":"a","run":"run1"}));
        app.click("role:button \"New chat\"");
        app.frames(45);
        assert_eq!(
            app.ui.editor_within(editor).unwrap().editor.borrow().text().as_ref(),
            "unfinished"
        );
        assert_eq!(app.error(), None);
    }
}
