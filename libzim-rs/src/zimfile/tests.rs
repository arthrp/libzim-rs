use super::*;
use crate::zimheader::{HEADER_SIZE, ZIM_MAGIC_NUMBER};
use std::io::Cursor;

fn append_checksum(data: &mut Vec<u8>) {
    let checksum_pos = data.len() as u64;
    data[72..80].copy_from_slice(&checksum_pos.to_le_bytes());
    let mut hasher = Md5::new();
    hasher.update(data.as_slice());
    let digest = hasher.finalize();
    data.extend_from_slice(&digest);
}

fn empty_zim_archive_content() -> Vec<u8> {
    let mut data = vec![0u8; HEADER_SIZE];
    data[0..4].copy_from_slice(b"ZIM\x04");
    data[4] = 0x05;

    let pos = 0x51_u64;
    data[32..40].copy_from_slice(&pos.to_le_bytes());
    data[40..48].copy_from_slice(&pos.to_le_bytes());
    data[48..56].copy_from_slice(&pos.to_le_bytes());
    data[56..64].copy_from_slice(&0x50_u64.to_le_bytes());
    data[72..80].copy_from_slice(&pos.to_le_bytes());

    data.push(0);
    data.extend_from_slice(&[
        0x9f, 0x3e, 0xcd, 0x95, 0x46, 0xf6, 0xc5, 0x3b, 0x35, 0xb4, 0xc6, 0xd4, 0xc0, 0x8e, 0xd0, 0x66,
    ]);
    data
}

fn pad_to(data: &mut Vec<u8>, offset: u64) {
    while data.len() < offset as usize {
        data.push(0);
    }
}

fn ensure_empty_mime(data: &mut Vec<u8>) {
    pad_to(data, 81);
    data[80] = 0;
}

/// Append a content dirent at the end of `data` and return its offset.
fn push_content_dirent(data: &mut Vec<u8>, ns: u8, url: &str, cluster: u32, blob: u32) -> u64 {
    let offset = data.len() as u64;
    data.extend_from_slice(&0u16.to_le_bytes()); // mime type
    data.push(0); // parameter length
    data.push(ns);
    data.extend_from_slice(&0u32.to_le_bytes()); // revision
    data.extend_from_slice(&cluster.to_le_bytes());
    data.extend_from_slice(&blob.to_le_bytes());
    data.extend_from_slice(url.as_bytes());
    data.extend_from_slice(b"\0\0"); // url terminator, empty title
    offset
}

fn write_header(data: &mut Vec<u8>) {
    let magic = ZIM_MAGIC_NUMBER.to_le_bytes();
    data[0..4].copy_from_slice(&magic);
    let mime_list_pos = 80_u64.to_le_bytes();
    data[56..64].copy_from_slice(&mime_list_pos);
    data[40..48].copy_from_slice(&u64::MAX.to_le_bytes());
    ensure_empty_mime(data);
}

#[test]
fn test_parse_bytes_less_than_80_bytes() {
    let data = vec![0u8; 79];
    let result = ZimFile::parse_bytes(Cursor::new(data));
    assert!(result.is_err());
    assert_eq!(result.unwrap_err(), "failed to fill whole buffer");
}

#[test]
fn test_parse_mime_types() {
    let mut data = vec![0u8; HEADER_SIZE];
    let magic = ZIM_MAGIC_NUMBER.to_le_bytes();
    data[0..4].copy_from_slice(&magic);
    let mime_list_pos = 80_u64.to_le_bytes();
    data[56..64].copy_from_slice(&mime_list_pos);
    data[40..48].copy_from_slice(&u64::MAX.to_le_bytes());

    let path_ptr_pos = 100_u64.to_le_bytes();
    data[32..40].copy_from_slice(&path_ptr_pos);

    let cluster_ptr_pos = 120_u64.to_le_bytes();
    data[48..56].copy_from_slice(&cluster_ptr_pos);

    let mime_data = b"text/html\0image/png\0";
    data.extend_from_slice(mime_data);
    append_checksum(&mut data);

    let result = ZimFile::parse_bytes(Cursor::new(data));
    assert!(result.is_ok(), "Parse failed: {:?}", result.err());
    let zim = result.unwrap();
    assert_eq!(zim.mime_types.len(), 2);
    assert_eq!(zim.mime_types[0], "text/html");
    assert_eq!(zim.mime_types[1], "image/png");
}

