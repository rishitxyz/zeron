use super::{Input, activity};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::sync::Arc;
use tokio::sync::{mpsc, oneshot};
use zeron_t3_client::Client;
use zgx_script::{ScriptHost, Value};

#[derive(Deserialize)]
#[serde(untagged)]
pub(super) enum Read {
    Output { thread: String, item: String },
    Patch { thread: String, turn: u64 },
    Image { id: String },
}

pub(super) fn install(host: &ScriptHost, tx: mpsc::Sender<Input>) {
    let tools = tx.clone();
    host.async_action("chat.tool_blob", move |arg| {
        let tx = tools.clone();
        async move {
            let key = arg.field("ref").map(crate::auth::text).ok_or("Missing T3 reference")?;
            let read: Read = serde_json::from_str(&key).map_err(|e| e.to_string())?;
            let patch = matches!(read, Read::Patch { .. });
            let body = fetch(&tx, read).await?;
            Ok(if patch {
                activity::patch_value("Turn changes", &body)
            } else {
                crate::tool_details::output_value(&body, crate::tool_details::OUTPUT_MAX_LINES).ok_or("No output")?
            })
        }
    });
    host.async_action("t3.image", move |arg| {
        let tx = tx.clone();
        async move {
            let path = fetch(
                &tx,
                Read::Image {
                    id: crate::auth::text(&arg),
                },
            )
            .await?;
            Ok(Value::record([("src", Value::from(path.as_str()))]))
        }
    });
}

async fn fetch(tx: &mpsc::Sender<Input>, read: Read) -> Result<String, String> {
    let (reply, answer) = oneshot::channel();
    tx.send(Input::Read(read, reply)).await.map_err(|_| "T3 disconnected")?;
    answer.await.map_err(|_| "T3 disconnected")?.map_err(|e| e.to_string())
}

impl Read {
    pub(super) async fn load(self, client: Client, cache: Option<Arc<tempfile::TempDir>>) -> Result<String> {
        match self {
            Self::Output { thread, item } => client.tool_output(&thread, &item).await,
            Self::Patch { thread, turn } => client.turn_diff(&thread, turn).await,
            Self::Image { id } => {
                ensure!(
                    !id.is_empty()
                        && id.len() <= 128
                        && id.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-')),
                    "Invalid T3 image ID"
                );
                let dir = cache.context("Cannot cache images")?;
                let bytes = client.attachment_image(&id).await?;
                let format = image::guess_format(&bytes)?;
                ensure!(
                    matches!(
                        format,
                        image::ImageFormat::Png | image::ImageFormat::Gif | image::ImageFormat::WebP | image::ImageFormat::Jpeg
                    ),
                    "Unsupported image"
                );
                let path = dir.path().join(format!("{id}.{}", format.extensions_str()[0]));
                tokio::fs::write(&path, bytes).await?;
                Ok(path.to_string_lossy().into_owned())
            }
        }
    }
}
