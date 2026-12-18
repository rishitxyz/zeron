use super::{Json, Value, activity, json, json_value, mark_waiting};
use std::collections::{HashMap, HashSet};
use zeron_t3_client::{Activity, Detail, Message};

// T3 publishes prose and tool updates separately. One stable Zeron reply per
// run keeps the scroll position and disclosure state while either is changing.
#[derive(Default)]
pub struct Transcript {
    rows: Vec<Value>,
    indices: HashMap<String, usize>,
    replies: HashMap<String, Reply>,
    thread: String,
    diff_runs: HashSet<String>,
    active: Option<String>,
    prompt: Option<String>,
}

#[derive(Default)]
struct Reply {
    parts: Vec<Part>,
}

struct Part {
    id: String,
    order: u64,
    live: bool,
    body: Body,
}

enum Body {
    Message(Message),
    Tool(Value),
    Checkpoint(Value, usize),
}

impl Reply {
    fn upsert(&mut self, id: String, ordinal: Option<u64>, live: bool, body: Body) {
        if let Some(old) = self.parts.iter_mut().find(|p| p.id == id) {
            old.order = ordinal.unwrap_or(old.order);
            old.live = live;
            old.body = body;
        } else {
            // A message without an ordinal follows the latest work. The
            // checkpoint always closes the turn, even if it arrived first.
            let order = ordinal.unwrap_or_else(|| {
                self.parts
                    .iter()
                    .rev()
                    .find(|p| !matches!(p.body, Body::Checkpoint(..)))
                    .map_or(0, |p| p.order.saturating_add(1))
            });
            self.parts.push(Part { id, order, live, body });
        }
        self.parts.sort_by_key(|p| (matches!(p.body, Body::Checkpoint(..)), p.order));
    }

    fn render(&self, id: &str, active: bool, can_diff: bool) -> Value {
        let mut blocks = Vec::new();
        let mut text = Vec::new();
        let mut parts = self.parts.iter().peekable();
        while let Some(part) = parts.next() {
            match &part.body {
                Body::Checkpoint(tool, n) => {
                    let tool = match tool {
                        Value::Map(fields) if !can_diff => {
                            Value::record(fields.iter().filter(|(k, _)| k.as_ref() != "diff_ref").cloned())
                        }
                        _ => tool.clone(),
                    };
                    let summary = if *n == 1 {
                        "1 file changed".to_owned()
                    } else {
                        format!("{n} files changed")
                    };
                    blocks.push(Value::record([
                        ("kind", Value::from("tools")),
                        ("id", Value::from(part.id.as_str())),
                        ("tools", Value::List(vec![tool].into())),
                        ("summary", Value::from(summary.as_str())),
                    ]));
                }
                Body::Tool(tool) => {
                    let mut tools = vec![tool.clone()];
                    let mut live = part.live;
                    while let Some(next) = parts.next_if(|p| matches!(p.body, Body::Tool(_))) {
                        if let Body::Tool(v) = &next.body {
                            tools.push(v.clone());
                        }
                        live |= next.live;
                    }
                    blocks.push(Value::record([
                        ("kind", Value::from("tools")),
                        ("id", Value::from(part.id.as_str())),
                        ("tools", Value::List(tools.into())),
                        ("live", Value::Bool(active && live)),
                    ]));
                }
                Body::Message(m) => {
                    if !m.text.is_empty() {
                        text.push(m.text.as_str());
                        blocks.push(Value::record([
                            ("kind", Value::from("text")),
                            ("id", Value::from(m.id.as_str())),
                            ("text", Value::from(m.text.as_str())),
                        ]));
                    }
                    let mut images = Vec::new();
                    for file in &m.attachments {
                        if file.kind == "image" {
                            images.push(json!({"id":file.id,"name":file.name,"path":file.id}));
                        } else {
                            blocks.push(json_value(
                                &json!({"id":file.id,"kind":"text","text":format!("File · {}",file.name)}),
                            ));
                        }
                    }
                    if !images.is_empty() {
                        blocks.push(json_value(
                            &json!({"id":format!("images:{}",m.id),"kind":"images","images":images}),
                        ));
                    }
                }
            }
        }
        Value::record([
            ("id", Value::from(id)),
            ("role", Value::from("assistant")),
            ("text", Value::from(text.join("\n\n").as_str())),
            ("blocks", Value::List(blocks.into())),
            ("streaming", Value::Bool(active)),
        ])
    }
}

impl Transcript {
    pub fn history(thread: String, messages: Vec<Message>, work: Vec<Activity>, diff_runs: HashSet<String>) -> Self {
        let mut this = Self {
            thread,
            diff_runs,
            ..Default::default()
        };
        let order: Vec<_> = work.into_iter().map(|item| this.add_tool(item)).collect();
        for m in messages {
            if m.role == "user" {
                let run = m.run_id.clone();
                this.message(m);
                if let Some(run) = run
                    && this.replies.contains_key(&run)
                {
                    this.reserve(&run);
                }
            } else {
                this.add_message(m);
            }
        }
        for run in order {
            if !this.indices.contains_key(&run) {
                this.reserve(&run);
            }
        }
        for (run, reply) in &this.replies {
            this.rows[this.indices[run]] = reply.render(run, false, this.diff_runs.contains(run));
        }
        this
    }

    fn reserve(&mut self, id: &str) -> usize {
        *self.indices.entry(id.to_owned()).or_insert_with(|| {
            mark_waiting(self.rows.last_mut(), None);
            self.rows.push(Value::Nil);
            self.rows.len() - 1
        })
    }

    fn render(&mut self, run: &str) {
        if let Some(reply) = self.replies.get(run) {
            let value = reply.render(run, self.active.as_deref() == Some(run), self.diff_runs.contains(run));
            let idx = self.reserve(run);
            self.rows[idx] = value;
        }
    }