#[test]
fn test_parse_cluster_pointers() {
    let mut data = vec![0u8; HEADER_SIZE];
    write_header(&mut data);

    // One entry so that each cluster may hold one blob.
    data[24..28].copy_from_slice(&1_u32.to_le_bytes());
    let cluster_count = 2_u32.to_le_bytes();
    data[28..32].copy_from_slice(&cluster_count);

    let path_ptr_pos = 90_u64.to_le_bytes();
    data[32..40].copy_from_slice(&path_ptr_pos);

    let cluster_ptr_pos = 100_u64.to_le_bytes();
    data[48..56].copy_from_slice(&cluster_ptr_pos);

    pad_to(&mut data, 90);
    pad_to(&mut data, 100);
    data.extend_from_slice(&[0u8; 16]);

    let c0_offset = data.len() as u64;
    let c1_offset = c0_offset + 20;

    data[100..108].copy_from_slice(&c0_offset.to_le_bytes());
    data[108..116].copy_from_slice(&c1_offset.to_le_bytes());

    data.push(0x01);
    data.extend_from_slice(&8u32.to_le_bytes());
    data.extend_from_slice(&10u32.to_le_bytes());
    data.extend(vec![0xAA, 0xBB]);

    while data.len() < c1_offset as usize {
        data.push(0);
    }

    let mut zstd_payload = Vec::new();
    zstd_payload.extend_from_slice(&16u64.to_le_bytes());
    zstd_payload.extend_from_slice(&18u64.to_le_bytes());
    zstd_payload.extend(vec![0xCC, 0xDD]);
    let zstd_compressed =
        zstd::stream::encode_all(zstd_payload.as_slice(), 0).expect("Failed to compress test cluster");
    data.push(0x15);
    data.extend_from_slice(&zstd_compressed);

    let d0_ptr = push_content_dirent(&mut data, b'C', "a", 0, 0);
    data[90..98].copy_from_slice(&d0_ptr.to_le_bytes());

    append_checksum(&mut data);
    let zim = ZimFile::parse_bytes(Cursor::new(data)).expect("Parse failed");

    assert_eq!(zim.header.cluster_count, 2);
    assert_eq!(zim.cluster_pointers.len(), 2);
    assert_eq!(zim.cluster_pointers[0], c0_offset);
    assert_eq!(zim.cluster_pointers[1], c1_offset);
    assert_eq!(zim.cached_cluster_count(), 0);

    assert_eq!(zim.get_blob(0, 0), Some(vec![0xAA, 0xBB]));
    assert_eq!(zim.get_blob(1, 0), Some(vec![0xCC, 0xDD]));
    assert_eq!(zim.cluster_compression(0), Some(Compression::None));
    assert_eq!(zim.cluster_compression(1), Some(Compression::Zstd));
    assert_eq!(zim.cached_cluster_count(), 2);
}

#[test]
fn test_parse_dirent_pointers_and_dirents() {
    let mut data = vec![0u8; HEADER_SIZE];
    write_header(&mut data);

    let article_count = 2_u32.to_le_bytes();
    data[24..28].copy_from_slice(&article_count);

    let path_ptr_pos = 90_u64.to_le_bytes();
    data[32..40].copy_from_slice(&path_ptr_pos);

    let cluster_ptr_pos = 120_u64.to_le_bytes();
    data[48..56].copy_from_slice(&cluster_ptr_pos);

    pad_to(&mut data, 90);
    let d0_ptr = 150_u64;
    let d1_ptr = 200_u64;
    data.extend_from_slice(&d0_ptr.to_le_bytes());
    data.extend_from_slice(&d1_ptr.to_le_bytes());

    pad_to(&mut data, 120);

    pad_to(&mut data, d0_ptr);
    data.extend_from_slice(&1u16.to_le_bytes());
    data.push(0);
    data.push(b'C');
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(b"u0\0t0\0");

    while data.len() < d1_ptr as usize {
        data.push(0);
    }
    data.extend_from_slice(&1u16.to_le_bytes());
    data.push(0);
    data.push(b'C');
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&1u32.to_le_bytes());
    data.extend_from_slice(b"u1\0t1\0");

    let cluster_count = 0_u32.to_le_bytes();
    data[28..32].copy_from_slice(&cluster_count);

    append_checksum(&mut data);
    let zim = ZimFile::parse_bytes(Cursor::new(data)).expect("Parse failed");

    assert_eq!(zim.header.article_count, 2);
    assert_eq!(zim.dirent_pointers.len(), 2);
    assert_eq!(zim.dirent_pointers[0], d0_ptr);
    assert_eq!(zim.dirent_pointers[1], d1_ptr);
    assert_eq!(zim.dirents.len(), 2);
    assert_eq!(zim.dirents[0].url, "u0");
    assert_eq!(zim.dirents[1].url, "u1");
}

#[test]
fn test_get_content() {
    let mut data = vec![0u8; HEADER_SIZE];
    write_header(&mut data);

    let article_count = 1_u32.to_le_bytes();
    data[24..28].copy_from_slice(&article_count);

    let cluster_count = 1_u32.to_le_bytes();
    data[28..32].copy_from_slice(&cluster_count);

    let path_ptr_pos = 100_u64.to_le_bytes();
    data[32..40].copy_from_slice(&path_ptr_pos);

    let cluster_ptr_pos = 108_u64.to_le_bytes();
    data[48..56].copy_from_slice(&cluster_ptr_pos);

    pad_to(&mut data, 100);
    let d0_ptr = 130_u64;
    data.extend_from_slice(&d0_ptr.to_le_bytes());

    pad_to(&mut data, 108);
    data.extend_from_slice(&[0u8; 8]);

    let c0_offset = data.len() as u64;
    data[108..116].copy_from_slice(&c0_offset.to_le_bytes());

    data.push(0x01);
    data.extend_from_slice(&8u32.to_le_bytes());
    data.extend_from_slice(&13u32.to_le_bytes());
    data.extend(b"hello");

    pad_to(&mut data, d0_ptr);

    data.extend_from_slice(&1u16.to_le_bytes());
    data.push(0);
    data.push(b'C');
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(b"article\0Article\0");

    append_checksum(&mut data);
    let zim = ZimFile::parse_bytes(Cursor::new(data)).expect("Parse failed");

    let content = zim.get_content(&zim.dirents[0]).expect("content");
    assert_eq!(content, b"hello");
    assert_eq!(zim.get_mime_type(zim.dirents[0].mime_type), None);
}

