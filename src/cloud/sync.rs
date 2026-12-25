//! Reads and writes one synced record (`users/{uid}/sync/{name}`).
use anyhow::{anyhow, Result};
use chrono::{DateTime, SecondsFormat};
use reqwest::{Client, StatusCode};
use serde_json::{json, Value};

use super::config;

/// `version` is when it was last saved, in nanoseconds. None: nothing is saved yet.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Record {
    pub data: Option<String>,
    pub version: Option<i64>,
}

fn documents_path() -> String {
    format!(
        "projects/{}/databases/(default)/documents",
        config::FIREBASE_PROJECT_ID
    )
}

pub fn record_path(uid: &str, name: &str) -> String {
    format!("{}/users/{uid}/sync/{name}", documents_path())
}

fn version(time: &Value) -> Result<i64> {
    time.as_str()
        .and_then(|time| DateTime::parse_from_rfc3339(time).ok())
        .and_then(|time| time.timestamp_nanos_opt())
        .ok_or_else(|| anyhow!("no version in the answer"))
}

fn record(body: &Value) -> Result<Record> {
    Ok(Record {
        data: body["fields"]["data"]["stringValue"]
            .as_str()
            .map(String::from),
        version: Some(version(&body["updateTime"])?),
    })
}

pub async fn read(client: &Client, id_token: &str, uid: &str, name: &str) -> Result<Record> {
    let url = format!("{}/v1/{}", config::database(), record_path(uid, name));
    let resp = client.get(url).bearer_auth(id_token).send().await?;
    match resp.status() {
        StatusCode::NOT_FOUND => Ok(Record::default()),
        status if status.is_success() => record(&resp.json().await?),
        status => Err(anyhow!("could not read {name}: {status}")),
    }
}

/// Saves over the version that was read and never over a newer one. None: another device saved
/// first, so read again.
pub async fn write(
    client: &Client,
    id_token: &str,
    uid: &str,
    name: &str,
    data: &str,
    over: Option<i64>,
) -> Result<Option<Record>> {
    // In the body: the local stand-in ignores a version given in the address.
    let condition = match over.map(DateTime::from_timestamp_nanos) {
        Some(time) => json!({"updateTime": time.to_rfc3339_opts(SecondsFormat::Nanos, true)}),
        None => json!({"exists": false}),
    };
    let fields = json!({
        "data": {"stringValue": data},
        "updated_at": {"integerValue": chrono::Utc::now().timestamp_millis().to_string()},
    });
    let update = json!({"name": record_path(uid, name), "fields": fields});
    let resp = client
        .post(format!(
            "{}/v1/{}:commit",
            config::database(),
            documents_path()
        ))
        .bearer_auth(id_token)
        .json(&json!({"writes": [{"update": update, "currentDocument": condition}]}))
        .send()
        .await?;
    let status = resp.status();
    let answer: Value = resp.json().await.unwrap_or_default();
    if status.is_success() {
        return Ok(Some(Record {
            data: Some(data.to_string()),
            version: Some(version(&answer["writeResults"][0]["updateTime"])?),
        }));
    }
    let reason = answer["error"]["status"].as_str().unwrap_or_default();
    if status == StatusCode::CONFLICT || matches!(reason, "FAILED_PRECONDITION" | "NOT_FOUND") {
        return Ok(None);
    }
    Err(anyhow!("could not save {name}: {status}"))
}
