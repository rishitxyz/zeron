use super::{Value, json, json_value};
use crate::tool_details;
use zeron_t3_client::{Activity, Detail, display_text};

pub fn tool(thread: &str, work: &Activity, live: bool) -> Value {
    let mut row = json!({"id":work.id, "live":live, "failed":matches!(work.status.as_str(), "failed"|"cancelled"|"interrupted")});
    let mut diff = None;
    let mut omitted = false;
    let (kind, verb) = match &work.detail {
        Detail::Reasoning { text } => {
            row["call"] = json!(text);
            ("thought", if live { "Thinking" } else { "Thought" })
        }
        Detail::CommandExecution {
            input,
            output,
            exit_code,
            output_omitted,
            output_indicates_failure,
        } => {
            row["target"] = json!(input.lines().next());
            row["call"] = json!(input);
            row["call_raw"] = json!(input);
            row["copy_command"] = json!(input);
            row["output"] = json!(output);
            row["exit_code"] = json!(exit_code);
            omitted = *output_omitted;
            if *output_indicates_failure || exit_code.is_some_and(|code| code != 0) {
                row["failed"] = json!(true);
            }
            ("exec", if live { "Running" } else { "Ran" })
        }
        Detail::DynamicTool {
            tool_name,
            input,
            output,
            output_omitted,
        } => {
            row["target"] = json!(tool_name.as_ref().or(work.title.as_ref()));
            row["call"] = json!(display_text(input));
            row["output"] = json!(output.as_ref().map(display_text));
            omitted = *output_omitted;
            ("tool", if live { "Calling" } else { "Called" })
        }
        Detail::FileSearch { pattern, results } => {
            row["target"] = json!(pattern);
            row["output"] = json!(results.as_ref().map(display_text));
            ("search", if live { "Searching" } else { "Searched" })
        }
        Detail::WebSearch { patterns, results } => {
            row["target"] = json!(patterns.as_ref().map(|p| p.join(", ")));
            row["output"] = json!(results.as_ref().map(display_text));
            ("web", if live { "Searching web" } else { "Searched web" })
        }
        Detail::FileChange {
            file_name,
            additions,
            deletions,
            diff_str,
            old_str,
            new_str,
            operation,
            changes,
        } => {
            row["target"] = json!(file_name);
            if let Some(patch) = diff_str.as_deref().filter(|s| !s.trim().is_empty()) {
                diff = Some(patch_value(file_name, patch));
            } else if new_str.is_some() || old_str.is_some() {
                diff = tool_details::diff_value(
                    &json!({"path":file_name,"oldText":old_str,"newText":new_str.as_deref().unwrap_or(""),
                    "totalAdditions":additions,"totalDeletions":deletions}),
                );
            } else if let Some(changes) = changes {
                row["output"] = json!(
                    changes
                        .iter()
                        .map(|c| format!("{} {}", c.operation, c.path))
                        .collect::<Vec<_>>()
                        .join("\n")
                );
            }
            for (name, count) in [("added", additions), ("removed", deletions)] {
                row[name] = json!(count.map(|n| n as f64).or_else(|| diff.as_ref()?.field(name)?.as_f64()));
            }
            (
                "edit",
                match (live, operation.as_deref()) {
                    (true, _) => "Editing",
                    (_, Some("create")) => "Created",
                    (_, Some("delete")) => "Deleted",
                    (_, Some("move")) => "Moved",
                    _ => "Edited",
                },
            )
        }
        Detail::Checkpoint { turn, files } => {
            row["target"] = json!(if files.len() == 1 {
                files[0].path.clone()
            } else {
                format!("{} files", files.len())
            });
            row["stats"] = json!(
                files
                    .iter()
                    .map(|f| json!({"path":f.path,"added":f.additions,"removed":f.deletions}))
                    .collect::<Vec<_>>()
            );
            row["added"] = json!(files.iter().map(|f| f.additions).sum::<u64>());
            row["removed"] = json!(files.iter().map(|f| f.deletions).sum::<u64>());
            row["diff_ref"] = json!(json!({"thread":thread,"turn":turn}).to_string());
            ("edit", "Changes in")
        }
    };
    if omitted {
        row["output_ref"] = json!(json!({"thread":thread,"item":work.id}).to_string());
    }
    row["kind"] = json!(kind);
    row["verb"] = json!(verb);
    let mut fields: Vec<_> = row
        .as_object()
        .unwrap()
        .iter()
        .filter(|(_, v)| !v.is_null())
        .map(|(k, v)| (k.as_str(), json_value(v)))
        .collect();
    if let Some(diff) = diff {
        fields.push(("diff", diff));
    }
    Value::record(fields)
}

// Preserve the server's hunk boundaries and line numbers. A file header is
// metadata, but a line starting with +++ inside a hunk is an actual addition.
pub fn patch_value(path: &str, patch: &str) -> Value {
    let mut lines = Vec::new();
    let (mut old, mut new) = (0u64, 0u64);
    let (mut plus, mut minus, mut more) = (0, 0, 0);
    let mut hunk = false;
    for line in patch.lines() {
        if line.starts_with("diff --git ") || line.starts_with("Repository: ") {
            hunk = false;
        }
        let (kind, left, right, text) = if let Some(header) = line.strip_prefix("@@ -") {
            let mut parts = header.split_whitespace();
            let start = |s: &str| s.trim_start_matches('+').split(',').next()?.parse::<u64>().ok();
            old = parts.next().and_then(start).unwrap_or(0);
            new = parts.next().and_then(start).unwrap_or(0);
            hunk = true;
            ("hunk", None, None, line)
        } else if hunk && line.starts_with('+') {
            plus += 1;
            new = new.saturating_add(1);
            ("+", None, Some(new - 1), &line[1..])
        } else if hunk && line.starts_with('-') {
            minus += 1;
            old = old.saturating_add(1);
            ("-", Some(old - 1), None, &line[1..])
        } else if hunk && line.starts_with(' ') {
            old = old.saturating_add(1);
            new = new.saturating_add(1);
            (" ", Some(old - 1), Some(new - 1), &line[1..])
        } else {
            ("hunk", None, None, line)
        };
        if lines.len() >= tool_details::DIFF_MAX_LINES {
            more += 1;
            continue;
        }
        let text: String = text.chars().take(8192).collect();
        lines.push(json!({"kind":kind,"old":left,"new":right,"text":text}));
    }
    json_value(&json!({"kind":"diff","path":path,"added":plus,"removed":minus,"lines":lines,"more":more}))
}

#[test]
fn patch_preserves_file_headers_and_line_numbers() {
    let patch = patch_value(
        "x",
        "--- a/x\n+++ b/x\n@@ -5,2 +8,2 @@\n same\n-before\n+++plus\n@@ -21 +24 @@\n-last\n+new",
    );
    let v: serde_json::Value = serde_json::from_str(&patch.to_json()).unwrap();
    assert_eq!(v["added"], 2);
    assert_eq!(v["removed"], 2);
    assert_eq!(v["lines"][4]["old"], 6);
    assert_eq!(v["lines"][5]["text"], "++plus");
    assert_eq!(v["lines"][8]["new"], 24);
}