#[test]
fn test_metadata() {
    use crate::dirent::REDIRECT_MIME_TYPE;

    let mut data = vec![0u8; HEADER_SIZE];
    write_header(&mut data);

    let article_count = 3_u32.to_le_bytes();
    data[24..28].copy_from_slice(&article_count);

    let cluster_count = 1_u32.to_le_bytes();
    data[28..32].copy_from_slice(&cluster_count);

    let path_ptr_pos = 100_u64.to_le_bytes();
    data[32..40].copy_from_slice(&path_ptr_pos);

    let cluster_ptr_pos = 124_u64.to_le_bytes();
    data[48..56].copy_from_slice(&cluster_ptr_pos);

    pad_to(&mut data, 100);
    let d0_ptr = 157_u64;
    let d1_ptr = 184_u64;
    let d2_ptr = 213_u64;

    data.extend_from_slice(&d0_ptr.to_le_bytes());
    data.extend_from_slice(&d1_ptr.to_le_bytes());
    data.extend_from_slice(&d2_ptr.to_le_bytes());

    pad_to(&mut data, 124);
    data.extend_from_slice(&[0u8; 8]);

    let c0_offset = data.len() as u64;
    data[124..132].copy_from_slice(&c0_offset.to_le_bytes());

    data.push(0x01);
    data.extend_from_slice(&12u32.to_le_bytes());
    data.extend_from_slice(&17u32.to_le_bytes());
    data.extend_from_slice(&24u32.to_le_bytes());
    data.extend_from_slice(b"Kiwix");
    data.extend_from_slice(b"Offline");

    pad_to(&mut data, d0_ptr);
    data.extend_from_slice(&1u16.to_le_bytes());
    data.push(0);
    data.push(b'M');
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(b"Publisher\0\0");

    pad_to(&mut data, d1_ptr);
    data.extend_from_slice(&1u16.to_le_bytes());
    data.push(0);
    data.push(b'M');
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&1u32.to_le_bytes());
    data.extend_from_slice(b"Description\0\0");

    pad_to(&mut data, d2_ptr);
    data.extend_from_slice(&REDIRECT_MIME_TYPE.to_le_bytes());
    data.push(0);
    data.push(b'M');
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(b"Title\0\0");

    append_checksum(&mut data);
    let zim = ZimFile::parse_bytes(Cursor::new(data)).expect("Parse failed");

    let mut keys = zim.metadata_keys();
    keys.sort();
    assert_eq!(keys, vec!["Description", "Publisher", "Title"]);

    assert_eq!(zim.get_metadata_str("Publisher"), Some("Kiwix".to_string()));
    assert_eq!(zim.get_metadata_str("Description"), Some("Offline".to_string()));
    assert_eq!(zim.get_metadata_str("Title"), Some("Kiwix".to_string()));
    assert_eq!(zim.get_metadata_str("Unknown"), None);
    assert_eq!(zim.get_metadata("Publisher"), Some(b"Kiwix".to_vec()));
}

#[test]
fn test_cache_eviction() {
    let mut data = vec![0u8; HEADER_SIZE];
    write_header(&mut data);

    // One entry so that each cluster may hold one blob.
    data[24..28].copy_from_slice(&1_u32.to_le_bytes());
    let cluster_count = 2_u32.to_le_bytes();
    data[28..32].copy_from_slice(&cluster_count);

    let path_ptr_pos = 90_u64.to_le_bytes();
    data[32..40].copy_from_slice(&path_ptr_pos);

    let cluster_ptr_pos = 100_u64.to_le_bytes();
    data[48..56].copy_from_slice(&cluster_ptr_pos);

    pad_to(&mut data, 90);
    pad_to(&mut data, 100);
    data.extend_from_slice(&[0u8; 16]);

    let c0_offset = data.len() as u64;
    let c1_offset = c0_offset + 24;

    data[100..108].copy_from_slice(&c0_offset.to_le_bytes());
    data[108..116].copy_from_slice(&c1_offset.to_le_bytes());

    data.push(0x01);
    data.extend_from_slice(&8u32.to_le_bytes());
    data.extend_from_slice(&13u32.to_le_bytes());
    data.extend(b"first");

    pad_to(&mut data, c1_offset);

    data.push(0x01);
    data.extend_from_slice(&8u32.to_le_bytes());
    data.extend_from_slice(&14u32.to_le_bytes());
    data.extend(b"second");

    let d0_ptr = push_content_dirent(&mut data, b'C', "a", 0, 0);
    data[90..98].copy_from_slice(&d0_ptr.to_le_bytes());

    append_checksum(&mut data);
    let zim = ZimFile::parse_bytes_with_cache_capacity(Cursor::new(data), 1).expect("Parse failed");

    assert_eq!(zim.get_blob(0, 0), Some(b"first".to_vec()));
    assert_eq!(zim.cached_cluster_count(), 1);

    assert_eq!(zim.get_blob(1, 0), Some(b"second".to_vec()));
    assert_eq!(zim.cached_cluster_count(), 1);

    assert_eq!(zim.get_blob(0, 0), Some(b"first".to_vec()));
    assert_eq!(zim.get_blob(1, 0), Some(b"second".to_vec()));
}

