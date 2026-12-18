use crate::Client;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::PathBuf;

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Attachment {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub name: String,
    pub mime_type: String,
    pub size_bytes: u64,
}

const MIB: u64 = 1024 * 1024;

fn mime(path: &std::path::Path) -> &'static str {
    match path
        .extension()
        .and_then(|x| x.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "pdf" => "application/pdf",
        "md" => "text/markdown",
        "txt" => "text/plain",
        "json" => "application/json",
        "csv" => "text/csv",
        _ => "application/octet-stream",
    }
}

impl Client {
    /// Only transfer explicitly selected files, at send time. T3 claims the
    /// pending uploads on dispatch and expires any abandoned uploads.
    pub async fn upload_files(&self, paths: &[PathBuf]) -> Result<Vec<Attachment>> {
        ensure!(paths.len() <= 100, "Attach at most 100 files");
        let mut images = 0;
        let mut files = Vec::new();
        for path in paths {
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .context("Invalid filename")?
                .trim();
            ensure!(
                !name.is_empty() && name.chars().count() <= 255,
                "Invalid attachment name"
            );
            let meta = tokio::fs::metadata(path)
                .await
                .with_context(|| format!("Could not read {name}"))?;
            ensure!(
                meta.is_file() && meta.len() > 0,
                "{name} must be a non-empty file"
            );
            let mime_type = mime(path);
            let kind = if mime_type.starts_with("image/") {
                ensure!(
                    meta.len() <= 10 * MIB,
                    "{name} exceeds the 10 MiB image limit"
                );
                images += meta.len();
                ensure!(images <= 80 * MIB, "Images exceed 80 MiB in total");
                "image"
            } else {
                ensure!(
                    meta.len() <= 50 * MIB,
                    "{name} exceeds the 50 MiB file limit"
                );
                "file"
            };
            files.push(Attachment {
                id: String::new(),
                kind: kind.into(),
                name: name.into(),
                mime_type: mime_type.into(),
                size_bytes: meta.len(),
            });
        }
        for (path, file) in paths.iter().zip(&mut files) {
            use tokio::io::AsyncReadExt;
            let mut bytes = Vec::with_capacity(file.size_bytes as usize);
            tokio::fs::File::open(path)
                .await?
                .take(file.size_bytes + 1)
                .read_to_end(&mut bytes)
                .await?;
            ensure!(
                bytes.len() as u64 == file.size_bytes,
                "{} changed while attaching",
                file.name
            );
            let mut req = self.0.request("attachments.createUploadUrl",json!({
                "type":file.kind,"mimeType":file.mime_type,"name":file.name,"sizeBytes":file.size_bytes
            }))?;
            let signed = req.first().await?;
            let url = self.asset_url(&signed, "/api/attachments/upload/")?;
            file.id = signed["attachmentId"]
                .as_str()
                .context("Missing T3 upload ID")?
                .to_owned();
            let response = self
                .0
                .http
                .post(url)
                .header("Content-Type", &file.mime_type)
                .body(bytes)
                .send()
                .await
                .map_err(|e| e.without_url())?;
            ensure!(
                response.status().is_success(),
                "T3 rejected {} ({})",
                file.name,
                response.status()
            );
        }
        Ok(files)
    }

    // Bind signed URLs to the exact loopback server used for RPC. The HTTP
    // client disables redirects and proxies, and signed URLs stay out of errors.
    fn asset_url(&self, signed: &serde_json::Value, prefix: &str) -> Result<String> {
        let relative = signed["relativeUrl"]
            .as_str()
            .context("Missing T3 asset URL")?;
        ensure!(
            relative.starts_with(prefix) && !relative.contains("..") && !relative.contains('\\'),
            "Invalid T3 asset URL"
        );
        Ok(format!("http://127.0.0.1:{}{relative}", self.0.port))
    }

    pub async fn attachment_image(&self, id: &str) -> Result<Vec<u8>> {
        let mut req = self.0.request(
            "assets.createUrl",
            json!({"resource":{"_tag":"attachment","attachmentId":id}}),
        )?;
        let url = self.asset_url(&req.first().await?, "/api/assets/")?;
        let mut response = self
            .0
            .http
            .get(url)
            .send()
            .await
            .map_err(|e| e.without_url())?;
        ensure!(response.status().is_success(), "Image unavailable");
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|e| e.without_url())? {
            ensure!(
                bytes.len() + chunk.len() <= 10 * MIB as usize,
                "Image exceeds 10 MiB"
            );
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    }
}
