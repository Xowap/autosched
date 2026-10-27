//! `f32` little-endian blob encoding for the `embedding.vector` column.

use crate::error::{Error, Result};

/// Encode a vector as little-endian `f32` bytes.
pub fn encode_f32_le(vector: &[f32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(vector.len() * 4);
    for value in vector {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    bytes
}

/// Decode little-endian `f32` bytes.
///
/// Fails with [`Error::InvalidVector`] when the blob length is not a multiple
/// of 4.
pub fn decode_f32_le(bytes: &[u8]) -> Result<Vec<f32>> {
    if !bytes.len().is_multiple_of(4) {
        return Err(Error::InvalidVector { bytes: bytes.len() });
    }
    let (chunks, _rest) = bytes.as_chunks::<4>();
    Ok(chunks
        .iter()
        .map(|chunk| f32::from_le_bytes(*chunk))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let vector = vec![0.0, 1.5, -2.25, f32::MIN, f32::MAX];
        let bytes = encode_f32_le(&vector);
        assert_eq!(bytes.len(), vector.len() * 4);
        assert_eq!(decode_f32_le(&bytes).expect("round trip"), vector);
    }

    #[test]
    fn encoding_is_little_endian() {
        assert_eq!(encode_f32_le(&[1.0]), vec![0x00, 0x00, 0x80, 0x3f]);
    }

    #[test]
    fn empty_vector_round_trips() {
        assert_eq!(encode_f32_le(&[]), Vec::<u8>::new());
        assert_eq!(decode_f32_le(&[]).expect("empty blob"), Vec::<f32>::new());
    }

    #[test]
    fn rejects_misaligned_length() {
        for len in [1, 2, 3, 5, 7] {
            assert!(decode_f32_le(&vec![0; len]).is_err());
        }
    }
}