#[test]
fn test_empty_zim_checksum_valid() {
    let data = empty_zim_archive_content();
    let zim = ZimFile::parse_bytes(Cursor::new(data)).expect("Parse failed");

    assert!(zim.has_checksum());
    assert!(zim.check());
    assert!(zim.check_integrity(IntegrityCheck::Checksum));
    assert_eq!(zim.get_checksum(), Some("9f3ecd9546f6c53b35b4c6d4c08ed066".to_string()));
}

#[test]
fn test_empty_zim_wrong_checksum() {
    let mut data = empty_zim_archive_content();
    let last = data.len() - 1;
    data[last] ^= 0xff;

    let zim = ZimFile::parse_bytes(Cursor::new(data)).expect("Parse failed");
    assert!(!zim.check());
    assert!(!zim.check_integrity(IntegrityCheck::Checksum));
}

#[test]
fn test_bad_checksum_size_rejected_on_open() {
    let mut data = empty_zim_archive_content();
    data.pop();

    let result = ZimFile::parse_bytes(Cursor::new(data));
    assert!(result.is_err());
    assert_eq!(result.unwrap_err(), "Zim file is of bad size or corrupted.");
}

#[test]
fn test_no_checksum_returns_false() {
    let mut data = vec![0u8; HEADER_SIZE];
    data[0..4].copy_from_slice(b"ZIM\x04");
    let mime_list_pos = 72_u64.to_le_bytes();
    data[56..64].copy_from_slice(&mime_list_pos);
    data[40..48].copy_from_slice(&u64::MAX.to_le_bytes());
    let path_ptr_pos = 80_u64.to_le_bytes();
    data[32..40].copy_from_slice(&path_ptr_pos);
    let cluster_ptr_pos = 80_u64.to_le_bytes();
    data[48..56].copy_from_slice(&cluster_ptr_pos);

    let zim = ZimFile::parse_bytes(Cursor::new(data)).expect("Parse failed");
    assert!(!zim.has_checksum());
    assert!(!zim.check());
    assert_eq!(zim.get_checksum(), None);
}

#[test]
fn test_check_dirent_ptrs() {
    let mut data = vec![0u8; HEADER_SIZE];
    write_header(&mut data);

    let article_count = 1_u32.to_le_bytes();
    data[24..28].copy_from_slice(&article_count);

    let path_ptr_pos = 90_u64.to_le_bytes();
    data[32..40].copy_from_slice(&path_ptr_pos);
    let cluster_ptr_pos = 98_u64.to_le_bytes();
    data[48..56].copy_from_slice(&cluster_ptr_pos);

    pad_to(&mut data, 90);
    let d0_ptr = 150_u64;
    data.extend_from_slice(&d0_ptr.to_le_bytes());

    pad_to(&mut data, 98);

    pad_to(&mut data, d0_ptr);
    data.extend_from_slice(&1u16.to_le_bytes());
    data.push(0);
    data.push(b'A');
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(b"a\0a\0");

    append_checksum(&mut data);
    let zim = ZimFile::parse_bytes(Cursor::new(data)).expect("Parse failed");
    assert!(zim.check_integrity(IntegrityCheck::DirentPtrs));
}

#[test]
fn test_check_dirent_ptrs_invalid() {
    let mut data = vec![0u8; HEADER_SIZE];
    write_header(&mut data);

    let article_count = 1_u32.to_le_bytes();
    data[24..28].copy_from_slice(&article_count);
    let path_ptr_pos = 90_u64.to_le_bytes();
    data[32..40].copy_from_slice(&path_ptr_pos);
    let cluster_ptr_pos = 98_u64.to_le_bytes();
    data[48..56].copy_from_slice(&cluster_ptr_pos);

    pad_to(&mut data, 90);
    data.extend_from_slice(&10_u64.to_le_bytes());

    pad_to(&mut data, 98);

    append_checksum(&mut data);
    let zim = ZimFile::parse_bytes(Cursor::new(data)).expect("Parse failed");
    assert!(!zim.check_integrity(IntegrityCheck::DirentPtrs));
}

