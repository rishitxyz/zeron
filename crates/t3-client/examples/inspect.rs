//! Read-only check against the running server. Prints counts unless explicitly asked for a list or history.
use anyhow::{Context, Result, bail};
use std::{env, path::PathBuf};
use zeron_t3_client::{Access, Client};

#[tokio::main]
async fn main() -> Result<()> {
    let base = env::var_os("T3CODE_HOME")
        .map(PathBuf::from)
        .or_else(|| env::home_dir().map(|home| home.join(".t3")))
        .context("set T3CODE_HOME to your T3 data directory")?;
    let client = Client::local(base, Access::ReadOnly).await?;
    let args: Vec<_> = env::args().skip(1).collect();
    match args.as_slice() {
        [] => {
            let workspace = client.workspace().await?;
            println!(
                "{} projects, {} threads, {} archived",
                workspace.projects.len(),
                workspace.threads.len(),
                workspace.archived_threads.len()
            );
            let cwd = env::current_dir()?;
            if let Some(project) = workspace
                .projects
                .iter()
                .filter(|p| cwd.starts_with(&p.workspace_root))
                .max_by_key(|p| p.workspace_root.len())
                && let Some(thread) = workspace
                    .threads
                    .iter()
                    .find(|t| t.project_id == project.id)
            {
                let history = client.thread(&thread.id).await?;
                println!(
                    "Read {} messages in a thread for the current project.",
                    history.messages.len()
                );
            }
        }
        [list] if list == "list" => {
            let workspace = client.workspace().await?;
            for project in workspace.projects {
                println!("{:?} ({})", project.title, project.id);
                for thread in workspace
                    .threads
                    .iter()
                    .filter(|t| t.project_id == project.id)
                {
                    println!("  {}  {:?}", thread.id, thread.title);
                }
            }
        }
        [show, id] if show == "show" => {
            for m in client.thread(id).await?.messages {
                println!("{}  {:?}", m.role, m.text);
            }
        }
        _ => bail!("usage: inspect [list | show THREAD_ID]"),
    }
    Ok(())
}
