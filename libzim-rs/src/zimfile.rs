use std::fmt;
use std::io::{Read, Seek, SeekFrom};
use std::sync::Mutex;

use md5::{Digest, Md5};

use crate::cache::ClusterCache;
use crate::cluster::{Cluster, Compression};
use crate::dirent::{Dirent, DirentData};
use crate::integrity_check::IntegrityCheck;
use crate::zimheader::{HEADER_SIZE, ZimHeader};

pub const DEFAULT_CACHE_CAPACITY: usize = 16;

/// Read buffer size for checksum verification (libzim's CHECKSUM_BUFFER_SIZE).
const CHUNK_SIZE: usize = 64 * 1024;
const DIRENT_MIN_SIZE: u64 = 11;
const CLUSTER_MIN_SIZE: u64 = 1;
const TITLE_LISTING_V1_PATH: &str = "listing/titleOrdered/v1";

pub trait ReadSeek: Read + Seek + Send {}
impl<T: Read + Seek + Send> ReadSeek for T {}

struct ClusterStore {
    reader: Box<dyn ReadSeek>,
    cache: ClusterCache,
    /// Upper bound on blobs per cluster (the archive's article count), as in
    /// libzim's `getMaxBlobCountInCluster`.
    max_blob_count: u64,
}

impl ClusterStore {
    fn cluster(&mut self, idx: usize, offset: u64) -> Option<&Cluster> {
        if !self.cache.contains(idx) {
            self.reader.seek(SeekFrom::Start(offset)).ok()?;
            let cluster = Cluster::parse_with_max_blobs(&mut self.reader, self.max_blob_count).ok()?;
            self.cache.put(idx, cluster);
        }
        self.cache.get(idx)
    }

    fn parse_cluster_at(&mut self, offset: u64) -> Result<Cluster, String> {
        self.reader.seek(SeekFrom::Start(offset)).map_err(|e| e.to_string())?;
        Cluster::parse_with_max_blobs(&mut self.reader, self.max_blob_count)
    }

    fn read_bytes_at(&mut self, offset: u64, size: usize) -> Result<Vec<u8>, String> {
        self.reader.seek(SeekFrom::Start(offset)).map_err(|e| e.to_string())?;
        let mut buffer = vec![0u8; size];
        self.reader.read_exact(&mut buffer).map_err(|e| e.to_string())?;
        Ok(buffer)
    }
}

pub struct ZimFile {
    pub header: ZimHeader,
    pub mime_types: Vec<String>,
    pub cluster_pointers: Vec<u64>,
    pub dirent_pointers: Vec<u64>,
    pub dirents: Vec<Dirent>,
    file_size: u64,
    cluster_store: Mutex<ClusterStore>,
}

impl fmt::Debug for ZimFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ZimFile")
            .field("header", &self.header)
            .field("mime_types", &self.mime_types)
            .field("cluster_pointers", &self.cluster_pointers)
            .field("dirent_pointers", &self.dirent_pointers)
            .field("dirents", &self.dirents)
            .finish_non_exhaustive()
    }
}

