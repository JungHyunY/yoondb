use half::f16;

use crate::error::{Result, YoonError};

#[derive(Debug, Clone, PartialEq)]
pub struct VectorPatch {
    pub node_id: String,
    pub node_lsn: u64,
    pub model_id: String,
    pub values: Vec<f16>,
}

impl VectorPatch {
    pub fn from_f32(
        node_id: impl Into<String>,
        node_lsn: u64,
        model_id: impl Into<String>,
        raw: &[f32],
    ) -> Self {
        Self {
            node_id: node_id.into(),
            node_lsn,
            model_id: model_id.into(),
            values: normalize_to_f16(raw),
        }
    }
    
    pub fn encode(&self) -> Result<Vec<u8>> {
        let node_bytes = self.node_id.as_bytes();
        let model_bytes = self.model_id.as_bytes();

        let node_len = u16::try_from(node_bytes.len())
            .map_err(|_| YoonError::InvalidVectorPatch("node_id exceeds u16::MAX"))?;
        let model_len = u16::try_from(model_bytes.len())
            .map_err(|_| YoonError::InvalidVectorPatch("model_id exceeds u16::MAX"))?;
        let dim = u32::try_from(self.values.len())
            .map_err(|_| YoonError::InvalidVectorPatch("vector dim exceeds u32::MAX"))?;
        
        let total = 2 + node_bytes.len() + 8 + 2 + model_bytes.len() + 4 + self.values.len() * 2;
        let mut out = Vec::with_capacity(total);

        out.extend_from_slice(&node_len.to_le_bytes());
        out.extend_from_slice(node_bytes);
        out.extend_from_slice(&self.node_lsn.to_le_bytes());
        out.extend_from_slice(&model_len.to_le_bytes());
        out.extend_from_slice(model_bytes);
        out.extend_from_slice(&dim.to_le_bytes());
        for v in &self.values {
            out.extend_from_slice(&v.to_le_bytes());
        }

        Ok(out)
    }

    pub fn decode(buf: &[u8]) -> Result<Self> {
        let mut pos = 0usize;

        let node_len = u16::from_le_bytes(read_exact(buf, &mut pos, 2)?.try_into().unwrap()) as usize;
        let node_id = std::str::from_utf8(read_exact(buf, &mut pos, node_len)?)
            .map_err(|_| YoonError::InvalidVectorPatch("invalid utf8 node_id"))?
            .to_string();

        let node_lsn = u64::from_le_bytes(read_exact(buf, &mut pos, 8)?.try_into().unwrap());

        let model_len = u16::from_le_bytes(read_exact(buf, &mut pos, 2)?.try_into().unwrap()) as usize;
        let model_id = std::str::from_utf8(read_exact(buf, &mut pos, model_len)?)
            .map_err(|_| YoonError::InvalidVectorPatch("invalid utf8 model_id"))?
            .to_string();

        let dim = u32::from_le_bytes(read_exact(buf, &mut pos, 4)?.try_into().unwrap()) as usize;
        let vec_bytes = read_exact(buf, &mut pos, dim * 2)?;
        if pos != buf.len() {
            return Err(YoonError::InvalidVectorPatch("trailing bytes in vector patch"));
        }

        let mut values = Vec::with_capacity(dim);
        for chunk in vec_bytes.chunks_exact(2) {
            values.push(f16::from_le_bytes([chunk[0], chunk[1]]));
        }

        Ok(Self {
            node_id,
            node_lsn,
            model_id,
            values,
        })
    }
}

fn read_exact<'a>(buf: &'a [u8], pos: &mut usize, n: usize) -> Result<&'a [u8]> {
    let end = pos
        .checked_add(n)
        .ok_or(YoonError::InvalidVectorPatch("offset overflow"))?;
    if end > buf.len() {
        return Err(YoonError::InvalidVectorPatch("unexpected EOF"));
    }
    let slice = &buf[*pos..end];
    *pos = end;
    Ok(slice)
}

pub fn normalize_f32(raw: &[f32]) -> Vec<f32> {
    let norm = raw
        .iter()
        .map(|&x| (x as f64) * (x as f64))
        .sum::<f64>()
        .sqrt();
    if norm == 0.0 || !norm.is_finite() {
        return vec![0.0; raw.len()];
    }
    raw.iter().map(|&x| (x as f64 / norm) as f32).collect()
}

pub fn normalize_to_f16(raw: &[f32]) -> Vec<f16> {
    normalize_f32(raw)
        .into_iter()
        .map(f16::from_f32)
        .collect()
}

/// 4-way 언롤링 내적 (LLVM 자동 SIMD 벡터화 유도, 사전 L2 정규화 기준 = 코사인 유사도)
pub fn dot_f32_f16(query_norm: &[f32], stored_f16: &[f16]) -> f32 {
    if query_norm.is_empty() || query_norm.len() != stored_f16.len() {
        return 0.0;
    }

    let mut acc0 = 0.0f32;
    let mut acc1 = 0.0f32;
    let mut acc2 = 0.0f32;
    let mut acc3 = 0.0f32;

    let q_chunks = query_norm.chunks_exact(4);
    let s_chunks = stored_f16.chunks_exact(4);
    let q_rem = q_chunks.remainder();
    let s_rem = s_chunks.remainder();

    for (q, s) in q_chunks.zip(s_chunks) {
        acc0 += q[0] * s[0].to_f32();
        acc1 += q[1] * s[1].to_f32();
        acc2 += q[2] * s[2].to_f32();
        acc3 += q[3] * s[3].to_f32();
    }

    let mut sum = (acc0 + acc1) + (acc2 + acc3);
    for (&q, &s) in q_rem.iter().zip(s_rem.iter()) {
        sum += q * s.to_f32();
    }
    sum
}