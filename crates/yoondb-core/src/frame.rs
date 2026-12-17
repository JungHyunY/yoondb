use crate::error::{Result, YoonError};

pub const FRAME_HEADER_SIZE: usize = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum FrameType {
    Node = 0x01,
    Edge = 0x02,
    VectorPatch = 0x03,
    Commit = 0x04,
    Checkpoint = 0x05,
}

impl TryFrom<u8> for FrameType {
    type Error = YoonError;

    fn try_from(value: u8) -> Result<Self> {
        match value {
            0x01 => Ok(Self::Node),
            0x02 => Ok(Self::Edge),
            0x03 => Ok(Self::VectorPatch),
            0x04 => Ok(Self::Commit),
            0x05 => Ok(Self::Checkpoint),
            other => Err(YoonError::UnknownFrameType(other)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameHeader {
    pub payload_len: u32,
    pub frame_type: FrameType,
    pub flags: u8,
    pub lsn: u64,
    pub crc32c: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameRecord {
    pub offset: u64,
    pub header: FrameHeader,
    pub payload: Vec<u8>,
}

impl FrameHeader {
    pub fn compute_crc(header_prefix: &[u8; 16], payload: &[u8]) -> u32 {
        let h_crc = crc32c::crc32c(header_prefix);
        crc32c::crc32c_append(h_crc, payload)
    }

    pub fn encode(frame_type: FrameType, flags: u8, lsn: u64, payload: &[u8]) -> Result<[u8; FRAME_HEADER_SIZE]> {
        let payload_len = u32::try_from(payload.len())
            .map_err(|_| YoonError::PayloadTooLarge { size: payload.len() })?;

        let mut prefix = [0u8; 16];
        prefix[0..4].copy_from_slice(&payload_len.to_le_bytes());
        prefix[4] = frame_type as u8;
        prefix[5] = flags;
        // 6..8 reserved
        prefix[8..16].copy_from_slice(&lsn.to_le_bytes());

        let checksum = Self::compute_crc(&prefix, payload);

        let mut out = [0u8; FRAME_HEADER_SIZE];
        out[0..16].copy_from_slice(&prefix);
        out[16..20].copy_from_slice(&checksum.to_le_bytes());
        Ok(out)
    }

    pub fn decode_header(buf: &[u8; FRAME_HEADER_SIZE]) -> Result<Self> {
        let payload_len = u32::from_le_bytes(buf[0..4].try_into().unwrap());
        let frame_type = FrameType::try_from(buf[4])?;
        let flags = buf[5];
        let lsn = u64::from_le_bytes(buf[8..16].try_into().unwrap());
        let crc32c = u32::from_le_bytes(buf[16..20].try_into().unwrap());

        Ok(Self {
            payload_len,
            frame_type,
            flags,
            lsn,
            crc32c,
        })
    }

    pub fn verify_payload(&self, raw_header: &[u8; FRAME_HEADER_SIZE], payload: &[u8]) -> Result<()> {
        let prefix: &[u8; 16] = raw_header[0..16].try_into().unwrap();
        let actual = Self::compute_crc(prefix, payload);
        if actual != self.crc32c {
            return Err(YoonError::ChecksumMismatch {
                expected: self.crc32c,
                actual,
            });
        }
        Ok(())
    }
}