#[test]
fn test_check_dirent_order() {
    let mut data = vec![0u8; HEADER_SIZE];
    write_header(&mut data);

    let article_count = 2_u32.to_le_bytes();
    data[24..28].copy_from_slice(&article_count);
    let path_ptr_pos = 90_u64.to_le_bytes();
    data[32..40].copy_from_slice(&path_ptr_pos);
    let cluster_ptr_pos = 106_u64.to_le_bytes();
    data[48..56].copy_from_slice(&cluster_ptr_pos);

    pad_to(&mut data, 90);
    let d0_ptr = 150_u64;
    let d1_ptr = 180_u64;
    data.extend_from_slice(&d0_ptr.to_le_bytes());
    data.extend_from_slice(&d1_ptr.to_le_bytes());

    pad_to(&mut data, 106);

    pad_to(&mut data, d0_ptr);
    data.extend_from_slice(&1u16.to_le_bytes());
    data.push(0);
    data.push(b'A');
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(b"a\0a\0");

    while data.len() < d1_ptr as usize {
        data.push(0);
    }
    data.extend_from_slice(&1u16.to_le_bytes());
    data.push(0);
    data.push(b'A');
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(b"b\0b\0");

    append_checksum(&mut data);
    let zim = ZimFile::parse_bytes(Cursor::new(data)).expect("Parse failed");
    assert!(zim.check_integrity(IntegrityCheck::DirentOrder));
}

#[test]
fn test_check_dirent_order_invalid() {
    let mut data = vec![0u8; HEADER_SIZE];
    write_header(&mut data);

    let article_count = 2_u32.to_le_bytes();
    data[24..28].copy_from_slice(&article_count);
    let path_ptr_pos = 90_u64.to_le_bytes();
    data[32..40].copy_from_slice(&path_ptr_pos);
    let cluster_ptr_pos = 106_u64.to_le_bytes();
    data[48..56].copy_from_slice(&cluster_ptr_pos);

    pad_to(&mut data, 90);
    let d0_ptr = 150_u64;
    let d1_ptr = 180_u64;
    data.extend_from_slice(&d0_ptr.to_le_bytes());
    data.extend_from_slice(&d1_ptr.to_le_bytes());

    pad_to(&mut data, 106);

    pad_to(&mut data, d0_ptr);
    data.extend_from_slice(&1u16.to_le_bytes());
    data.push(0);
    data.push(b'A');
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(b"b\0b\0");

    pad_to(&mut data, d1_ptr);
    data.extend_from_slice(&1u16.to_le_bytes());
    data.push(0);
    data.push(b'A');
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(b"a\0a\0");

    append_checksum(&mut data);
    let zim = ZimFile::parse_bytes(Cursor::new(data)).expect("Parse failed");
    assert!(!zim.check_integrity(IntegrityCheck::DirentOrder));
}

#[test]
fn test_check_cluster_ptrs_and_offsets() {
    let mut data = vec![0u8; HEADER_SIZE];
    write_header(&mut data);

    // One entry so that the cluster may hold one blob.
    data[24..28].copy_from_slice(&1_u32.to_le_bytes());
    let cluster_count = 1_u32.to_le_bytes();
    data[28..32].copy_from_slice(&cluster_count);
    let path_ptr_pos = 90_u64.to_le_bytes();
    data[32..40].copy_from_slice(&path_ptr_pos);
    let cluster_ptr_pos = 98_u64.to_le_bytes();
    data[48..56].copy_from_slice(&cluster_ptr_pos);

    pad_to(&mut data, 98);
    data.extend_from_slice(&[0u8; 8]);

    let c0_offset = data.len() as u64;
    data[98..106].copy_from_slice(&c0_offset.to_le_bytes());

    data.push(0x01);
    data.extend_from_slice(&8u32.to_le_bytes());
    data.extend_from_slice(&13u32.to_le_bytes());
    data.extend(b"payload");

    let d0_ptr = push_content_dirent(&mut data, b'C', "a", 0, 0);
    data[90..98].copy_from_slice(&d0_ptr.to_le_bytes());

    append_checksum(&mut data);
    let zim = ZimFile::parse_bytes(Cursor::new(data)).expect("Parse failed");
    assert!(zim.check_integrity(IntegrityCheck::ClusterPtrs));
    assert!(zim.check_integrity(IntegrityCheck::ClustersOffsets));
}

#[test]
fn test_check_cluster_ptrs_invalid() {
    let mut data = vec![0u8; HEADER_SIZE];
    write_header(&mut data);

    let cluster_count = 1_u32.to_le_bytes();
    data[28..32].copy_from_slice(&cluster_count);
    let path_ptr_pos = 90_u64.to_le_bytes();
    data[32..40].copy_from_slice(&path_ptr_pos);
    let cluster_ptr_pos = 98_u64.to_le_bytes();
    data[48..56].copy_from_slice(&cluster_ptr_pos);

    // The cluster pointer lands inside the header: it is within the file,
    // so the archive opens, but it is below HEADER_SIZE. The bytes there
    // are zero, so the cluster's first blob offset is 0 ("too small").
    pad_to(&mut data, 98);
    data.extend_from_slice(&10_u64.to_le_bytes());

    append_checksum(&mut data);
    let zim = ZimFile::parse_bytes(Cursor::new(data)).expect("Parse failed");
    assert!(!zim.check_integrity(IntegrityCheck::ClusterPtrs));
    assert!(!zim.check_integrity(IntegrityCheck::ClustersOffsets));
}

