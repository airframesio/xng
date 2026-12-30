//! The outline of an Open Drone ID message pack: enough to say whether
//! the NAN service info is well formed and which message types it holds.
//! Decoding the messages themselves is `xng-odid`'s job.

use alloc::vec::Vec;

use serde::Serialize;

/// Size of every Open Drone ID message.
pub const MESSAGE_SIZE: usize = 25;
/// Most messages a pack may hold.
pub const MAX_MESSAGES: usize = 9;
/// Message type nibble of a message pack.
pub const TYPE_PACK: u8 = 0xF;

/// Why the bytes are not a message pack.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackError {
    TooShort,
    /// First byte's type nibble is not 0xF.
    NotAPack { message_type: u8 },
    /// Single message size other than 25.
    BadMessageSize(u8),
    /// Count of 0 or more than 9.
    BadCount(u8),
    /// Fewer message bytes than the count promises.
    Incomplete { expected: usize, got: usize },
}

/// The header of a message pack and the type of each message in it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PackSummary {
    /// Protocol version nibble of the pack header (0 = F3411-19,
    /// 1 = F3411-20, 2 = F3411-22a).
    pub version: u8,
    /// Type nibble of each message, in order (0 Basic ID, 1 Location,
    /// 2 Authentication, 3 Self-ID, 4 System, 5 Operator ID).
    pub types: Vec<u8>,
    /// Bytes after the last message.
    pub trailing: usize,
}

/// Short name of a message type nibble.
pub fn type_name(t: u8) -> &'static str {
    match t {
        0 => "basic_id",
        1 => "location",
        2 => "auth",
        3 => "self_id",
        4 => "system",
        5 => "operator_id",
        0xF => "pack",
        _ => "unknown",
    }
}

/// Read a pack's header and message types.
pub fn summarize(b: &[u8]) -> Result<PackSummary, PackError> {
    if b.len() < 3 {
        return Err(PackError::TooShort);
    }
    let message_type = b[0] >> 4;
    if message_type != TYPE_PACK {
        return Err(PackError::NotAPack { message_type });
    }
    if b[1] as usize != MESSAGE_SIZE {
        return Err(PackError::BadMessageSize(b[1]));
    }
    let count = b[2] as usize;
    if count == 0 || count > MAX_MESSAGES {
        return Err(PackError::BadCount(b[2]));
    }
    let expected = count * MESSAGE_SIZE;
    let body = &b[3..];
    if body.len() < expected {
        return Err(PackError::Incomplete { expected, got: body.len() });
    }
    Ok(PackSummary {
        version: b[0] & 0x0F,
        types: body[..expected].chunks_exact(MESSAGE_SIZE).map(|m| m[0] >> 4).collect(),
        trailing: body.len() - expected,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summarizes_and_rejects() {
        let mut p = vec![0xF2, 25, 2];
        p.extend([0x02; 25]);
        p.extend([0x12; 25]);
        let s = summarize(&p).unwrap();
        assert_eq!((s.version, s.types.clone(), s.trailing), (2, vec![0, 1], 0));
        p.push(0);
        assert_eq!(summarize(&p).unwrap().trailing, 1);
        assert_eq!(summarize(&p[..40]), Err(PackError::Incomplete { expected: 50, got: 37 }));
        assert_eq!(summarize(&[0x02, 25, 1]), Err(PackError::NotAPack { message_type: 0 }));
        assert_eq!(summarize(&[0xF2, 24, 1]), Err(PackError::BadMessageSize(24)));
        assert_eq!(summarize(&[0xF2, 25, 10]), Err(PackError::BadCount(10)));
    }
}
