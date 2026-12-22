//! Gmail attachments. The public id is the MIME part id: Gmail's own
//! `attachmentId` changes between requests. A message that is nothing but the
//! file has an empty part id, listed as `root`.

use crate::attachments::{self, AttachmentInfo, SavedAttachment};
use crate::gmail::GmailClient;
use anyhow::Result;
use base64::alphabet::URL_SAFE;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
use base64::Engine;
use serde_json::Value;
use std::path::Path;

const BASE64: GeneralPurpose = GeneralPurpose::new(
    &URL_SAFE,
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
);
const ROOT_PART_ID: &str = "root";
const MAX_MESSAGE_JSON_BYTES: u64 = 64 * 1024 * 1024;

impl GmailClient {
    pub async fn list_attachments(&self, message_id: &str) -> Result<Vec<AttachmentInfo>> {
        let message = self.full_message(message_id).await?;
        Ok(attachment_parts(&message["payload"])
            .into_iter()
            .map(info)
            .collect())
    }

    pub async fn download_attachment(
        &self,
        message_id: &str,
        attachment_id: &str,
        directory: &Path,
        limit: u64,
    ) -> Result<SavedAttachment> {
        let message = self.full_message(message_id).await?;
        let part = attachment_parts(&message["payload"])
            .into_iter()
            .find(|p| part_id(p) == attachment_id)
            .ok_or_else(|| anyhow::anyhow!("attachment '{attachment_id}' not found"))?;
        let found = info(part);
        attachments::check_size(found.size, limit)?;

        let encoded = match part["body"]["attachmentId"].as_str() {
            Some(id) => {
                let url = format!(
                    "{}/messages/{}/attachments/{}",
                    self.api_base,
                    urlencoding::encode(message_id),
                    urlencoding::encode(id)
                );
                // Base64 inflates by 4/3; the slack covers the JSON around it.
                self.json(&url, limit / 3 * 4 + 4096).await?["data"].take()
            }
            None => part["body"]["data"].clone(),
        };
        let encoded = encoded
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("attachment '{attachment_id}' has no content"))?;
        let data = BASE64.decode(encoded)?;

        attachments::save(directory, &found.name, &data, limit)
    }

    async fn full_message(&self, message_id: &str) -> Result<Value> {
        let url = format!(
            "{}/messages/{}?format=full",
            self.api_base,
            urlencoding::encode(message_id)
        );
        self.json(&url, MAX_MESSAGE_JSON_BYTES).await
    }

    async fn json(&self, url: &str, limit: u64) -> Result<Value> {
        let response = self
            .http
            .get(url)
            .bearer_auth(&self.access_token)
            .send()
            .await?;
        let body = attachments::read_body(response, limit).await?;
        Ok(serde_json::from_slice(&body)?)
    }
}

/// Every part that carries a file name, at any depth.
pub fn attachment_parts(part: &Value) -> Vec<&Value> {
    let mut found = Vec::new();
    if part["filename"].as_str().is_some_and(|n| !n.is_empty()) {
        found.push(part);
    }
    for child in part["parts"].as_array().into_iter().flatten() {
        found.extend(attachment_parts(child));
    }
    found
}

fn part_id(part: &Value) -> &str {
    part["partId"]
        .as_str()
        .filter(|id| !id.is_empty())
        .unwrap_or(ROOT_PART_ID)
}

fn info(part: &Value) -> AttachmentInfo {
    AttachmentInfo {
        id: part_id(part).to_string(),
        name: part["filename"].as_str().unwrap_or_default().to_string(),
        content_type: part["mimeType"].as_str().unwrap_or_default().to_string(),
        size: part["body"]["size"].as_u64().unwrap_or(0),
    }
}