#[test]
fn test_last_cluster_offset_past_file_end_rejected_on_open() {
    let mut data = vec![0u8; HEADER_SIZE];
    write_header(&mut data);

    let cluster_count = 1_u32.to_le_bytes();
    data[28..32].copy_from_slice(&cluster_count);
    let path_ptr_pos = 90_u64.to_le_bytes();
    data[32..40].copy_from_slice(&path_ptr_pos);
    let cluster_ptr_pos = 98_u64.to_le_bytes();
    data[48..56].copy_from_slice(&cluster_ptr_pos);

    pad_to(&mut data, 98);
    data.extend_from_slice(&10_000_u64.to_le_bytes());

    append_checksum(&mut data);
    let result = ZimFile::parse_bytes(Cursor::new(data));
    assert_eq!(
        result.unwrap_err(),
        "Last cluster offset larger than file size; file corrupt"
    );
}

#[test]
fn test_cluster_with_more_blobs_than_entries_rejected() {
    let mut data = vec![0u8; HEADER_SIZE];
    write_header(&mut data);

    data[24..28].copy_from_slice(&1_u32.to_le_bytes());
    data[28..32].copy_from_slice(&1_u32.to_le_bytes());
    data[32..40].copy_from_slice(&90_u64.to_le_bytes());
    data[48..56].copy_from_slice(&98_u64.to_le_bytes());

    pad_to(&mut data, 106);
    let c0_offset = data.len() as u64;
    data[98..106].copy_from_slice(&c0_offset.to_le_bytes());

    // Two blobs, but the archive has only one entry.
    data.push(0x01);
    data.extend_from_slice(&12u32.to_le_bytes());
    data.extend_from_slice(&15u32.to_le_bytes());
    data.extend_from_slice(&18u32.to_le_bytes());
    data.extend(b"onetwo");

    let d0_ptr = push_content_dirent(&mut data, b'C', "a", 0, 0);
    data[90..98].copy_from_slice(&d0_ptr.to_le_bytes());

    append_checksum(&mut data);
    let zim = ZimFile::parse_bytes(Cursor::new(data)).expect("Parse failed");
    assert!(zim.check_integrity(IntegrityCheck::ClusterPtrs));
    assert_eq!(zim.get_blob(0, 0), None);
    assert_eq!(zim.blob_count(0), None);
    assert!(!zim.check_integrity(IntegrityCheck::ClustersOffsets));
}

#[test]
fn test_check_dirent_mime_types() {
    let mut data = vec![0u8; HEADER_SIZE];
    write_header(&mut data);

    let article_count = 1_u32.to_le_bytes();
    data[24..28].copy_from_slice(&article_count);
    let path_ptr_pos = 90_u64.to_le_bytes();
    data[32..40].copy_from_slice(&path_ptr_pos);
    let cluster_ptr_pos = 98_u64.to_le_bytes();
    data[48..56].copy_from_slice(&cluster_ptr_pos);

    data.truncate(80);
    data.extend_from_slice(b"text/html\0");
    pad_to(&mut data, 90);
    let d0_ptr = 150_u64;
    data.extend_from_slice(&d0_ptr.to_le_bytes());
    pad_to(&mut data, 98);
    pad_to(&mut data, d0_ptr);
    data.extend_from_slice(&0u16.to_le_bytes());
    data.push(0);
    data.push(b'C');
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(b"article\0Article\0");

    append_checksum(&mut data);
    let zim = ZimFile::parse_bytes(Cursor::new(data)).expect("Parse failed");
    assert!(zim.check_integrity(IntegrityCheck::DirentMimeTypes));
}

#[test]
fn test_check_dirent_mime_types_invalid() {
    let mut data = vec![0u8; HEADER_SIZE];
    write_header(&mut data);

    let article_count = 1_u32.to_le_bytes();
    data[24..28].copy_from_slice(&article_count);
    let path_ptr_pos = 90_u64.to_le_bytes();
    data[32..40].copy_from_slice(&path_ptr_pos);
    let cluster_ptr_pos = 98_u64.to_le_bytes();
    data[48..56].copy_from_slice(&cluster_ptr_pos);

    data.truncate(80);
    data.extend_from_slice(b"text/html\0");
    pad_to(&mut data, 90);
    let d0_ptr = 150_u64;
    data.extend_from_slice(&d0_ptr.to_le_bytes());
    pad_to(&mut data, 98);
    pad_to(&mut data, d0_ptr);
    data.extend_from_slice(&99u16.to_le_bytes());
    data.push(0);
    data.push(b'C');
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(b"article\0Article\0");

    append_checksum(&mut data);
    let zim = ZimFile::parse_bytes(Cursor::new(data)).expect("Parse failed");
    assert!(!zim.check_integrity(IntegrityCheck::DirentMimeTypes));
}

