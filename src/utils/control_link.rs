//! How `ventus-cli` and Ventus find and check each other. Compiled into both programs.
//!
//! The key never crosses the pipe. Each side proves it holds the key by signing both random
//! numbers, so a program that only squats on the pipe name learns nothing it can reuse.
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine as _};
use ring::{
    digest, hmac,
    rand::{SecureRandom, SystemRandom},
};
use std::io::{Error, ErrorKind, Result};
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt,
};

pub const KEY_VAR: &str = "VENTUS_KEY";
pub const CLI_NAME: &str = "ventus-cli";
pub const MODERN: &str = "2026-07-28";
const MAX_LINE: u64 = 1024 * 1024;

pub fn random() -> Result<String> {
    let mut bytes = [0u8; 32];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| Error::other("No secure random numbers available."))?;
    Ok(B64.encode(bytes))
}

pub fn valid(token: &str) -> bool {
    B64.decode(token).is_ok_and(|bytes| bytes.len() == 32)
}

/// Derived from the key, so only a program that already has the key knows where to connect.
pub fn pipe_name(key: &str) -> String {
    let hash = digest::digest(&digest::SHA256, format!("ventus pipe {key}").as_bytes());
    format!(r"\\.\pipe\ventus-{}", B64.encode(hash))
}

fn signed(side: &str, server: &str, client: &str) -> String {
    format!("{side} {server} {client}")
}

fn sign(key: &str, text: &str) -> String {
    B64.encode(hmac::sign(
        &hmac::Key::new(hmac::HMAC_SHA256, key.as_bytes()),
        text.as_bytes(),
    ))
}

fn verify(key: &str, text: &str, proof: &str) -> Result<()> {
    let proof = B64.decode(proof).unwrap_or_default();
    hmac::verify(
        &hmac::Key::new(hmac::HMAC_SHA256, key.as_bytes()),
        text.as_bytes(),
        &proof,
    )
    .map_err(|_| {
        Error::new(
            ErrorKind::PermissionDenied,
            "The other side has another key.",
        )
    })
}

/// One line without its line break. `None` once the other side has closed.
pub async fn read_line<R: AsyncBufRead + Unpin>(reader: &mut R) -> Result<Option<String>> {
    let mut line = Vec::new();
    reader.take(MAX_LINE).read_until(b'\n', &mut line).await?;
    if line.is_empty() {
        return Ok(None);
    }
    if line.pop() != Some(b'\n') {
        return Err(Error::new(
            ErrorKind::InvalidData,
            "Message cut off or too long.",
        ));
    }
    String::from_utf8(line)
        .map(Some)
        .map_err(|_| Error::new(ErrorKind::InvalidData, "Message is not UTF-8."))
}

pub async fn write_line<W: AsyncWrite + Unpin>(writer: &mut W, line: &str) -> Result<()> {
    writer.write_all(format!("{line}\n").as_bytes()).await?;
    writer.flush().await
}

async fn expect<R: AsyncBufRead + Unpin>(reader: &mut R) -> Result<String> {
    read_line(reader)
        .await?
        .ok_or_else(|| ErrorKind::UnexpectedEof.into())
}

/// Ventus side. The client proves itself first, so a stranger gets no signature at all.
pub async fn accept<R, W>(reader: &mut R, writer: &mut W, key: &str) -> Result<()>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let server = random()?;
    write_line(writer, &server).await?;
    let hello = expect(reader).await?;
    let (client, proof) = hello.split_once(' ').unwrap_or_default();
    if !valid(client) {
        return Err(ErrorKind::PermissionDenied.into());
    }
    verify(key, &signed("client", &server, client), proof)?;
    write_line(writer, &sign(key, &signed("server", &server, client))).await
}

/// `ventus-cli` side.
pub async fn join<R, W>(reader: &mut R, writer: &mut W, key: &str) -> Result<()>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let server = expect(reader).await?;
    if !valid(&server) {
        return Err(ErrorKind::PermissionDenied.into());
    }
    let client = random()?;
    let proof = sign(key, &signed("client", &server, &client));
    write_line(writer, &format!("{client} {proof}")).await?;
    verify(
        key,
        &signed("server", &server, &client),
        &expect(reader).await?,
    )
}

/// Split a pipe into the two halves used everywhere above.
pub fn halves<S: AsyncRead + AsyncWrite>(
    stream: S,
) -> (
    tokio::io::BufReader<tokio::io::ReadHalf<S>>,
    tokio::io::WriteHalf<S>,
) {
    let (reader, writer) = tokio::io::split(stream);
    (tokio::io::BufReader::new(reader), writer)
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn meet(server_key: &str, client_key: &str) -> (Result<()>, Result<()>) {
        let (a, b) = tokio::io::duplex(4096);
        let server = async move {
            let (mut r, mut w) = halves(a);
            accept(&mut r, &mut w, server_key).await
        };
        let client = async move {
            let (mut r, mut w) = halves(b);
            join(&mut r, &mut w, client_key).await
        };
        tokio::join!(server, client)
    }

    #[tokio::test]
    async fn only_the_same_key_connects() {
        let (a, b) = (random().unwrap(), random().unwrap());
        assert!(valid(&a) && a != b && !valid("") && !valid("short"));
        assert_ne!(pipe_name(&a), pipe_name(&b));
        assert!(!pipe_name(&a).contains(&a));

        let (server, client) = meet(&a, &a).await;
        assert!(server.is_ok() && client.is_ok());
        let (server, client) = meet(&a, &b).await;
        assert!(server.is_err() && client.is_err());
    }

    #[tokio::test]
    async fn a_replayed_or_reflected_proof_is_refused() {
        let key = random().unwrap();
        let (server, client) = (random().unwrap(), random().unwrap());
        let proof = sign(&key, &signed("client", &server, &client));
        assert!(verify(&key, &signed("client", &server, &client), &proof).is_ok());
        assert!(verify(&key, &signed("server", &server, &client), &proof).is_err());
        assert!(verify(&key, &signed("client", &random().unwrap(), &client), &proof).is_err());
        assert!(verify(&key, &signed("client", &server, &client), "").is_err());
    }

    #[tokio::test]
    async fn long_or_broken_lines_end_the_connection() {
        let long = vec![b'x'; MAX_LINE as usize + 10];
        assert!(read_line(&mut &long[..]).await.is_err());
        assert!(read_line(&mut &b"no line break"[..]).await.is_err());
        assert!(read_line(&mut &b"\xff\n"[..]).await.is_err());
        assert_eq!(read_line(&mut &b""[..]).await.unwrap(), None);
        assert_eq!(read_line(&mut &b"ok\n"[..]).await.unwrap().unwrap(), "ok");
    }
}
