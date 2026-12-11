use std::time::Duration;

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use chrono::Utc;
use http_body_util::{BodyExt, Limited};
use hyper::body::{Bytes, Incoming};
use rand::TryRng;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zeroize::Zeroizing;

use super::{Error, Result};

pub(super) const CONTENT_LIMIT: usize = 64 * 1024 * 1024;
pub(super) const REQUEST_TIMEOUT: Duration = Duration::from_secs(45);
const NONCE_SIZE: usize = 24;
const MAX_HEADER_SIZE: usize = 4096;
const WIRE_LIMIT: usize = CONTENT_LIMIT + MAX_HEADER_SIZE + NONCE_SIZE + 32;
const REQUEST_CONTEXT: &[u8] = b"EcoPasteSuper/device-transfer/request/v1";
const RESPONSE_CONTEXT: &[u8] = b"EcoPasteSuper/device-transfer/response/v1";

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum Kind {
    Test,
    Text,
    Image,
    Files,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Header {
    pub id: String,
    pub source: String,
    pub kind: Kind,
    sent_at: i64,
}

impl Header {
    pub fn new(kind: Kind, source: String) -> Self {
        Self {
            id: Uuid::new_v4().simple().to_string(),
            source,
            kind,
            sent_at: Utc::now().timestamp(),
        }
    }
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum Ack {
    Received,
    ClipboardFailed,
}

#[derive(Deserialize, Serialize)]
struct Receipt {
    id: String,
    ack: Ack,
}

pub(super) fn request(header: &Header, content: &[u8], token: &str) -> Result<Vec<u8>> {
    let header_bytes = serde_json::to_vec(header).map_err(Error::internal)?;
    if header_bytes.len() > MAX_HEADER_SIZE || content.len() > CONTENT_LIMIT {
        return Err(Error::TooLarge);
    }
    let mut packet = Vec::with_capacity(4 + header_bytes.len() + content.len());
    packet.extend_from_slice(&(header_bytes.len() as u32).to_be_bytes());
    packet.extend_from_slice(&header_bytes);
    packet.extend_from_slice(content);
    seal(&packet, token, REQUEST_CONTEXT)
}

/// 先限制读取大小和时长，再验证认证标签。令牌本身不进入 HTTP 报文。
pub(super) async fn read_request(body: Incoming, token: &str) -> Result<(Header, Vec<u8>)> {
    let encrypted = tokio::time::timeout(REQUEST_TIMEOUT, Limited::new(body, WIRE_LIMIT).collect())
        .await
        .map_err(|_| Error::Unreachable)?
        .map_err(|error| {
            if error.is::<http_body_util::LengthLimitError>() {
                Error::TooLarge
            } else {
                Error::Unreadable
            }
        })?
        .to_bytes();
    open_request(&encrypted, token)
}

fn open_request(encrypted: &[u8], token: &str) -> Result<(Header, Vec<u8>)> {
    let mut bytes = open(encrypted, token, REQUEST_CONTEXT)?;
    let prefix = bytes.first_chunk::<4>().ok_or(Error::Unreadable)?;
    let header_size = u32::from_be_bytes(*prefix) as usize;
    if header_size > MAX_HEADER_SIZE {
        return Err(Error::Unreadable);
    }
    let header: Header =
        serde_json::from_slice(bytes.get(4..4 + header_size).ok_or(Error::Unreadable)?)
            .map_err(|_| Error::Unreadable)?;
    if header.source.is_empty()
        || header.source.len() > 120
        || header.source.chars().any(char::is_control)
        || Uuid::parse_str(&header.id).is_err()
        || Utc::now().timestamp().abs_diff(header.sent_at) > 300
    {
        return Err(Error::Unreadable);
    }
    bytes.drain(..4 + header_size);
    if bytes.len() > CONTENT_LIMIT {
        return Err(Error::TooLarge);
    }
    Ok((header, bytes))
}

pub(super) fn receipt(id: &str, ack: Ack, token: &str) -> Result<Bytes> {
    let response = serde_json::to_vec(&Receipt {
        id: id.to_owned(),
        ack,
    })
    .map_err(Error::internal)?;
    seal(&response, token, RESPONSE_CONTEXT).map(Bytes::from)
}

pub(super) async fn send(
    client: &reqwest::Client,
    peer: &super::config::Peer,
    header: &Header,
    packet: Vec<u8>,
) -> Result<Ack> {
    let mut response = client
        .post(&peer.address)
        .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
        .body(packet)
        .send()
        .await
        .map_err(|_| Error::Unreachable)?;
    match response.status().as_u16() {
        200 => {}
        401 | 403 => return Err(Error::InvalidToken),
        413 => return Err(Error::TooLarge),
        429 => return Err(Error::Busy),
        _ => return Err(Error::Rejected),
    }
    let mut encrypted = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| Error::Unreachable)? {
        if encrypted.len() + chunk.len() > 1024 {
            return Err(Error::Unreadable);
        }
        encrypted.extend_from_slice(&chunk);
    }
    let plain = open(&encrypted, &peer.token, RESPONSE_CONTEXT)?;
    let reply: Receipt = serde_json::from_slice(&plain).map_err(|_| Error::Unreadable)?;
    if reply.id != header.id {
        return Err(Error::Unreadable);
    }
    Ok(reply.ack)
}

fn cipher(token: &str) -> Result<XChaCha20Poly1305> {
    let key = Zeroizing::new(blake3::derive_key(
        "EcoPasteSuper device transfer v1",
        token.as_bytes(),
    ));
    XChaCha20Poly1305::new_from_slice(key.as_ref()).map_err(Error::internal)
}

fn seal(data: &[u8], token: &str, context: &[u8]) -> Result<Vec<u8>> {
    let mut nonce = [0u8; NONCE_SIZE];
    rand::rngs::SysRng
        .try_fill_bytes(&mut nonce)
        .map_err(Error::internal)?;
    let encrypted = cipher(token)?
        .encrypt(
            &XNonce::from(nonce),
            Payload {
                msg: data,
                aad: context,
            },
        )
        .map_err(Error::internal)?;
    let mut bytes = Vec::with_capacity(NONCE_SIZE + encrypted.len());
    bytes.extend_from_slice(&nonce);
    bytes.extend(encrypted);
    Ok(bytes)
}

fn open(data: &[u8], token: &str, context: &[u8]) -> Result<Vec<u8>> {
    let nonce = data.first_chunk::<NONCE_SIZE>().ok_or(Error::Unreadable)?;
    let encrypted = &data[NONCE_SIZE..];
    cipher(token)?
        .decrypt(
            &XNonce::from(*nonce),
            Payload {
                msg: encrypted,
                aad: context,
            },
        )
        .map_err(|_| Error::InvalidToken)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transfer_packet_authenticates_payload_and_direction() {
        let token = crate::device_transfer::config::generate_token();
        let header = Header::new(Kind::Text, "Test PC".into());
        let mut packet = request(&header, b"sample clipboard", &token).unwrap();
        let (received, body) = open_request(&packet, &token).unwrap();
        assert_eq!(received.id, header.id);
        assert_eq!(body, b"sample clipboard");
        assert!(matches!(
            open_request(&packet, "wrong"),
            Err(Error::InvalidToken)
        ));
        assert!(open(&packet, &token, RESPONSE_CONTEXT).is_err());
        packet[NONCE_SIZE] ^= 1;
        assert!(open_request(&packet, &token).is_err());
    }
}