#[test]
fn test_check_title_index_v0_and_v1() {
    let mut data = vec![0u8; HEADER_SIZE];
    write_header(&mut data);

    let article_count = 3_u32.to_le_bytes();
    data[24..28].copy_from_slice(&article_count);
    let cluster_count = 1_u32.to_le_bytes();
    data[28..32].copy_from_slice(&cluster_count);

    let title_idx_pos = 90_u64;
    data[40..48].copy_from_slice(&title_idx_pos.to_le_bytes());
    let path_ptr_pos = 102_u64;
    data[32..40].copy_from_slice(&path_ptr_pos.to_le_bytes());
    let cluster_ptr_pos = 126_u64;
    data[48..56].copy_from_slice(&cluster_ptr_pos.to_le_bytes());

    while data.len() < 80 {
        data.push(0);
    }
    data.push(0);

    while data.len() < title_idx_pos as usize {
        data.push(0);
    }
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&1u32.to_le_bytes());
    data.extend_from_slice(&2u32.to_le_bytes());

    let d0_ptr = 150_u64;
    let d1_ptr = 180_u64;
    let listing_ptr = 210_u64;
    data.extend_from_slice(&d0_ptr.to_le_bytes());
    data.extend_from_slice(&d1_ptr.to_le_bytes());
    data.extend_from_slice(&listing_ptr.to_le_bytes());

    let c0_offset = 250_u64;
    data.extend_from_slice(&c0_offset.to_le_bytes());

    while data.len() < d0_ptr as usize {
        data.push(0);
    }
    data.extend_from_slice(&1u16.to_le_bytes());
    data.push(0);
    data.push(b'A');
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(b"a\0Alpha\0");

    while data.len() < d1_ptr as usize {
        data.push(0);
    }
    data.extend_from_slice(&1u16.to_le_bytes());
    data.push(0);
    data.push(b'A');
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(b"b\0Beta\0");

    while data.len() < listing_ptr as usize {
        data.push(0);
    }
    data.extend_from_slice(&1u16.to_le_bytes());
    data.push(0);
    data.push(b'X');
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&1u32.to_le_bytes());
    data.extend_from_slice(b"listing/titleOrdered/v1\0\0");

    while data.len() < c0_offset as usize {
        data.push(0);
    }
    data.push(0x01);
    data.extend_from_slice(&12u32.to_le_bytes());
    data.extend_from_slice(&16u32.to_le_bytes());
    data.extend_from_slice(&28u32.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&1u32.to_le_bytes());
    data.extend_from_slice(&2u32.to_le_bytes());

    append_checksum(&mut data);
    let zim = ZimFile::parse_bytes(Cursor::new(data)).expect("Parse failed");
    assert!(zim.check_integrity(IntegrityCheck::TitleIndex));
}

#[test]
fn test_check_title_index_invalid() {
    let mut data = vec![0u8; HEADER_SIZE];
    write_header(&mut data);

    let article_count = 2_u32.to_le_bytes();
    data[24..28].copy_from_slice(&article_count);

    let title_idx_pos = 90_u64;
    data[40..48].copy_from_slice(&title_idx_pos.to_le_bytes());
    let path_ptr_pos = 98_u64.to_le_bytes();
    data[32..40].copy_from_slice(&path_ptr_pos);
    let cluster_ptr_pos = 106_u64.to_le_bytes();
    data[48..56].copy_from_slice(&cluster_ptr_pos);

    while data.len() < title_idx_pos as usize {
        data.push(0);
    }
    data.extend_from_slice(&1u32.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());

    let d0_ptr = 150_u64;
    let d1_ptr = 180_u64;
    data.extend_from_slice(&d0_ptr.to_le_bytes());
    data.extend_from_slice(&d1_ptr.to_le_bytes());

    while data.len() < d0_ptr as usize {
        data.push(0);
    }
    data.extend_from_slice(&1u16.to_le_bytes());
    data.push(0);
    data.push(b'A');
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(b"a\0Alpha\0");

    while data.len() < d1_ptr as usize {
        data.push(0);
    }
    data.extend_from_slice(&1u16.to_le_bytes());
    data.push(0);
    data.push(b'A');
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(b"b\0Beta\0");

    append_checksum(&mut data);
    let zim = ZimFile::parse_bytes(Cursor::new(data)).expect("Parse failed");
    assert!(!zim.check_integrity(IntegrityCheck::TitleIndex));
}

#[test]
fn test_dirent_long_path_and_pseudo_title() {
    let mut dirent = Dirent {
        mime_type: 1,
        extra_len: 0,
        namespace: 'C',
        revision: 0,
        data: DirentData::Content {
            cluster_number: 0,
            blob_number: 0,
        },
        url: "foo".to_string(),
        title: "Bar".to_string(),
        parameter: Vec::new(),
    };

    assert_eq!(dirent.long_path(), "C/foo");
    assert_eq!(dirent.pseudo_title(), "C/Bar");
    dirent.title.clear();
    assert_eq!(dirent.pseudo_title(), "C/foo");
}

/// Append a redirect dirent at the end of `data` and return its offset.
fn push_redirect_dirent(data: &mut Vec<u8>, ns: u8, url: &str, target: u32) -> u64 {
    let offset = data.len() as u64;
    data.extend_from_slice(&crate::dirent::REDIRECT_MIME_TYPE.to_le_bytes());
    data.push(0); // parameter length
    data.push(ns);
    data.extend_from_slice(&0u32.to_le_bytes()); // revision
    data.extend_from_slice(&target.to_le_bytes());
    data.extend_from_slice(url.as_bytes());
    data.extend_from_slice(b"\0\0"); // url terminator, empty title
    offset
}

