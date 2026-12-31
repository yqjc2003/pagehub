//! Native Messaging frames have a native-endian 32-bit length followed by a
//! UTF-8 JSON payload. An extension can send larger frames to the host than a
//! host can return to an extension. Keep these transport rules separate from
//! the JSON protocol and the Tauri application lifecycle.

use serde_json::Value;
use std::io::{Read, Write};

const MAX_REQUEST: usize = 32 * 1024 * 1024;
const MAX_RESPONSE: usize = 1024 * 1024;

fn read_payload(input: &mut impl Read) -> Result<Vec<u8>, String> {
    let mut header = [0u8; 4];
    input
        .read_exact(&mut header)
        .map_err(|e| format!("无法读取消息长度：{e}"))?;
    let len = u32::from_ne_bytes(header) as usize;
    if len == 0 || len > MAX_REQUEST {
        return Err("页面数据过大或消息无效。".into());
    }
    let mut payload = vec![0; len];
    input
        .read_exact(&mut payload)
        .map_err(|e| format!("无法读取消息：{e}"))?;
    Ok(payload)
}

fn write_payload(output: &mut impl Write, payload: &[u8]) -> Result<(), String> {
    // Check before writing the header so invalid output never corrupts the
    // receiver's framing. The configured cap also makes the u32 cast safe.
    if payload.len() > MAX_RESPONSE {
        return Err("响应过大".into());
    }
    output
        .write_all(&(payload.len() as u32).to_ne_bytes())
        .and_then(|_| output.write_all(payload))
        .and_then(|_| output.flush())
        .map_err(|e| e.to_string())
}

pub(super) fn read_message(input: &mut impl Read) -> Result<Value, String> {
    let payload = read_payload(input)?;
    serde_json::from_slice(&payload).map_err(|e| format!("消息格式无效：{e}"))
}

pub(super) fn write_message(output: &mut impl Write, value: &Value) -> Result<(), String> {
    let payload = serde_json::to_vec(value).map_err(|e| e.to_string())?;
    write_payload(output, &payload)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payload_length_uses_bytes_and_reads_exactly_one_frame() {
        let first = "中文正文".as_bytes();
        let second = b"second";
        let mut framed = Vec::new();
        write_payload(&mut framed, first).unwrap();
        write_payload(&mut framed, second).unwrap();
        assert_eq!(&framed[..4], &(first.len() as u32).to_ne_bytes());
        let mut reader = framed.as_slice();
        assert_eq!(read_payload(&mut reader).unwrap(), first);
        assert_eq!(read_payload(&mut reader).unwrap(), second);
        assert!(reader.is_empty());
    }

    #[test]
    fn malformed_request_headers_and_truncated_payloads_are_rejected() {
        for len in [0, MAX_REQUEST as u32 + 1] {
            assert!(read_payload(&mut len.to_ne_bytes().as_slice())
                .unwrap_err()
                .contains("消息无效"));
        }
        assert!(read_payload(&mut b"abc".as_slice())
            .unwrap_err()
            .contains("消息长度"));
        let mut truncated = Vec::from(8u32.to_ne_bytes());
        truncated.extend_from_slice(b"abc");
        assert!(read_payload(&mut truncated.as_slice())
            .unwrap_err()
            .contains("无法读取消息："));
    }

    #[test]
    fn oversized_response_is_rejected_before_writing_any_bytes() {
        let mut output = Vec::new();
        let payload = vec![b'x'; MAX_RESPONSE + 1];
        assert!(write_payload(&mut output, &payload).is_err());
        assert!(output.is_empty());
        write_payload(&mut output, &payload[..MAX_RESPONSE]).unwrap();
        assert_eq!(output.len(), MAX_RESPONSE + 4);
    }

    #[test]
    fn message_roundtrip_and_limit() {
        let value = serde_json::json!({"url":"https://example.com/", "text":"中文"});
        let mut bytes = Vec::new();
        write_message(&mut bytes, &value).unwrap();
        assert_eq!(read_message(&mut bytes.as_slice()).unwrap(), value);
        assert!(read_message(&mut ((MAX_REQUEST as u32 + 1).to_ne_bytes()).as_slice()).is_err());
        let mut invalid = Vec::from(3u32.to_ne_bytes());
        invalid.extend_from_slice(b"{]}");
        assert!(read_message(&mut invalid.as_slice())
            .unwrap_err()
            .contains("消息格式无效"));
    }
}