impl ZimFile {
    pub fn parse_bytes<R: Read + Seek + Send + 'static>(reader: R) -> Result<Self, String> {
        Self::parse_bytes_with_cache_capacity(reader, DEFAULT_CACHE_CAPACITY)
    }

    pub fn parse_bytes_with_cache_capacity<R: Read + Seek + Send + 'static>(
        mut reader: R,
        capacity: usize,
    ) -> Result<Self, String> {
        let header = ZimHeader::parse_header(&mut reader)?;

        let file_size = reader.seek(SeekFrom::End(0)).map_err(|e| e.to_string())?;
        if header.has_checksum() && header.get_checksum_pos() + 16 != file_size {
            return Err("Zim file is of bad size or corrupted.".to_string());
        }

        let mime_types = Self::parse_mime_types(&mut reader, &header)?;
        let cluster_pointers = Self::parse_cluster_pointers(&mut reader, &header)?;
        if cluster_pointers.last().is_some_and(|&last| last > file_size) {
            return Err("Last cluster offset larger than file size; file corrupt".to_string());
        }
        let dirent_pointers = Self::parse_dirent_pointers(&mut reader, &header)?;
        let dirents = Self::parse_dirents(&mut reader, &dirent_pointers)?;
        let store = Mutex::new(ClusterStore {
            reader: Box::new(reader),
            cache: ClusterCache::new(capacity),
            max_blob_count: u64::from(header.article_count),
        });

        Ok(ZimFile {
            header,
            mime_types,
            cluster_pointers,
            dirent_pointers,
            dirents,
            file_size,
            cluster_store: store,
        })
    }

    pub fn file_size(&self) -> u64 {
        self.file_size
    }

    pub fn has_checksum(&self) -> bool {
        self.header.has_checksum()
    }

    /// Get checksum as hex string
    pub fn get_checksum(&self) -> Option<String> {
        if !self.header.has_checksum() {
            return None;
        }

        let checksum_pos = self.header.get_checksum_pos();
        let mut store = self.cluster_store.lock().ok()?;
        let stored = store.read_bytes_at(checksum_pos, 16).ok()?;
        Some(stored.iter().map(|byte| format!("{:02x}", byte)).collect())
    }

    pub fn check(&self) -> bool {
        if !self.header.has_checksum() {
            return false;
        }

        let checksum_pos = self.header.get_checksum_pos();
        let mut store = match self.cluster_store.lock() {
            Ok(store) => store,
            Err(_) => return false,
        };

        if store.reader.seek(SeekFrom::Start(0)).is_err() {
            return false;
        }

        let mut hasher = Md5::new();
        let mut remaining = checksum_pos;
        let mut chunk = vec![0u8; CHUNK_SIZE];

        while remaining > 0 {
            let to_read = std::cmp::min(remaining as usize, CHUNK_SIZE);
            if store.reader.read_exact(&mut chunk[..to_read]).is_err() {
                return false;
            }
            hasher.update(&chunk[..to_read]);
            remaining -= to_read as u64;
        }

        let calculated = hasher.finalize();
        let stored = match store.read_bytes_at(checksum_pos, 16) {
            Ok(bytes) => bytes,
            Err(_) => return false,
        };

        calculated.as_slice() == stored.as_slice()
    }

    pub fn check_integrity(&self, check: IntegrityCheck) -> bool {
        match check {
            IntegrityCheck::Checksum => self.check(),
            IntegrityCheck::DirentPtrs => self.check_dirent_ptrs(),
            IntegrityCheck::DirentOrder => self.check_dirent_order(),
            IntegrityCheck::TitleIndex => self.check_title_index(),
            IntegrityCheck::ClusterPtrs => self.check_cluster_ptrs(),
            IntegrityCheck::ClustersOffsets => self.check_clusters_offsets(),
            IntegrityCheck::DirentMimeTypes => self.check_dirent_mime_types(),
        }
    }

    fn valid_data_end(&self) -> u64 {
        if self.header.has_checksum() {
            self.header.get_checksum_pos()
        } else {
            self.file_size
        }
    }

    fn check_dirent_ptrs(&self) -> bool {
        let end = self.valid_data_end();
        for &offset in &self.dirent_pointers {
            if offset < HEADER_SIZE as u64 || offset + DIRENT_MIN_SIZE > end {
                return false;
            }
        }
        true
    }

    fn check_dirent_order(&self) -> bool {
        let mut prev: Option<&Dirent> = None;
        for dirent in &self.dirents {
            if let Some(prev) = prev {
                if prev.long_path() >= dirent.long_path() {
                    return false;
                }
            }
            prev = Some(dirent);
        }
        true
    }

    fn check_cluster_ptrs(&self) -> bool {
        let end = self.valid_data_end();
        for &offset in &self.cluster_pointers {
            if offset < HEADER_SIZE as u64 || offset + CLUSTER_MIN_SIZE > end {
                return false;
            }
        }
        true
    }

    fn check_clusters_offsets(&self) -> bool {
        let mut store = match self.cluster_store.lock() {
            Ok(store) => store,
            Err(_) => return false,
        };

        for &offset in &self.cluster_pointers {
            if store.parse_cluster_at(offset).is_err() {
                return false;
            }
        }
        true
    }

    fn check_dirent_mime_types(&self) -> bool {
        let mime_count = self.mime_types.len() as u16;
        for dirent in &self.dirents {
            if dirent.is_article() && dirent.mime_type >= mime_count {
                return false;
            }
        }
        true
    }

    fn check_title_index(&self) -> bool {
        let mut ok = true;

        if self.header.has_title_listing_v0() {
            ok &= self.check_title_listing_v0();
        }

        if let Some(indices) = self.read_title_listing_v1_indices() {
            ok &= self.check_title_listing(&indices);
        }

        ok
    }

    fn check_title_listing_v0(&self) -> bool {
        let count = self.header.article_count as usize;
        if count == 0 {
            return true;
        }

        let Some(size) = count.checked_mul(std::mem::size_of::<u32>()) else {
            return false;
        };

        let mut store = match self.cluster_store.lock() {
            Ok(store) => store,
            Err(_) => return false,
        };

        let bytes = match store.read_bytes_at(self.header.title_idx_pos, size) {
            Ok(bytes) => bytes,
            Err(_) => return false,
        };

        let indices = parse_u32_indices(&bytes);
        self.check_title_listing(&indices)
    }

    fn read_title_listing_v1_indices(&self) -> Option<Vec<u32>> {
        let idx = self
            .dirents
            .iter()
            .position(|d| d.namespace == 'X' && d.url == TITLE_LISTING_V1_PATH)?;

        let dirent = &self.dirents[idx];
        let DirentData::Content {
            cluster_number,
            blob_number,
        } = dirent.data
        else {
            return None;
        };

        if self.cluster_compression(cluster_number as usize)? != Compression::None {
            return None;
        }

        let bytes = self.get_blob(cluster_number as usize, blob_number as usize)?;
        Some(parse_u32_indices(&bytes))
    }

    fn check_title_listing(&self, indices: &[u32]) -> bool {
        let article_count = self.header.article_count;
        let mut prev: Option<&Dirent> = None;

        for &idx in indices {
            if idx >= article_count {
                return false;
            }

            let dirent = &self.dirents[idx as usize];
            if let Some(prev) = prev {
                if prev.pseudo_title() > dirent.pseudo_title() {
                    return false;
                }
            }
            prev = Some(dirent);
        }

        true
    }

    fn parse_dirent_pointers(reader: &mut (impl Read + Seek), header: &ZimHeader) -> Result<Vec<u64>, String> {
        reader
            .seek(SeekFrom::Start(header.path_ptr_pos))
            .map_err(|e| e.to_string())?;

        let mut pointers = Vec::with_capacity(header.article_count as usize);
        let mut buffer = [0u8; 8];

        for _ in 0..header.article_count {
            reader.read_exact(&mut buffer).map_err(|e| e.to_string())?;
            pointers.push(u64::from_le_bytes(buffer));
        }

        Ok(pointers)
    }

    fn parse_dirents(reader: &mut (impl Read + Seek), dirent_pointers: &[u64]) -> Result<Vec<Dirent>, String> {
        let mut dirents = Vec::with_capacity(dirent_pointers.len());
        for &offset in dirent_pointers {
            reader.seek(SeekFrom::Start(offset)).map_err(|e| e.to_string())?;
            let dirent = Dirent::parse(&mut *reader)?;
            dirents.push(dirent);
        }
        Ok(dirents)
    }

    fn parse_cluster_pointers(reader: &mut (impl Read + Seek), header: &ZimHeader) -> Result<Vec<u64>, String> {
        reader
            .seek(SeekFrom::Start(header.cluster_ptr_pos))
            .map_err(|e| e.to_string())?;

        let mut pointers = Vec::with_capacity(header.cluster_count as usize);
        let mut buffer = [0u8; 8];

        for _ in 0..header.cluster_count {
            reader.read_exact(&mut buffer).map_err(|e| e.to_string())?;
            pointers.push(u64::from_le_bytes(buffer));
        }

        Ok(pointers)
    }

    fn parse_mime_types(reader: &mut (impl Read + Seek), header: &ZimHeader) -> Result<Vec<String>, String> {
        let mut end_pos = header.path_ptr_pos;
        if header.has_title_listing_v0() {
            end_pos = std::cmp::min(end_pos, header.title_idx_pos);
        }
        end_pos = std::cmp::min(end_pos, header.cluster_ptr_pos);

        let start_pos = header.mime_list_pos;
        if end_pos <= start_pos {
            return Err("Invalid mime list position".to_string());
        }

        let size = (end_pos - start_pos) as usize;
        if size > 1024 {
            // TODO: log warning
        }

        reader.seek(SeekFrom::Start(start_pos)).map_err(|e| e.to_string())?;
        let mut buffer = vec![0u8; size];
        reader.read_exact(&mut buffer).map_err(|e| e.to_string())?;

        let mut mime_types = Vec::new();
        let mut start = 0;
        while start < buffer.len() {
            if buffer[start] == 0 {
                break;
            }
            match buffer[start..].iter().position(|&c| c == 0) {
                Some(len) => {
                    let s = String::from_utf8(buffer[start..start + len].to_vec())
                        .map_err(|e| format!("Invalid UTF-8 in mime type: {}", e))?;
                    mime_types.push(s);
                    start += len + 1;
                }
                None => return Err("Mime list not null terminated".to_string()),
            }
        }

        Ok(mime_types)
    }

    pub fn get_blob(&self, cluster_number: usize, blob_number: usize) -> Option<Vec<u8>> {
        let offset = *self.cluster_pointers.get(cluster_number)?;
        let mut store = self.cluster_store.lock().ok()?;
        let cluster = store.cluster(cluster_number, offset)?;
        cluster.get_blob(blob_number).map(|b| b.to_vec())
    }

    pub fn blob_count(&self, cluster_number: usize) -> Option<usize> {
        let offset = *self.cluster_pointers.get(cluster_number)?;
        let mut store = self.cluster_store.lock().ok()?;
        Some(store.cluster(cluster_number, offset)?.blob_count())
    }

    pub fn blob_size(&self, cluster_number: usize, blob_number: usize) -> Option<u64> {
        let offset = *self.cluster_pointers.get(cluster_number)?;
        let mut store = self.cluster_store.lock().ok()?;
        store.cluster(cluster_number, offset)?.get_blob_size(blob_number)
    }

    pub fn cluster_compression(&self, cluster_number: usize) -> Option<Compression> {
        let offset = *self.cluster_pointers.get(cluster_number)?;
        let mut store = self.cluster_store.lock().ok()?;
        Some(store.cluster(cluster_number, offset)?.compression)
    }

    pub fn get_content(&self, dirent: &Dirent) -> Option<Vec<u8>> {
        match dirent.data {
            DirentData::Content {
                cluster_number,
                blob_number,
            } => self.get_blob(cluster_number as usize, blob_number as usize),
            _ => None,
        }
    }

    pub fn get_mime_type(&self, mime_type_index: u16) -> Option<&str> {
        if mime_type_index as usize >= self.mime_types.len() {
            return None;
        }
        Some(&self.mime_types[mime_type_index as usize])
    }

    /// Index of the entry at `{namespace}/{path}`, without following redirects.
    ///
    /// This is a binary search, so it relies on the dirents being sorted by
    /// `{namespace}/{path}` (see [`IntegrityCheck::DirentOrder`]).
    pub fn find_entry_index(&self, namespace: char, path: &str) -> Option<usize> {
        self.dirents
            .binary_search_by(|d| (d.namespace, d.url.as_str()).cmp(&(namespace, path)))
            .ok()
    }

    /// Follow redirects from entry `idx` to the first entry that is not a
    /// redirect, and return its index.
    ///
    /// Returns `None` if an index is out of range or the chain is too long,
    /// which also catches redirect loops.
    pub fn resolve_redirects(&self, mut idx: usize) -> Option<usize> {
        let mut watchdog = 50;
        loop {
            let DirentData::Redirect { redirect_index } = self.dirents.get(idx)?.data else {
                return Some(idx);
            };
            if watchdog == 0 {
                return None;
            }
            watchdog -= 1;
            idx = redirect_index as usize;
        }
    }

    /// Index of the archive's main entry, with redirects resolved. Returns
    /// `None` if the archive has no main page.
    pub fn main_entry_index(&self) -> Option<usize> {
        match self.header.main_page {
            u32::MAX => None,
            idx => self.resolve_redirects(idx as usize),
        }
    }

    pub fn cached_cluster_count(&self) -> usize {
        self.cluster_store.lock().map(|s| s.cache.len()).unwrap_or(0)
    }

    pub fn metadata_keys(&self) -> Vec<String> {
        self.dirents
            .iter()
            .filter(|d| d.namespace == 'M')
            .map(|d| d.url.clone())
            .collect()
    }

    pub fn get_metadata(&self, name: &str) -> Option<Vec<u8>> {
        let dirent = self.find_metadata_dirent(name)?;
        self.get_content(dirent)
    }

    pub fn get_metadata_str(&self, name: &str) -> Option<String> {
        let bytes = self.get_metadata(name)?;
        let mut s = String::from_utf8(bytes).ok()?;
        if s.ends_with('\0') {
            s.pop();
        }
        Some(s)
    }

    fn find_metadata_dirent(&self, name: &str) -> Option<&Dirent> {
        // A linear scan, unlike find_entry_index, so it doesn't depend on dirent order.
        let idx = self.dirents.iter().position(|d| d.namespace == 'M' && d.url == name)?;
        let idx = self.resolve_redirects(idx)?;
        Some(&self.dirents[idx])
    }
}

fn parse_u32_indices(bytes: &[u8]) -> Vec<u32> {
    bytes
        .chunks_exact(4)
        .map(|chunk| u32::from_le_bytes(chunk.try_into().unwrap()))
        .collect()
}

#[cfg(test)]
mod tests;
