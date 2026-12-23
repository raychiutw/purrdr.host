use axum::body::Bytes;

const KIND: u8 = 0x74;
const VERSION: u8 = 1;
const HEADER_BYTES: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Opcode {
    Output,
    SnapshotStart,
    SnapshotChunk,
    SnapshotEnd,
    Resized,
}

#[derive(Debug, PartialEq)]
pub(super) struct TerminalStreamFrame {
    pub opcode: Opcode,
    pub payload: Bytes,
}

impl TerminalStreamFrame {
    pub fn read(frame: Bytes) -> Option<Self> {
        stream_id(&frame)?;
        let opcode = match frame[2] {
            1 => Opcode::Output,
            2 => Opcode::SnapshotStart,
            3 => Opcode::SnapshotChunk,
            4 => Opcode::SnapshotEnd,
            5 => Opcode::Resized,
            _ => return None,
        };
        Some(TerminalStreamFrame {
            opcode,
            payload: frame.slice(HEADER_BYTES..),
        })
    }
}

pub(super) fn stream_id(frame: &[u8]) -> Option<u32> {
    if frame.len() < HEADER_BYTES || frame[..2] != [KIND, VERSION] {
        return None;
    }
    Some(u32::from_le_bytes(frame[4..8].try_into().ok()?))
}

#[cfg(test)]
mod tests {
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;
    use serde_json::Value;

    use super::*;

    #[test]
    fn a_frame_orca_wrote_is_read_back() {
        let vector: Value = serde_json::from_str(include_str!("../../../../fixtures/orca-1.4.319/handshake.json")).unwrap();
        let recorded = vector["orca_to_client_terminal"]["plaintext_b64"].as_str().unwrap();
        let frame = Bytes::from(STANDARD.decode(recorded).unwrap());

        assert_eq!(stream_id(&frame), Some(7));
        assert_eq!(
            TerminalStreamFrame::read(frame.clone()),
            Some(TerminalStreamFrame {
                opcode: Opcode::Output,
                payload: Bytes::from("\x1b[1m你好\r\n"),
            })
        );
        assert_eq!(TerminalStreamFrame::read(frame.slice(..15)), None);
    }
}
