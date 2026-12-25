//! Hears about changes to the synced records the moment they are saved.
//!
//! This is the `Listen` call of the Firestore API (google.firestore.v1): one gRPC stream that stays
//! open. An open stream costs nothing; a changed record counts as one read. Only the few messages it
//! needs are written out here, which spares Ventus a gRPC library.
use anyhow::{anyhow, bail, Result};
use futures_util::StreamExt;
use reqwest::{Client, Response, Version};
use std::time::Duration;

use super::{config, sync::Record};

const TARGET: u64 = 1;
/// A record holds 1 MiB at most.
const LONGEST_MESSAGE: usize = 4 * 1024 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, PartialEq)]
pub enum Heard {
    /// `path` is the full name of the record.
    Record { path: String, record: Record },
    /// Everything saved so far has been heard. With `resume`, the next stream starts from here.
    UpToDate,
}

/// The status the database ended the stream with. 7: not allowed. 8: today's quota is used up.
#[derive(Debug)]
pub struct Refused(pub u64);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "refused with status {}", self.0)
    }
}

impl std::error::Error for Refused {}

/// The connection for streams. It notices when the network is gone.
pub fn client() -> Client {
    let builder = Client::builder()
        .http2_keep_alive_interval(Duration::from_secs(60))
        .http2_keep_alive_timeout(Duration::from_secs(20))
        .http2_keep_alive_while_idle(true);
    #[cfg(debug_assertions)]
    let builder = if config::database().starts_with("http://") {
        builder.http2_prior_knowledge()
    } else {
        builder
    };
    builder.build().unwrap_or_default()
}

pub struct Stream {
    response: Response,
    waiting: Vec<u8>,
    heard: std::collections::VecDeque<Heard>,
    pub resume: Vec<u8>,
}

impl Stream {
    pub async fn open(
        client: &Client,
        id_token: &str,
        paths: &[String],
        resume: &[u8],
    ) -> Result<Self> {
        let database = format!(
            "projects/{}/databases/(default)",
            config::FIREBASE_PROJECT_ID
        );
        let request = frame(&listen_request(&database, paths, resume));
        // The request stays open for as long as the stream does.
        let body = futures_util::stream::once(async { Ok::<_, std::io::Error>(request) })
            .chain(futures_util::stream::pending());
        let call = client
            .post(format!(
                "{}/google.firestore.v1.Firestore/Listen",
                config::database()
            ))
            .version(Version::HTTP_2)
            .header("content-type", "application/grpc")
            .header("te", "trailers")
            .header("google-cloud-resource-prefix", &database)
            .header("x-goog-request-params", format!("database={database}"))
            .bearer_auth(id_token)
            .body(reqwest::Body::wrap_stream(body))
            .send();
        let response = tokio::time::timeout(CONNECT_TIMEOUT, call).await??;
        if let Some(status) = response.headers().get("grpc-status") {
            let status = status.to_str().ok().and_then(|status| status.parse().ok());
            bail!(Refused(status.unwrap_or(2)));
        }
        if !response.status().is_success() {
            bail!("stream refused: {}", response.status());
        }
        Ok(Self {
            response,
            waiting: Vec::new(),
            heard: Default::default(),
            resume: resume.to_vec(),
        })
    }

    /// Can be dropped while it waits without losing anything.
    pub async fn next(&mut self) -> Result<Heard> {
        loop {
            if let Some(heard) = self.heard.pop_front() {
                return Ok(heard);
            }
            if let Some(message) = take_message(&mut self.waiting)? {
                self.read(&message)?;
                continue;
            }
            let chunk = self.response.chunk().await?;
            self.waiting
                .extend_from_slice(&chunk.ok_or_else(|| anyhow!("stream ended"))?);
        }
    }

