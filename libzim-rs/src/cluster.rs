use std::io::Read;

const MAX_BLOBS: u64 = 1_000_000;

#[derive(Debug, PartialEq, Clone, Copy)]
pub enum Compression {
    None = 1,
    Zip = 2,
    Bzip2 = 3,
    Lzma = 4,
    Zstd = 5,
}

#[derive(Debug)]
pub struct Cluster {
    pub compression: Compression,
    pub blob_offsets: Vec<u64>,
    blob_data: Vec<u8>,
}

impl Cluster {
    /// Parse a cluster, allowing at most 1,000,000 blobs.
    pub fn parse(reader: impl Read) -> Result<Self, String> {
        Self::parse_with_max_blobs(reader, MAX_BLOBS)
    }

    /// Parse a cluster, rejecting it if it declares more than `max_blob_count`
    /// blobs. A ZIM archive cannot contain more blobs in one cluster than it
    /// has entries, so readers pass the archive's article count here.
    pub fn parse_with_max_blobs(mut reader: impl Read, max_blob_count: u64) -> Result<Self, String> {
        let mut byte = [0u8; 1];
        reader.read_exact(&mut byte).map_err(|e| e.to_string())?;

        let compression_byte = byte[0];
        let compression_val = compression_byte & 0x0F;
        let is_extended = (compression_byte & 0x10) != 0;

        let compression = match compression_val {
            0 | 1 => Compression::None,
            2 => Compression::Zip,
            3 => Compression::Bzip2,
            4 => Compression::Lzma,
            5 => Compression::Zstd,
            _ => return Err(format!("Invalid compression type: {}", compression_val)),
        };

        match compression {
            Compression::Zip | Compression::Bzip2 | Compression::Lzma => {
                return Err(format!("Unsupported compression type: {:?}", compression));
            }
            Compression::None | Compression::Zstd => {}
        }

        let (blob_offsets, blob_data) = if compression == Compression::Zstd {
            let mut decompressed = Vec::new();
            let mut decoder = zstd::stream::read::Decoder::new(&mut reader)
                .map_err(|e| format!("Failed to create zstd decoder: {}", e))?
                .single_frame();
            decoder
                .read_to_end(&mut decompressed)
                .map_err(|e| format!("Failed to decompress zstd cluster: {}", e))?;
            read_cluster_payload(&mut decompressed.as_slice(), is_extended, max_blob_count)?
        } else {
            read_cluster_payload(&mut reader, is_extended, max_blob_count)?
        };

        Ok(Cluster {
            compression,
            blob_offsets,
            blob_data,
        })
    }

    pub fn blob_count(&self) -> usize {
        if self.blob_offsets.is_empty() {
            0
        } else {
            self.blob_offsets.len() - 1
        }
    }

    pub fn get_blob_size(&self, index: usize) -> Option<u64> {
        if index + 1 >= self.blob_offsets.len() {
            return None;
        }
        Some(self.blob_offsets[index + 1] - self.blob_offsets[index])
    }

    pub fn get_blob(&self, index: usize) -> Option<&[u8]> {
        if index + 1 >= self.blob_offsets.len() {
            return None;
        }
        let base = self.blob_offsets[0];
        let start = (self.blob_offsets[index] - base) as usize;
        let end = (self.blob_offsets[index + 1] - base) as usize;
        self.blob_data.get(start..end)
    }
}

