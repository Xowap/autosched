//! zstd framing of every object we upload (level 3, `docs/spec/07-replication.md`).

use crate::error::Error;

/// Compression level of the spec.
pub const LEVEL: i32 = 3;

/// Compresses `data` into a zstd frame.
pub fn compress(data: &[u8]) -> Result<Vec<u8>, Error> {
    zstd::stream::encode_all(data, LEVEL).map_err(|source| Error::Compression {
        operation: "compress",
        source,
    })
}

/// Decompresses a zstd frame previously written by [`compress`].
pub fn decompress(data: &[u8]) -> Result<Vec<u8>, Error> {
    zstd::stream::decode_all(data).map_err(|source| Error::Compression {
        operation: "decompress",
        source,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        let data = vec![7u8; 100_000];
        let compressed = compress(&data).expect("compress");
        assert!(
            compressed.len() < data.len() / 10,
            "repetitive data shrinks"
        );
        assert_eq!(decompress(&compressed).expect("decompress"), data);
    }

    #[test]
    fn rejects_foreign_bytes() {
        assert!(decompress(b"not zstd").is_err());
    }
}
