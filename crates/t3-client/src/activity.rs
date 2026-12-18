//! Work reported by T3. Only explicitly displayable turn types enter the transcript.
use crate::Client;
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, from_value, json};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Activity {
    pub id: String,
    pub run_id: Option<String>,
    pub ordinal: u64,
    pub status: String,
    pub title: Option<String>,
    #[serde(flatten)]
    pub detail: Detail,
}

#[derive(Debug, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum Detail {
    Reasoning {
        text: String,
    },
    CommandExecution {
        input: String,
        output: Option<String>,
        exit_code: Option<i32>,
        #[serde(default)]
        output_omitted: bool,
        #[serde(default)]
        output_indicates_failure: bool,
    },
    DynamicTool {
        tool_name: Option<String>,
        input: Value,
        output: Option<Value>,
        #[serde(default)]
        output_omitted: bool,
    },
    FileSearch {
        pattern: Option<String>,
        results: Option<Value>,
    },
    WebSearch {
        patterns: Option<Vec<String>>,
        results: Option<Value>,
    },
    FileChange {
        file_name: String,
        additions: Option<u64>,
        deletions: Option<u64>,
        diff_str: Option<String>,
        old_str: Option<String>,
        new_str: Option<String>,
        operation: Option<String>,
        changes: Option<Vec<FileChange>>,
    },
    #[serde(skip)]
    Checkpoint {
        turn: u64,
        files: Vec<FileStat>,
    },
}

#[derive(Debug, Deserialize)]
pub struct FileChange {
    pub path: String,
    pub operation: String,
}

#[derive(Debug, Deserialize)]
pub struct FileStat {
    pub path: String,
    pub additions: u64,
    pub deletions: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Checkpoint {
    id: String,
    run_id: Option<String>,
    app_run_ordinal: Option<u64>,
    status: String,
    files: Vec<FileStat>,
}

impl Checkpoint {
    pub(crate) fn activity(self) -> Option<Activity> {
        let turn = self.app_run_ordinal?;
        if turn == 0 || self.status != "ready" || self.files.is_empty() {
            return None;
        }
        Some(Activity {
            id: self.id,
            run_id: self.run_id,
            ordinal: u64::MAX,
            status: "completed".into(),
            title: None,
            detail: Detail::Checkpoint {
                turn,
                files: self.files,
            },
        })
    }
}

pub fn display_text(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        _ => serde_json::to_string_pretty(value).unwrap_or_default(),
    }
}

impl Client {
    pub async fn tool_output(&self, thread: &str, item: &str) -> Result<String> {
        let mut req = self.0.request(
            "orchestration.getTurnItem",
            json!({"threadId":thread,"itemId":item}),
        )?;
        let mut result = req.first().await?;
        let activity: Activity =
            from_value(result["item"].take()).context("Tool details unavailable")?;
        match activity.detail {
            Detail::CommandExecution {
                output: Some(s), ..
            } => Ok(s),
            Detail::DynamicTool {
                output: Some(v), ..
            } => Ok(display_text(&v)),
            _ => anyhow::bail!("No recorded tool output"),
        }
    }

    pub async fn turn_diff(&self, thread: &str, turn: u64) -> Result<String> {
        ensure!(turn > 0, "Missing turn number");
        let mut req = self.0.request(
            "orchestration.getTurnDiff",
            json!({
                "threadId":thread,"fromTurnCount":turn-1,"toTurnCount":turn
            }),
        )?;
        let result = req.first().await?;
        let mut diff = result["diff"]
            .as_str()
            .context("Missing T3 patch")?
            .to_owned();
        if let Some(repos) = result["repositories"].as_array() {
            for repo in repos {
                if let (Some(name), Some(patch)) = (repo["name"].as_str(), repo["diff"].as_str()) {
                    diff.push_str(&format!("\nRepository: {name}\n{patch}"));
                }
            }
        }
        Ok(diff)
    }
}