fn read_cluster_payload(
    reader: &mut impl Read,
    is_extended: bool,
    max_blob_count: u64,
) -> Result<(Vec<u64>, Vec<u8>), String> {
    let blob_offsets = if is_extended {
        read_blob_offsets(8, max_blob_count, || {
            let mut buf = [0u8; 8];
            reader.read_exact(&mut buf).map_err(|e| e.to_string())?;
            Ok(u64::from_le_bytes(buf))
        })?
    } else {
        read_blob_offsets(4, max_blob_count, || {
            let mut buf = [0u8; 4];
            reader.read_exact(&mut buf).map_err(|e| e.to_string())?;
            Ok(u64::from(u32::from_le_bytes(buf)))
        })?
    };

    // read_blob_offsets guarantees the offsets are non-decreasing, so the
    // subtraction below and the ones in get_blob/get_blob_size cannot underflow.
    let mut blob_data = Vec::new();
    if !blob_offsets.is_empty() {
        let base = blob_offsets[0];
        let end = *blob_offsets.last().unwrap();
        let data_len = (end - base) as usize;
        blob_data.resize(data_len, 0);
        reader
            .read_exact(&mut blob_data)
            .map_err(|e| format!("Failed to read blob data: {}", e))?;
    }

    Ok((blob_offsets, blob_data))
}

