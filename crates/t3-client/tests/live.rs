//! Opt-in integration with a real T3 server and a scripted Codex executable.
#![cfg(unix)]
use anyhow::Result;
use serde_json::json;
use std::{fs, net::TcpListener, process::Stdio, time::Duration};
use zeron_t3_client::{Access, Client, Decision, Event};

#[tokio::test]
#[ignore = "requires isolated T3 server and scripted provider"]
async fn conversation() -> Result<()> {
    tokio::time::timeout(Duration::from_secs(45), exercise()).await?
}

async fn exercise() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().canonicalize()?;
    let base = root.to_str().unwrap();
    let project = root.join("project");
    fs::create_dir(&project)?;
    fs::create_dir(root.join("userdata"))?;
    fs::create_dir(root.join("codex-home"))?;
    let codex = root.join("codex");
    fs::copy(
        concat!(env!("CARGO_MANIFEST_DIR"), "/tests/codex.py"),
        &codex,
    )?;
    let settings = json!({"providerInstances":{"codex":{
        "driver":"codex","enabled":true,
        "config":{"binaryPath":codex,"homePath":root.join("codex-home")}
    }}});
    fs::write(root.join("userdata/settings.json"), settings.to_string())?;
    let port = TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
    let mut server = tokio::process::Command::new("t3")
        .env("T3CODE_HOME", base)
        .env("CODEX_HOME", root.join("codex-home"))
        .current_dir(&project)
        .kill_on_drop(true)
        .args([
            "--no-browser",
            "--host",
            "127.0.0.1",
            "--port",
            &port.to_string(),
            "--auto-bootstrap-project-from-cwd",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    while !root.join("userdata/server-runtime.json").exists() {
        if let Some(status) = server.try_wait()? {
            anyhow::bail!("server exited: {status}");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let client = Client::local(base, Access::Operate).await?;
    let (mut workspace, mut updates) = client.watch_workspace().await?;
    // The server starts accepting connections before provider discovery finishes.
    let (mut providers, mut changes) = client.watch_providers().await?;
    while !providers
        .iter()
        .any(|p| p.instance_id == "codex" && p.models.iter().any(|m| m.slug == "gpt-5.4"))
    {
        providers = changes.next().await?;
    }
    let [project] = &workspace.projects[..] else {
        anyhow::bail!("expected one sandbox project")
    };
    assert_eq!(project.workspace_root, format!("{base}/project"));
    let id = client
        .create_thread(&project.id, "Test", "codex", "gpt-5.4")
        .await?;
    while !workspace.threads.iter().any(|t| t.id == id) {
        updates.update(&mut workspace).await?;
    }
    let (snapshot, mut live) = client.watch_thread(&id).await?;
    assert!(snapshot.messages.is_empty());
    let first = client.send(&id, "ask").await?;
    let mut partial = None;
    let mut approval = None;
    let mut request = None;
    let mut resolved = false;
    let mut final_text = false;
    loop {
        match live.next().await? {
            Event::Message(m) if m.role == "assistant" => {
                if m.streaming && m.text == "hello" {
                    partial = Some(m.id);
                } else if !m.streaming {
                    assert_eq!(partial.as_ref(), Some(&m.id));
                    assert_eq!(m.text, "hello declined");
                    final_text = true;
                }
            }
            Event::Approval(a) if a.prompt.as_deref().is_some_and(|p| p.contains("echo")) => {
                approval = Some(a.request_id)
            }
            Event::Request(r) if r.status == "pending" => request = Some(r.id),
            Event::Request(r) if r.status == "resolved" => resolved = true,
            Event::Run(r) if r.status == "completed" => {
                assert_eq!(r.user_message_id, first);
                break;
            }
            Event::Run(r) if r.status == "failed" => anyhow::bail!("T3 run failed: {r:?}"),
            _ => {}
        }
        if partial.is_some()
            && let (Some(a), Some(r)) = (&approval, &request)
        {
            assert_eq!(a, r);
            let opened = client.thread(&id).await?;
            assert!(opened.approvals.iter().any(|a| a.request_id == *r));
            assert!(
                opened
                    .messages
                    .iter()
                    .any(|m| m.streaming && m.text == "hello"),
                "missing partial reply on reopen"
            );
            client.respond(&id, r, Decision::Decline).await?;
            request = None;
        }
    }
    assert!(resolved, "approval was never resolved");
    assert!(final_text, "no final reply");
    let second = client.send(&id, "wait").await?;
    let mut interrupted = false;
    loop {
        if let Event::Run(r) = live.next().await?
            && r.user_message_id == second
        {
            match r.status.as_str() {
                "running" if !interrupted => {
                    client.interrupt(&id, &r.id).await?;
                    interrupted = true;
                }
                "interrupted" if interrupted => break,
                "failed" | "completed" => anyhow::bail!("unexpected run state: {r:?}"),
                _ => {}
            }
        }
    }
    drop(live);
    let reader = Client::local(base, Access::ReadOnly).await?;
    let history = reader.thread(&id).await?;
    assert!(history.messages.iter().any(|m| m.text == "hello declined"));
    let err = reader.send(&id, "blocked").await.unwrap_err();
    assert!(err.to_string().contains("orchestration:operate"), "{err}");
    server.kill().await?;
    Ok(())
}