    fn add_message(&mut self, m: Message) -> String {
        let id = m
            .run_id
            .clone()
            .filter(|_| m.role == "assistant")
            .unwrap_or_else(|| m.id.clone());
        self.reserve(&id);
        self.replies
            .entry(id.clone())
            .or_default()
            .upsert(m.id.clone(), m.ordinal, m.streaming, Body::Message(m));
        id
    }

    pub fn message(&mut self, m: Message) {
        if m.role == "user" {
            let idx = self.reserve(&m.id);
            let attachments: Vec<_> = m
                .attachments
                .iter()
                .map(|a| {
                    json!({
                        "kind":if a.kind=="image" {"image"} else {"file"},"name":a.name,
                        "src":if a.kind=="image" {Some(&a.id)} else {None},
                        "meta":format!("{} B",a.size_bytes)
                    })
                })
                .collect();
            self.rows[idx] = json_value(&json!({"id":m.id,"text":m.text,"role":"user","attachments":attachments}));
        } else {
            let id = self.add_message(m);
            self.render(&id);
        }
    }

    fn add_tool(&mut self, work: Activity) -> String {
        let id = work.run_id.clone().unwrap_or_else(|| work.id.clone());
        let live = matches!(work.status.as_str(), "running" | "pending" | "waiting");
        let tool = activity::tool(&self.thread, &work, live);
        let body = match &work.detail {
            Detail::Checkpoint { files, .. } => Body::Checkpoint(tool, files.len()),
            _ => Body::Tool(tool),
        };
        self.replies
            .entry(id.clone())
            .or_default()
            .upsert(work.id, Some(work.ordinal), live, body);
        id
    }

    pub fn tool(&mut self, work: Activity) {
        let id = self.add_tool(work);
        self.render(&id);
    }

    pub fn diff_ready(&mut self, run: String) {
        if self.diff_runs.insert(run.clone()) {
            self.render(&run);
        }
    }

    pub fn state(&mut self, chat: &Json) {
        let active = chat["run"].as_str().map(str::to_owned);
        if active != self.active {
            let previous = std::mem::replace(&mut self.active, active.clone());
            for id in previous.iter().chain(active.iter()) {
                self.render(id);
            }
        }
        self.prompt = chat["prompt"].as_str().map(str::to_owned);
    }

    pub fn value(&mut self) -> Value {
        if let Some(i) = self.prompt.as_ref().and_then(|id| self.indices.get(id)) {
            let last = *i + 1 == self.rows.len();
            mark_waiting(self.rows.get_mut(*i), self.prompt.as_deref().filter(|_| last));
        } else {
            mark_waiting(self.rows.last_mut(), None);
        }
        Value::List(self.rows.clone().into())
    }
}

#[test]
fn streaming_and_replay_keep_tool_order_and_replace_partial_results() {
    let user = json!({"role":"user","id":"u","runId":"r","text":"ask","streaming":false});
    let text = json!({"role":"assistant","id":"a","runId":"r","text":"done","streaming":false,"ordinal":4});
    let tool =
        json!({"type":"command_execution","input":"pwd","id":"t","runId":"r","status":"completed","exitCode":0,"ordinal":3});
    let mut live = Transcript::default();
    live.state(&json!({"run":"r","prompt":"u"}));
    live.message(serde_json::from_value(user.clone()).unwrap());
    assert!(live.value().list()[0].field("waiting").is_some());
    let mut running = tool.clone();
    running["status"] = json!("running");
    live.tool(serde_json::from_value(running).unwrap());
    live.tool(serde_json::from_value(tool.clone()).unwrap());
    live.message(serde_json::from_value(text.clone()).unwrap());
    live.state(&Json::Null);
    let mut replay = Transcript::history(
        String::new(),
        serde_json::from_value(json!([user, text])).unwrap(),
        vec![serde_json::from_value(tool).unwrap()],
        HashSet::new(),
    );
    assert_eq!(live.value().to_json(), replay.value().to_json());
    let rows: Json = serde_json::from_str(&live.value().to_json()).unwrap();
    assert_eq!(rows[1]["blocks"][0]["tools"].as_array().unwrap().len(), 1);
    assert_eq!(rows[1]["blocks"][1]["text"], "done");
}

#[test]
fn checkpoint_stats_survive_without_a_readable_patch() {
    let mut transcript = Transcript::default();
    transcript.tool(Activity {
        id: "checkpoint".into(),
        run_id: Some("r".into()),
        ordinal: u64::MAX,
        status: "completed".into(),
        title: None,
        detail: Detail::Checkpoint {
            turn: 2,
            files: serde_json::from_value(json!([{"path":"x","additions":1,"deletions":0}])).unwrap(),
        },
    });
    // A final message can arrive without a turn-item ordinal after capture.
    transcript.message(
        serde_json::from_value(json!({
            "role":"assistant","id":"a","runId":"r","text":"done","streaming":false
        }))
        .unwrap(),
    );
    let row = |t: &mut Transcript| -> Json {
        let rows: Json = serde_json::from_str(&t.value().to_json()).unwrap();
        assert_eq!(rows[0]["blocks"][0]["text"], "done");
        rows[0]["blocks"][1]["tools"][0].clone()
    };
    assert_eq!(row(&mut transcript)["stats"][0]["path"], "x");
    assert!(row(&mut transcript).get("diff_ref").is_none());
    transcript.diff_ready("r".into());
    let reference = row(&mut transcript)["diff_ref"].clone();
    assert_eq!(serde_json::from_str::<Json>(reference.as_str().unwrap()).unwrap()["turn"], 2);
}