/// Read and validate the blob offset table at the start of a cluster payload.
///
/// `offset_size` is the width of one offset (4, or 8 for extended clusters)
/// and `read_offset` yields the next offset from the payload. The checks match
/// libzim's `Cluster::read_header`.
fn read_blob_offsets(
    offset_size: u64,
    max_blob_count: u64,
    mut read_offset: impl FnMut() -> Result<u64, String>,
) -> Result<Vec<u64>, String> {
    let first_offset = read_offset()?;

    // A first offset equal to one offset width is an empty cluster (no blobs).
    if first_offset != offset_size && first_offset < 2 * offset_size {
        return Err("Error parsing cluster. Offset of the first blob is too small.".to_string());
    }

    if first_offset % offset_size != 0 {
        return Err("Error parsing cluster. Offset of the first blob is not properly aligned.".to_string());
    }

    let count = first_offset / offset_size;
    if count > max_blob_count.saturating_add(1) {
        return Err("Error parsing cluster. Offset of the first blob is too large.".to_string());
    }

    let mut blob_offsets = vec![first_offset];
    let mut prev = first_offset;
    for _ in 1..count {
        let offset = read_offset()?;
        // Equal offsets are allowed: they describe an empty blob.
        if offset < prev {
            return Err("Error parsing cluster. Offsets are not ordered.".to_string());
        }
        blob_offsets.push(offset);
        prev = offset;
    }

    Ok(blob_offsets)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn build_uncompressed_cluster_payload() -> Vec<u8> {
        let mut payload = Vec::new();
        let off0 = 12u32;
        let off1 = 22u32;
        let off2 = 27u32;

        payload.extend_from_slice(&off0.to_le_bytes());
        payload.extend_from_slice(&off1.to_le_bytes());
        payload.extend_from_slice(&off2.to_le_bytes());
        payload.extend(std::iter::repeat(0xAA).take(10));
        payload.extend(std::iter::repeat(0xBB).take(5));
        payload
    }

    fn build_extended_cluster_payload() -> Vec<u8> {
        let mut payload = Vec::new();
        let off0 = 24u64;
        let off1 = 34u64;
        let off2 = 39u64;

        payload.extend_from_slice(&off0.to_le_bytes());
        payload.extend_from_slice(&off1.to_le_bytes());
        payload.extend_from_slice(&off2.to_le_bytes());
        payload.extend(std::iter::repeat(0xAA).take(10));
        payload.extend(std::iter::repeat(0xBB).take(5));
        payload
    }

    #[test]
    fn test_parse_uncompressed_cluster_32bit() {
        let mut data = Vec::new();
        data.push(0x01);
        data.extend(build_uncompressed_cluster_payload());

        let mut reader = Cursor::new(data);
        let cluster = Cluster::parse(&mut reader).expect("Failed to parse cluster");

        assert_eq!(cluster.blob_offsets.len(), 3);
        assert_eq!(cluster.compression, Compression::None);
        assert_eq!(cluster.blob_offsets[0], 12);
        assert_eq!(cluster.blob_offsets[1], 22);
        assert_eq!(cluster.blob_offsets[2], 27);

        assert_eq!(cluster.blob_count(), 2);
        assert_eq!(cluster.get_blob_size(0), Some(10));
        assert_eq!(cluster.get_blob_size(1), Some(5));
        assert_eq!(cluster.get_blob(0), Some(&[0xAA; 10][..]));
        assert_eq!(cluster.get_blob(1), Some(&[0xBB; 5][..]));
    }

    #[test]
    fn test_parse_zstd_cluster() {
        let payload = build_uncompressed_cluster_payload();
        let compressed = zstd::stream::encode_all(payload.as_slice(), 0).expect("Failed to compress test cluster");

        let mut data = Vec::new();
        data.push(0x05); // Zstd, not extended
        data.extend_from_slice(&compressed);

        let mut reader = Cursor::new(data);
        let cluster = Cluster::parse(&mut reader).expect("Failed to parse zstd cluster");

        assert_eq!(cluster.compression, Compression::Zstd);
        assert_eq!(cluster.blob_count(), 2);
        assert_eq!(cluster.get_blob(0), Some(&[0xAA; 10][..]));
        assert_eq!(cluster.get_blob(1), Some(&[0xBB; 5][..]));
    }

    #[test]
    fn test_parse_zstd_cluster_with_trailing_data() {
        // A real ZIM stores clusters contiguously, so the bytes following a
        // zstd frame belong to the next cluster. The decoder must stop at the
        // frame boundary rather than trying to read the trailing data as
        // another concatenated frame.
        let payload = build_uncompressed_cluster_payload();
        let compressed = zstd::stream::encode_all(payload.as_slice(), 0).expect("Failed to compress test cluster");

        let mut data = Vec::new();
        data.push(0x05); // Zstd, not extended
        data.extend_from_slice(&compressed);
        // Trailing bytes that are NOT a valid zstd frame (e.g. the next cluster).
        data.push(0x05);
        data.extend_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]);

        let mut reader = Cursor::new(data);
        let cluster = Cluster::parse(&mut reader).expect("Failed to parse zstd cluster");

        assert_eq!(cluster.blob_count(), 2);
        assert_eq!(cluster.get_blob(0), Some(&[0xAA; 10][..]));
        assert_eq!(cluster.get_blob(1), Some(&[0xBB; 5][..]));
    }

    #[test]
    fn test_parse_compressed_cluster_info() {
        let payload = build_extended_cluster_payload();
        let compressed = zstd::stream::encode_all(payload.as_slice(), 0).expect("Failed to compress test cluster");

        let mut data = Vec::new();
        data.push(0x15); // Zstd (5) | Extended (0x10)
        data.extend_from_slice(&compressed);

        let mut reader = Cursor::new(data);
        let cluster = Cluster::parse(&mut reader).expect("Failed to parse cluster");

        assert_eq!(cluster.blob_count(), 2);
        assert_eq!(cluster.get_blob(0), Some(&[0xAA; 10][..]));
    }

    #[test]
    fn test_unsupported_compression() {
        let data = vec![0x04]; // Lzma
        let mut reader = Cursor::new(data);
        let result = Cluster::parse(&mut reader);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("Unsupported compression"));
    }

    fn u32_payload(offsets: &[u32], blob_data: &[u8]) -> Vec<u8> {
        let mut payload: Vec<u8> = offsets.iter().flat_map(|o| o.to_le_bytes()).collect();
        payload.extend_from_slice(blob_data);
        payload
    }

    fn u64_payload(offsets: &[u64], blob_data: &[u8]) -> Vec<u8> {
        let mut payload: Vec<u8> = offsets.iter().flat_map(|o| o.to_le_bytes()).collect();
        payload.extend_from_slice(blob_data);
        payload
    }

    fn parse_raw(compression_byte: u8, payload: &[u8], max_blob_count: u64) -> Result<Cluster, String> {
        let mut data = vec![compression_byte];
        data.extend_from_slice(payload);
        Cluster::parse_with_max_blobs(Cursor::new(data), max_blob_count)
    }

    fn assert_err_contains(result: Result<Cluster, String>, expected: &str) {
        match result {
            Ok(cluster) => panic!("expected error containing {expected:?}, got {cluster:?}"),
            Err(e) => assert!(
                e.contains(expected),
                "expected error containing {expected:?}, got {e:?}"
            ),
        }
    }

    #[test]
    fn test_empty_cluster() {
        let cluster = parse_raw(0x01, &u32_payload(&[4], &[]), MAX_BLOBS).expect("empty u32 cluster");
        assert_eq!(cluster.blob_count(), 0);
        assert_eq!(cluster.get_blob(0), None);
        assert_eq!(cluster.get_blob_size(0), None);

        let cluster = parse_raw(0x11, &u64_payload(&[8], &[]), MAX_BLOBS).expect("empty u64 cluster");
        assert_eq!(cluster.blob_count(), 0);
        assert_eq!(cluster.get_blob(0), None);

        // An empty cluster is valid even when the archive has no entries.
        let cluster = parse_raw(0x01, &u32_payload(&[4], &[]), 0).expect("empty cluster, no entries");
        assert_eq!(cluster.blob_count(), 0);
    }

    #[test]
    fn test_first_offset_too_small() {
        for first in [0u32, 2] {
            assert_err_contains(parse_raw(0x01, &u32_payload(&[first], &[]), MAX_BLOBS), "too small");
        }
        for first in [0u64, 12] {
            assert_err_contains(parse_raw(0x11, &u64_payload(&[first], &[]), MAX_BLOBS), "too small");
        }
    }

    #[test]
    fn test_first_offset_not_aligned() {
        // 10 is past the "too small" threshold (8) for 4-byte offsets but not a multiple of 4.
        let payload = u32_payload(&[10, 12], &[0; 4]);
        assert_err_contains(parse_raw(0x01, &payload, MAX_BLOBS), "not properly aligned");

        let payload = u64_payload(&[20, 24, 24], &[0; 8]);
        assert_err_contains(parse_raw(0x11, &payload, MAX_BLOBS), "not properly aligned");
    }

    #[test]
    fn test_unordered_offsets_rejected() {
        let payload = u32_payload(&[12, 20, 16], &[0; 8]);
        assert_err_contains(parse_raw(0x01, &payload, MAX_BLOBS), "not ordered");

        let payload = u64_payload(&[24, 40, 32], &[0; 16]);
        assert_err_contains(parse_raw(0x11, &payload, MAX_BLOBS), "not ordered");
    }

    #[test]
    fn test_unordered_offsets_rejected_in_zstd_cluster() {
        let payload = u32_payload(&[12, 20, 16], &[0; 8]);
        let compressed = zstd::stream::encode_all(payload.as_slice(), 0).expect("Failed to compress test cluster");
        assert_err_contains(parse_raw(0x05, &compressed, MAX_BLOBS), "not ordered");
    }

    #[test]
    fn test_equal_offsets_are_empty_blobs() {
        let payload = u32_payload(&[16, 16, 19, 19], &[1, 2, 3]);
        let cluster = parse_raw(0x01, &payload, MAX_BLOBS).expect("equal offsets are allowed");
        assert_eq!(cluster.blob_count(), 3);
        assert_eq!(cluster.get_blob(0), Some(&[][..]));
        assert_eq!(cluster.get_blob(1), Some(&[1, 2, 3][..]));
        assert_eq!(cluster.get_blob(2), Some(&[][..]));
        assert_eq!(cluster.get_blob_size(0), Some(0));
    }

    #[test]
    fn test_max_blob_count() {
        let payload = build_uncompressed_cluster_payload(); // 2 blobs
        assert_err_contains(parse_raw(0x01, &payload, 1), "too large");

        let cluster = parse_raw(0x01, &payload, 2).expect("2 blobs within a limit of 2");
        assert_eq!(cluster.blob_count(), 2);

        let payload = build_extended_cluster_payload(); // 2 blobs
        assert_err_contains(parse_raw(0x11, &payload, 1), "too large");
        assert!(parse_raw(0x11, &payload, 2).is_ok());
    }
}
