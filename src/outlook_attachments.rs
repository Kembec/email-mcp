//! Outlook attachments through Microsoft Graph. Only file attachments can be
//! downloaded; attached items and cloud links are listed but refused.

use crate::attachments::{self, AttachmentInfo, SavedAttachment};
use crate::outlook::OutlookClient;
use anyhow::Result;
use serde_json::Value;
use std::path::Path;

const SELECT: &str = "$select=id,name,contentType,size";
const MAX_METADATA_BYTES: u64 = 4 * 1024 * 1024;

impl OutlookClient {
    pub async fn list_attachments(&self, message_id: &str) -> Result<Vec<AttachmentInfo>> {
        let mut url = format!("{}?{SELECT}", self.attachments_url(message_id));
        let mut found = Vec::new();
        loop {
            let page = self.metadata(&url).await?;
            found.extend(page["value"].as_array().into_iter().flatten().map(info));
            match page["@odata.nextLink"].as_str() {
                // The token only ever goes to the API it was issued for.
                Some(next) if next.starts_with(&self.api_base) => url = next.to_string(),
                _ => return Ok(found),
            }
        }
    }

    pub async fn download_attachment(
        &self,
        message_id: &str,
        attachment_id: &str,
        directory: &Path,
        limit: u64,
    ) -> Result<SavedAttachment> {
        let base = format!(
            "{}/{}",
            self.attachments_url(message_id),
            urlencoding::encode(attachment_id)
        );
        let meta = self.metadata(&format!("{base}?{SELECT}")).await?;
        if meta["@odata.type"].as_str() != Some("#microsoft.graph.fileAttachment") {
            anyhow::bail!("only file attachments can be downloaded");
        }
        let found = info(&meta);
        attachments::check_size(found.size, limit)?;

        let response = self.get(&format!("{base}/$value")).await?;
        let data = attachments::read_body(response, limit).await?;

        attachments::save(directory, &found.name, &data, limit)
    }

    fn attachments_url(&self, message_id: &str) -> String {
        format!(
            "{}/me/messages/{}/attachments",
            self.api_base,
            urlencoding::encode(message_id)
        )
    }

    async fn get(&self, url: &str) -> Result<reqwest::Response> {
        Ok(self
            .http
            .get(url)
            .bearer_auth(&self.access_token)
            .send()
            .await?)
    }

    async fn metadata(&self, url: &str) -> Result<Value> {
        let response = self.get(url).await?;
        let body = attachments::read_body(response, MAX_METADATA_BYTES).await?;
        Ok(serde_json::from_slice(&body)?)
    }
}

fn info(attachment: &Value) -> AttachmentInfo {
    let text = |key: &str| attachment[key].as_str().unwrap_or_default().to_string();
    AttachmentInfo {
        id: text("id"),
        name: text("name"),
        content_type: text("contentType"),
        size: attachment["size"].as_u64().unwrap_or(0),
    }
}