/// Build an archive with no clusters from `(namespace, path, redirect target)`
/// entries. Entries are written in the order given.
fn archive_with_entries(entries: &[(u8, &str, Option<u32>)], main_page: u32) -> ZimFile {
    let mut data = vec![0u8; HEADER_SIZE];
    write_header(&mut data);
    data[24..28].copy_from_slice(&(entries.len() as u32).to_le_bytes());
    data[64..68].copy_from_slice(&main_page.to_le_bytes());

    let path_ptr_pos = 88_u64;
    let cluster_ptr_pos = path_ptr_pos + 8 * entries.len() as u64;
    data[32..40].copy_from_slice(&path_ptr_pos.to_le_bytes());
    data[48..56].copy_from_slice(&cluster_ptr_pos.to_le_bytes());
    pad_to(&mut data, cluster_ptr_pos);

    for (i, &(ns, path, redirect)) in entries.iter().enumerate() {
        let offset = match redirect {
            Some(target) => push_redirect_dirent(&mut data, ns, path, target),
            None => push_content_dirent(&mut data, ns, path, 0, 0),
        };
        let slot = path_ptr_pos as usize + 8 * i;
        data[slot..slot + 8].copy_from_slice(&offset.to_le_bytes());
    }

    append_checksum(&mut data);
    ZimFile::parse_bytes(Cursor::new(data)).expect("Parse failed")
}

/// Entries sorted by `{namespace}/{path}`, as in a real archive.
const LOOKUP_ENTRIES: &[(u8, &str, Option<u32>)] = &[
    (b'C', "Dangling", Some(100)), // 0: redirect out of range
    (b'C', "Loop_a", Some(2)),     // 1: redirect loop with 2
    (b'C', "Loop_b", Some(1)),     // 2
    (b'C', "Main_Page", None),     // 3
    (b'C', "Ray", Some(5)),        // 4: Ray -> Ray_C -> Ray_Charles
    (b'C', "Ray_C", Some(6)),      // 5
    (b'C', "Ray_Charles", None),   // 6
    (b'M', "Title", None),         // 7
];

#[test]
fn test_find_entry_index() {
    let zim = archive_with_entries(LOOKUP_ENTRIES, u32::MAX);
    assert!(zim.check_integrity(IntegrityCheck::DirentOrder));

    assert_eq!(zim.find_entry_index('C', "Dangling"), Some(0));
    assert_eq!(zim.find_entry_index('C', "Main_Page"), Some(3));
    assert_eq!(zim.find_entry_index('C', "Ray"), Some(4));
    assert_eq!(zim.find_entry_index('C', "Ray_Charles"), Some(6));
    assert_eq!(zim.find_entry_index('M', "Title"), Some(7));
}

#[test]
fn test_find_entry_index_missing_path() {
    let zim = archive_with_entries(LOOKUP_ENTRIES, u32::MAX);

    assert_eq!(zim.find_entry_index('C', "Nope"), None);
    assert_eq!(zim.find_entry_index('C', "Ray_Ch"), None);
    assert_eq!(zim.find_entry_index('C', ""), None);
    assert_eq!(zim.find_entry_index('C', "main_page"), None);
}

#[test]
fn test_find_entry_index_wrong_namespace() {
    let zim = archive_with_entries(LOOKUP_ENTRIES, u32::MAX);

    assert_eq!(zim.find_entry_index('M', "Main_Page"), None);
    assert_eq!(zim.find_entry_index('A', "Main_Page"), None);
    assert_eq!(zim.find_entry_index('C', "Title"), None);
}

#[test]
fn test_resolve_redirects() {
    let zim = archive_with_entries(LOOKUP_ENTRIES, u32::MAX);

    assert_eq!(zim.resolve_redirects(6), Some(6));
    assert_eq!(zim.resolve_redirects(5), Some(6));
    assert_eq!(zim.resolve_redirects(4), Some(6));
}

#[test]
fn test_resolve_redirects_loop_and_out_of_range() {
    let zim = archive_with_entries(LOOKUP_ENTRIES, u32::MAX);

    assert_eq!(zim.resolve_redirects(1), None);
    assert_eq!(zim.resolve_redirects(2), None);
    assert_eq!(zim.resolve_redirects(0), None);
    assert_eq!(zim.resolve_redirects(LOOKUP_ENTRIES.len()), None);
}

#[test]
fn test_main_entry_index() {
    assert_eq!(archive_with_entries(LOOKUP_ENTRIES, 3).main_entry_index(), Some(3));
    // A main page that is a redirect resolves to its target.
    assert_eq!(archive_with_entries(LOOKUP_ENTRIES, 4).main_entry_index(), Some(6));
}

#[test]
fn test_main_entry_index_unset_or_invalid() {
    assert_eq!(archive_with_entries(LOOKUP_ENTRIES, u32::MAX).main_entry_index(), None);
    assert_eq!(archive_with_entries(LOOKUP_ENTRIES, 100).main_entry_index(), None);
    assert_eq!(archive_with_entries(LOOKUP_ENTRIES, 1).main_entry_index(), None);
}