    fn read(&mut self, message: &[u8]) -> Result<()> {
        for (number, field) in fields(message)? {
            match number {
                2 => self.read_target(field.bytes())?,
                3 => {
                    let document = find(field.bytes(), 1)?;
                    if let Some(heard) = document.map(read_document).transpose()? {
                        self.heard.push_back(heard);
                    }
                }
                // The record is gone or was never there.
                4 | 6 => {
                    if let Some(path) = find(field.bytes(), 1)? {
                        self.heard.push_back(Heard::Record {
                            path: String::from_utf8_lossy(path).into_owned(),
                            record: Record::default(),
                        });
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn read_target(&mut self, change: &[u8]) -> Result<()> {
        let (mut kind, mut cause) = (0, None);
        for (number, field) in fields(change)? {
            match number {
                1 => kind = field.number(),
                3 => cause = fields(field.bytes())?.into_iter().find(|(n, _)| *n == 1),
                4 if !field.bytes().is_empty() => self.resume = field.bytes().to_vec(),
                _ => {}
            }
        }
        match kind {
            2 => bail!(Refused(cause.map_or(0, |(_, cause)| cause.number()))),
            3 => self.heard.push_back(Heard::UpToDate),
            _ => {}
        }
        Ok(())
    }
}

fn read_document(document: &[u8]) -> Result<Heard> {
    let (mut path, mut record) = (String::new(), Record::default());
    for (number, field) in fields(document)? {
        match number {
            1 => path = String::from_utf8_lossy(field.bytes()).into_owned(),
            2 if find(field.bytes(), 1)? == Some(b"data") => {
                let value = find(field.bytes(), 2)?.unwrap_or_default();
                record.data = find(value, 17)?.map(|v| String::from_utf8_lossy(v).into_owned());
            }
            4 => {
                let time = fields(field.bytes())?;
                let part = |n| {
                    time.iter()
                        .find(|(number, _)| *number == n)
                        .map_or(0, |(_, f)| f.number() as i64)
                };
                record.version = Some(
                    part(1)
                        .saturating_mul(1_000_000_000)
                        .saturating_add(part(2)),
                );
            }
            _ => {}
        }
    }
    Ok(Heard::Record { path, record })
}

fn listen_request(database: &str, paths: &[String], resume: &[u8]) -> Vec<u8> {
    let mut documents = Vec::new();
    for path in paths {
        put(&mut documents, 2, path.as_bytes());
    }
    let mut target = Vec::new();
    put(&mut target, 3, &documents);
    if !resume.is_empty() {
        put(&mut target, 4, resume);
    }
    varint(&mut target, 5 << 3);
    varint(&mut target, TARGET);
    let mut request = Vec::new();
    put(&mut request, 1, database.as_bytes());
    put(&mut request, 2, &target);
    request
}

/// One gRPC message: not compressed, then its length.
fn frame(message: &[u8]) -> Vec<u8> {
    let mut framed = vec![0];
    framed.extend((message.len() as u32).to_be_bytes());
    framed.extend(message);
    framed
}

fn take_message(waiting: &mut Vec<u8>) -> Result<Option<Vec<u8>>> {
    let Some(head) = waiting.first_chunk::<5>() else {
        return Ok(None);
    };
    let length = u32::from_be_bytes([head[1], head[2], head[3], head[4]]) as usize;
    if head[0] != 0 || length > LONGEST_MESSAGE {
        bail!("unreadable message");
    }
    if waiting.len() < 5 + length {
        return Ok(None);
    }
    let message = waiting[5..5 + length].to_vec();
    waiting.drain(..5 + length);
    Ok(Some(message))
}

#[derive(Debug, Clone, Copy)]
enum Field<'a> {
    Number(u64),
    Bytes(&'a [u8]),
}

impl<'a> Field<'a> {
    fn number(self) -> u64 {
        match self {
            Field::Number(n) => n,
            Field::Bytes(_) => 0,
        }
    }
    fn bytes(self) -> &'a [u8] {
        match self {
            Field::Bytes(b) => b,
            Field::Number(_) => &[],
        }
    }
}

fn varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn put(out: &mut Vec<u8>, number: u64, bytes: &[u8]) {
    varint(out, number << 3 | 2);
    varint(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

fn take_varint(data: &mut &[u8]) -> Result<u64> {
    let mut value = 0;
    for shift in (0..64).step_by(7) {
        let (&byte, rest) = data.split_first().ok_or_else(|| anyhow!("cut off"))?;
        *data = rest;
        value |= u64::from(byte & 0x7f) << shift;
        if byte < 0x80 {
            return Ok(value);
        }
    }
    bail!("number too long")
}

fn take<'a>(data: &mut &'a [u8], length: u64) -> Result<&'a [u8]> {
    let length = usize::try_from(length)?;
    let (taken, rest) = data
        .split_at_checked(length)
        .ok_or_else(|| anyhow!("cut off"))?;
    *data = rest;
    Ok(taken)
}

fn fields(mut data: &[u8]) -> Result<Vec<(u64, Field<'_>)>> {
    let mut found = Vec::new();
    while !data.is_empty() {
        let key = take_varint(&mut data)?;
        let field = match key & 7 {
            0 => Field::Number(take_varint(&mut data)?),
            1 => Field::Bytes(take(&mut data, 8)?),
            2 => {
                let length = take_varint(&mut data)?;
                Field::Bytes(take(&mut data, length)?)
            }
            5 => Field::Bytes(take(&mut data, 4)?),
            _ => bail!("unknown field"),
        };
        found.push((key >> 3, field));
    }
    Ok(found)
}

fn find(data: &[u8], number: u64) -> Result<Option<&[u8]>> {
    Ok(fields(data)?
        .into_iter()
        .find(|(n, _)| *n == number)
        .map(|(_, field)| field.bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_are_read_whole_whatever_way_they_arrive() {
        let long = vec![7u8; 300];
        let (mut waiting, mut read) = (Vec::new(), Vec::new());
        for byte in [frame(b"one"), frame(&long)].concat() {
            waiting.push(byte);
            read.extend(take_message(&mut waiting).unwrap());
        }
        assert_eq!(read, [b"one".to_vec(), long]);
        assert!(take_message(&mut vec![0, 0xff, 0xff, 0xff, 0xff]).is_err());
    }

    #[test]
    fn a_record_is_read_and_broken_ones_are_refused() {
        let (mut value, mut entry, mut time, mut document) = (vec![], vec![], vec![], vec![]);
        put(&mut value, 17, "héllo".as_bytes());
        put(&mut entry, 1, b"data");
        put(&mut entry, 2, &value);
        varint(&mut time, 1 << 3);
        varint(&mut time, 1_800_000_000);
        varint(&mut time, 2 << 3);
        varint(&mut time, 123_456_000);
        put(&mut document, 1, b"users/me/sync/tabs");
        put(&mut document, 2, &entry);
        put(&mut document, 4, &time);
        let expected = Heard::Record {
            path: "users/me/sync/tabs".into(),
            record: Record {
                data: Some("héllo".into()),
                version: Some(1_800_000_000_123_456_000),
            },
        };
        assert_eq!(read_document(&document).unwrap(), expected);
        assert!(read_document(&document[..document.len() - 1]).is_err());
    }
}
