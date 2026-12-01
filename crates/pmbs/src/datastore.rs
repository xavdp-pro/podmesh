//! PMBS Datastore Management
//! Manages deduplicated Content-Addressable Storage (CAS 4MB BLAKE3),
//! backup snapshot manifests, and disk metrics.

use aes_gcm::{
    aead::{Aead, KeyInit, Payload},
    Aes256Gcm, Nonce,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::sync::atomic::{AtomicU64, Ordering};

pub const CHUNK_SIZE: usize = 4 * 1024 * 1024; // 4MB canonical chunks
pub const AEAD_MAGIC: &[u8; 8] = b"PMBSAEAD";
pub const AEAD_NONCE_LEN: usize = 12;
pub const AEAD_TAG_LEN: usize = 16;
pub const AEAD_OVERHEAD: usize = AEAD_MAGIC.len() + AEAD_NONCE_LEN + AEAD_TAG_LEN;

static TMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Computes BLAKE3 lower hex digest (canonical CAS chunk & file digest for PMBS v2.4+).
pub fn blake3_digest(data: &[u8]) -> String {
    blake3::hash(data).to_hex().to_string()
}

/// Verifies chunk/file integrity against BLAKE3.
pub fn verify_cas_digest(data: &[u8], expected_clean: &str) -> bool {
    blake3_digest(data) == expected_clean
}

pub fn invalid(message: &str) -> io::Error { io::Error::new(io::ErrorKind::InvalidInput, message) }
pub fn validate_name(name: &str) -> io::Result<()> {
    if name.is_empty() || name.len() > 128 || !name.as_bytes()[0].is_ascii_alphanumeric()
        || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)) {
        return Err(invalid("invalid path component"));
    }
    Ok(())
}
pub fn validate_file_path(path: &str) -> io::Result<()> {
    if path.is_empty() || path.len() > 4096 || path.chars().any(|c| c.is_control() || c == '\\' || c == ':')
        || path.split('/').any(|c| c.is_empty() || c == "." || c == "..") {
        return Err(invalid("invalid relative file path"));
    }
    Ok(())
}
pub fn validate_chunk_id(id: &str) -> io::Result<()> {
    let id = id.strip_prefix("blake3:").unwrap_or(id);
    if id.len() != 64 || !id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return Err(invalid("invalid BLAKE3 chunk id"));
    }
    Ok(())
}
fn secure_dir(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() && !m.file_type().is_symlink() => Ok(()),
        Ok(_) => Err(invalid("non-directory or symlink in storage path")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            match fs::create_dir(path) {
                Ok(()) => fs::set_permissions(path, fs::Permissions::from_mode(0o700)),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    let m = fs::symlink_metadata(path)?;
                    if m.is_dir() && !m.file_type().is_symlink() { Ok(()) }
                    else { Err(invalid("non-directory or symlink in storage path")) }
                }
                Err(e) => Err(e),
            }
        }
        Err(e) => Err(e),
    }
}
fn read_regular(path: &Path) -> io::Result<Vec<u8>> {
    let mut f = fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(path)?;
    if !f.metadata()?.is_file() { return Err(invalid("storage object is not a regular file")); }
    let mut bytes = Vec::new(); f.read_to_end(&mut bytes)?; Ok(bytes)
}

/// Snapshot manifest classification for v2.5.1 Quarantine Branch Separation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ManifestClass {
    Canonical,
    Forensic,
}

impl Default for ManifestClass {
    fn default() -> Self {
        Self::Canonical
    }
}

/// Quarantine forensic branch reconciliation state (`Pending | Merged | Discarded`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MergeState {
    Pending,
    Merged,
    Discarded,
}

pub fn default_gc_root() -> bool {
    true
}

/// Returns true if a volume or branch name belongs to a Sentinel quarantine CoW branch.
pub fn is_quarantine_volume(name: &str) -> bool {
    name.ends_with("__quarantine")
        || name
            .split('/')
            .filter(|s| !s.is_empty())
            .any(|seg| seg.ends_with("__quarantine"))
}

/// Filters volume names for Canonical backup schedules, excluding `<volume>__quarantine` branches.
pub fn filter_canonical_volumes<'a, I>(volumes: I) -> Vec<&'a str>
where
    I: IntoIterator<Item = &'a str>,
{
    volumes
        .into_iter()
        .filter(|v| !is_quarantine_volume(v))
        .collect()
}

/// Law 28 Tier 2 / Derived Cache Backup Exclusion predicate:
/// Returns `true` for regenerable derived caches (`nosav/cache`, `nosav/cache/...`,
/// `@space_*_ged_qdrant`) that MUST never enter PMBS backups or manifests.
pub fn is_excluded_derived_cache_target(path: &str) -> bool {
    let normalized = path.replace('\\', "/");
    let segs: Vec<&str> = normalized.split('/').filter(|s| !s.is_empty()).collect();
    for (idx, seg) in segs.iter().enumerate() {
        if *seg == "nosav" && segs.get(idx + 1) == Some(&"cache") {
            return true;
        }
        if seg.starts_with("@space_") && seg.ends_with("_ged_qdrant") {
            return true;
        }
    }
    false
}

fn parse_env_encryption_key() -> io::Result<Option<[u8; 32]>> {
    match std::env::var("PMBS_ENCRYPTION_KEY") {
        Ok(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            let decoded = hex::decode(trimmed).map_err(|_| {
                invalid("PMBS_ENCRYPTION_KEY must be a 64-character hexadecimal AES-256 key")
            })?;
            if decoded.len() != 32 {
                return Err(invalid(
                    "PMBS_ENCRYPTION_KEY must decode to exactly 32 bytes (256 bits)",
                ));
            }
            let mut key = [0u8; 32];
            key.copy_from_slice(&decoded);
            Ok(Some(key))
        }
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(_) => Err(invalid("PMBS_ENCRYPTION_KEY must be valid UTF-8 hex")),
    }
}

/// Metadata slice reference to a deduplicated 4MB CAS chunk.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChunkRef {
    pub id: String,
    pub size: usize,
    pub offset: u64,
}

/// A backed-up file or disk image within a snapshot.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupFile {
    pub path: String,
    pub size: u64,
    pub digest: String,
    #[serde(rename = "chunksCount")]
    pub chunks_count: usize,
    pub chunks: Vec<ChunkRef>,
}

/// Snapshot manifest recording backed-up entities at a specific point in time.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupManifest {
    pub id: String,
    #[serde(rename = "backupType")]
    pub backup_type: String,
    #[serde(rename = "backupTime")]
    pub backup_time: String,
    pub files: HashMap<String, BackupFile>,
    #[serde(rename = "totalLogicalBytes")]
    pub total_logical_bytes: u64,
    #[serde(rename = "chunksCount")]
    pub chunks_count: usize,
    pub verified: bool,
    #[serde(rename = "verifiedAt")]
    pub verified_at: Option<String>,
    #[serde(default, rename = "manifestClass")]
    pub manifest_class: ManifestClass,
    #[serde(default)]
    pub quarantine: bool,
    #[serde(
        default,
        rename = "parentBaseline",
        skip_serializing_if = "Option::is_none"
    )]
    pub parent_baseline: Option<String>,
    #[serde(
        default,
        rename = "mergeState",
        skip_serializing_if = "Option::is_none"
    )]
    pub merge_state: Option<MergeState>,
    #[serde(default = "default_gc_root", rename = "gcRoot")]
    pub gc_root: bool,
}

/// High-performance deduplicated Datastore instance.
#[derive(Debug, Clone)]
pub struct Datastore {
    pub name: String,
    pub root_dir: PathBuf,
    pub chunks_dir: PathBuf,
    pub snapshots_dir: PathBuf,
    encryption_key: Option<[u8; 32]>,
}

impl Datastore {
    /// Opens or initializes a Datastore in `<base_dir>/datastores/<name>`.
    /// If `PMBS_SHARED_CHUNKS_DIR` is set, or if `<base_dir>` is `/var/lib/pmbs` and
    /// `/var/lib/meshfs/chunks` exists as a non-symlink directory, shares the unified
    /// MeshFS CAS chunk pool (`<chunks_dir>/<prefix>/<blake3>`) for Zero-Transit deduplication.
    pub fn new(base_dir: &Path, name: &str) -> io::Result<Self> {
        let key = parse_env_encryption_key()?;
        let shared = std::env::var_os("PMBS_SHARED_CHUNKS_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                let meshfs_chunks = Path::new("/var/lib/meshfs/chunks");
                if base_dir == Path::new("/var/lib/pmbs")
                    && key.is_none()
                    && fs::symlink_metadata(meshfs_chunks)
                        .map(|m| m.is_dir() && !m.file_type().is_symlink())
                        .unwrap_or(false)
                {
                    Some(meshfs_chunks.to_path_buf())
                } else {
                    None
                }
            });
        Self::new_internal(base_dir, name, shared.as_deref(), key)
    }

    /// Opens or initializes an AES-256-GCM authenticated encrypted Datastore with an explicit 256-bit key.
    pub fn with_encryption_key(
        base_dir: &Path,
        name: &str,
        encryption_key: [u8; 32],
    ) -> io::Result<Self> {
        Self::new_internal(base_dir, name, None, Some(encryption_key))
    }

    /// Opens or initializes a Datastore explicitly sharing an external CAS chunk pool directory
    /// (e.g. `/var/lib/meshfs/chunks`) for Zero-Transit deduplication with MeshFS and MeshFS-S3.
    pub fn with_shared_chunks(
        base_dir: &Path,
        name: &str,
        shared_chunks_dir: &Path,
    ) -> io::Result<Self> {
        let key = parse_env_encryption_key()?;
        Self::new_internal(base_dir, name, Some(shared_chunks_dir), key)
    }

    fn new_internal(
        base_dir: &Path,
        name: &str,
        shared_chunks_dir: Option<&Path>,
        encryption_key: Option<[u8; 32]>,
    ) -> io::Result<Self> {
        validate_name(name)?;
        if fs::symlink_metadata(base_dir)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false)
        {
            return Err(invalid("symlink base directory"));
        }
        fs::create_dir_all(base_dir)?;
        secure_dir(&base_dir.join("datastores"))?;
        let root_dir = base_dir.join("datastores").join(name);
        let chunks_dir = match shared_chunks_dir {
            Some(shared) => {
                if fs::symlink_metadata(shared)
                    .map(|m| m.file_type().is_symlink())
                    .unwrap_or(false)
                {
                    return Err(invalid("symlink shared chunks directory"));
                }
                if let Some(parent) = shared.parent() {
                    if !parent.as_os_str().is_empty() {
                        fs::create_dir_all(parent)?;
                    }
                }
                shared.to_path_buf()
            }
            None => root_dir.join("chunks"),
        };
        let snapshots_dir = root_dir.join("snapshots");

        secure_dir(&root_dir)?;
        secure_dir(&chunks_dir)?;
        secure_dir(&snapshots_dir)?;

        Ok(Self {
            name: name.to_string(),
            root_dir,
            chunks_dir,
            snapshots_dir,
            encryption_key,
        })
    }

    /// Normalizes chunk ID string by stripping any "blake3:" prefix.
    pub fn normalize_id(id: &str) -> &str {
        id.strip_prefix("blake3:").unwrap_or(id)
    }

    /// Computes path for chunk storage: `<chunks_dir>/<prefix>/<hash>`
    pub fn chunk_path(&self, chunk_id: &str) -> io::Result<PathBuf> {
        validate_chunk_id(chunk_id)?;
        let clean = Self::normalize_id(chunk_id);
        let prefix = if clean.len() >= 2 { &clean[..2] } else { "xx" };
        Ok(self.chunks_dir.join(prefix).join(clean))
    }

    /// Checks if a chunk exists locally.
    pub fn has_chunk(&self, chunk_id: &str) -> bool {
        self.chunk_path(chunk_id).map(|p| p.is_file()).unwrap_or(false)
    }

    /// Stores a 4MB chunk using BLAKE3 CAS addressing (and AES-256-GCM AEAD when configured).
    /// If already present and valid, skips write (deduplication).
    pub fn write_chunk(&self, data: &[u8]) -> io::Result<String> {
        if data.is_empty() || data.len() > CHUNK_SIZE { return Err(invalid("invalid chunk size")); }
        let digest = blake3_digest(data);
        let target_file = self.chunk_path(&digest)?;

        if target_file.exists() {
            self.read_chunk(&digest)?;
            return Ok(format!("blake3:{}", digest));
        }

        if let Some(parent) = target_file.parent() {
            secure_dir(parent)?;
        }

        let stored_payload = if let Some(ref key) = self.encryption_key {
            let cipher = Aes256Gcm::new_from_slice(key)
                .map_err(|_| invalid("invalid AES-256-GCM key length"))?;
            let mut nonce_bytes = [0u8; AEAD_NONCE_LEN];
            File::open("/dev/urandom")?.read_exact(&mut nonce_bytes)?;
            let nonce = Nonce::from_slice(&nonce_bytes);
            let ciphertext = cipher
                .encrypt(
                    nonce,
                    Payload {
                        msg: data,
                        aad: digest.as_bytes(),
                    },
                )
                .map_err(|_| io::Error::other("AES-256-GCM chunk encryption failed"))?;
            let mut env = Vec::with_capacity(AEAD_MAGIC.len() + AEAD_NONCE_LEN + ciphertext.len());
            env.extend_from_slice(AEAD_MAGIC);
            env.extend_from_slice(&nonce_bytes);
            env.extend_from_slice(&ciphertext);
            env
        } else {
            data.to_vec()
        };

        let seq = TMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let tmp_file = target_file.with_extension(format!("tmp.{}.{}.{}", std::process::id(), seq, nanos));

        {
            let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp_file)?;
            file.write_all(&stored_payload)?;
            file.sync_all()?;
        }

        fs::rename(tmp_file, &target_file)?;
        Ok(format!("blake3:{}", digest))
    }

    /// Reads a chunk and verifies AES-256-GCM AEAD authentication (when configured) and BLAKE3 CAS integrity.
    pub fn read_chunk(&self, chunk_id: &str) -> io::Result<Vec<u8>> {
        let target_file = self.chunk_path(chunk_id)?;
        if !target_file.exists() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("Chunk not found: {}", chunk_id),
            ));
        }

        secure_dir(target_file.parent().unwrap())?;
        let buffer = read_regular(&target_file)?;
        let expected = Self::normalize_id(chunk_id);

        let plaintext = if let Some(ref key) = self.encryption_key {
            if buffer.len() <= AEAD_OVERHEAD
                || buffer.len() > CHUNK_SIZE + AEAD_OVERHEAD
                || !buffer.starts_with(AEAD_MAGIC)
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "AES-256-GCM envelope missing or invalid size on chunk {}",
                        chunk_id
                    ),
                ));
            }
            let cipher = Aes256Gcm::new_from_slice(key)
                .map_err(|_| invalid("invalid AES-256-GCM key length"))?;
            let nonce = Nonce::from_slice(&buffer[AEAD_MAGIC.len()..AEAD_MAGIC.len() + AEAD_NONCE_LEN]);
            let ct = &buffer[AEAD_MAGIC.len() + AEAD_NONCE_LEN..];
            cipher
                .decrypt(
                    nonce,
                    Payload {
                        msg: ct,
                        aad: expected.as_bytes(),
                    },
                )
                .map_err(|_| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!(
                            "AES-256-GCM tamper detected on {}: AEAD authentication tag verification failed",
                            chunk_id
                        ),
                    )
                })?
        } else {
            let actual = blake3::hash(&buffer).to_hex().to_string();
            if !buffer.is_empty() && buffer.len() <= CHUNK_SIZE && actual == expected {
                return Ok(buffer);
            }
            if buffer.starts_with(AEAD_MAGIC) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "encrypted chunk {} requires PMBS_ENCRYPTION_KEY",
                        chunk_id
                    ),
                ));
            }
            if buffer.is_empty() || buffer.len() > CHUNK_SIZE {
                return Err(invalid("invalid stored chunk size"));
            }
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Bit-rot detected on {}: expected={}, actual={}", chunk_id, expected, actual),
            ));
        };

        if !verify_cas_digest(&plaintext, expected) {
            let actual = blake3_digest(&plaintext);
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Bit-rot detected on {}: expected={}, actual={}", chunk_id, expected, actual),
            ));
        }

        Ok(plaintext)
    }

    /// Validate structure before any paths are created, then audit full file content.
    pub fn validate_manifest(&self, m: &BackupManifest) -> io::Result<()> {
        validate_name(&m.id)?; validate_name(&m.backup_type)?;
        chrono::DateTime::parse_from_rfc3339(&m.backup_time).map_err(|_| invalid("invalid backup timestamp"))?;
        if m.verified || m.verified_at.is_some() { return Err(invalid("caller cannot assert verification")); }
        if !m.gc_root { return Err(invalid("active PMBS manifest must declare gc_root: true")); }
        match m.manifest_class {
            ManifestClass::Canonical => {
                if m.quarantine || m.parent_baseline.is_some() || m.merge_state.is_some() {
                    return Err(invalid("canonical manifest cannot carry forensic quarantine metadata"));
                }
            }
            ManifestClass::Forensic => {
                if !m.quarantine {
                    return Err(invalid("forensic manifest must set quarantine: true"));
                }
                let baseline = m.parent_baseline.as_deref().ok_or_else(|| invalid("forensic manifest requires parent_baseline"))?;
                if !baseline.starts_with("snap_worm_pre_alert_") {
                    return Err(invalid("forensic parent_baseline must start with snap_worm_pre_alert_"));
                }
                if m.merge_state.is_none() {
                    return Err(invalid("forensic manifest requires merge_state"));
                }
            }
        }
        let mut total = 0u64; let mut count = 0usize;
        if m.files.len() > 10000 { return Err(invalid("too many files")); }
        for (key, f) in &m.files {
            validate_file_path(key)?;
            if is_excluded_derived_cache_target(key) {
                return Err(invalid("Law 28 violation: manifest cannot include nosav/cache or @space_*_ged_qdrant derived cache paths"));
            }
            if m.manifest_class == ManifestClass::Canonical && is_quarantine_volume(key) {
                return Err(invalid("canonical manifest cannot include __quarantine branch paths"));
            }
            if key != &f.path || f.chunks_count != f.chunks.len() { return Err(invalid("file identity or chunk count mismatch")); }
            if !f.digest.starts_with("blake3:") { return Err(invalid("file digest must be BLAKE3")); }
            validate_chunk_id(&f.digest)?;
            let mut offset = 0u64;
            let mut b3_hash = blake3::Hasher::new();
            for (idx, c) in f.chunks.iter().enumerate() {
                validate_chunk_id(&c.id)?;
                if c.offset != offset || c.size == 0 || c.size > CHUNK_SIZE
                    || (idx + 1 < f.chunks.len() && c.size != CHUNK_SIZE) { return Err(invalid("invalid chunk layout")); }
                offset = offset.checked_add(c.size as u64).ok_or_else(|| invalid("file size overflow"))?;
                let bytes = self.read_chunk(&c.id).map_err(|_| invalid("missing or corrupt referenced chunk"))?;
                if bytes.len() != c.size { return Err(invalid("chunk size mismatch")); }
                b3_hash.update(&bytes);
            }
            if offset != f.size || format!("blake3:{}", b3_hash.finalize().to_hex()) != f.digest { return Err(invalid("file size or digest mismatch")); }
            total = total.checked_add(f.size).ok_or_else(|| invalid("total size overflow"))?;
            count = count.checked_add(f.chunks.len()).ok_or_else(|| invalid("chunk count overflow"))?;
        }
        if total != m.total_logical_bytes || count != m.chunks_count { return Err(invalid("snapshot aggregate mismatch")); }
        Ok(())
    }
    /// Publish immutable snapshots: exact retries succeed, conflicting contents never replace.
    pub fn save_snapshot(&self, manifest: &BackupManifest) -> io::Result<()> {
        self.publish_snapshot(manifest, false)
    }
    /// Conditional create: even an exact existing retry is refused, atomically.
    pub fn create_snapshot(&self, manifest: &BackupManifest) -> io::Result<()> {
        self.publish_snapshot(manifest, true)
    }
    fn publish_snapshot(&self, manifest: &BackupManifest, create_only: bool) -> io::Result<()> {
        self.validate_manifest(manifest)?;
        let type_dir = self.snapshots_dir.join(&manifest.backup_type); secure_dir(&type_dir)?;
        let snap_dir = type_dir.join(&manifest.id); secure_dir(&snap_dir)?;
        if create_only {
            File::open(&self.snapshots_dir)?.sync_all()?;
            File::open(&type_dir)?.sync_all()?;
        }
        let target = snap_dir.join("manifest.json");
        let value = serde_json::to_value(manifest).map_err(|_| invalid("invalid manifest"))?;
        if create_only && fs::symlink_metadata(&target).is_ok() {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, "snapshot identity already exists"));
        }
        if target.exists() {
            let previous: serde_json::Value = serde_json::from_slice(&read_regular(&target)?).map_err(|_| invalid("invalid existing manifest"))?;
            return if previous == value { Ok(()) } else { Err(io::Error::new(io::ErrorKind::AlreadyExists, "snapshot identity conflict")) };
        }
        let seq = TMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let temp = snap_dir.join(format!("manifest.tmp.{}.{}", std::process::id(), seq));
        let mut temp_owned = false;
        let result = (|| {
            let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&temp)?;
            temp_owned = true;
            file.write_all(&serde_json::to_vec_pretty(&value).map_err(|_| invalid("invalid manifest"))?)?;
            file.sync_all()?;
            fs::hard_link(&temp, &target)?;
            File::open(&snap_dir)?.sync_all()
        })();
        if temp_owned { let _ = fs::remove_file(&temp); }
        if result.is_ok() {
            let _ = self.sync_gc_roots();
        }
        result
    }

    /// Returns all active CAS chunk IDs (`blake3:<hex>`) protected as immutable GC roots
    /// across all active `Canonical` and `Forensic` PMBS manifests (`gc_root: true`).
    pub fn active_gc_roots(&self) -> BTreeSet<String> {
        let mut roots = BTreeSet::new();
        for snap in self.list_snapshots() {
            if !snap.gc_root {
                continue;
            }
            if snap.manifest_class == ManifestClass::Forensic
                && snap.merge_state == Some(MergeState::Discarded)
            {
                continue;
            }
            for file in snap.files.values() {
                for chunk in &file.chunks {
                    let clean = Self::normalize_id(&chunk.id);
                    roots.insert(format!("blake3:{}", clean));
                }
            }
        }
        roots
    }

    /// Checks whether a given chunk ID is protected as an active PMBS GC root.
    pub fn is_gc_root(&self, chunk_id: &str) -> bool {
        let canonical = format!("blake3:{}", Self::normalize_id(chunk_id));
        self.active_gc_roots().contains(&canonical)
    }

    /// Persists the active GC root registry to `<root_dir>/gc_roots.json` and
    /// `<chunks_dir>/.pmbs_gc_roots.json` so MeshFS garbage collection never prunes backed-up chunks.
    pub fn sync_gc_roots(&self) -> io::Result<BTreeSet<String>> {
        let roots = self.active_gc_roots();
        let payload = serde_json::to_vec_pretty(&serde_json::json!({
            "datastore": self.name,
            "gcRoot": true,
            "chunkIds": roots,
        }))
        .map_err(|_| invalid("failed to serialize gc_roots"))?;

        for target in [
            self.root_dir.join("gc_roots.json"),
            self.chunks_dir.join(".pmbs_gc_roots.json"),
        ] {
            let seq = TMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
            let tmp = target.with_extension(format!("tmp.{}.{}", std::process::id(), seq));
            if let Ok(mut f) = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&tmp)
            {
                if f.write_all(&payload).is_ok() && f.sync_all().is_ok() {
                    let _ = fs::rename(&tmp, &target);
                }
                let _ = fs::remove_file(&tmp);
            }
        }
        Ok(roots)
    }

    /// Loads all snapshot manifests within this datastore.
    pub fn list_snapshots(&self) -> Vec<BackupManifest> {
        let mut results = Vec::new();
        if !self.snapshots_dir.exists() {
            return results;
        }

        if let Ok(type_entries) = fs::read_dir(&self.snapshots_dir) {
            for type_entry in type_entries.flatten() {
                if type_entry.file_type().map(|t| t.is_dir() && !t.is_symlink()).unwrap_or(false) {
                    if validate_name(&type_entry.file_name().to_string_lossy()).is_err() { continue; }
                    if let Ok(snap_entries) = fs::read_dir(type_entry.path()) {
                        for snap_entry in snap_entries.flatten() {
                            if !snap_entry.file_type().map(|t| t.is_dir() && !t.is_symlink()).unwrap_or(false) || validate_name(&snap_entry.file_name().to_string_lossy()).is_err() { continue; }
                            let manifest_path = snap_entry.path().join("manifest.json");
                            if manifest_path.exists() {
                                if let Ok(content) = read_regular(&manifest_path).and_then(|v| String::from_utf8(v).map_err(|_| invalid("invalid manifest encoding"))) {
                                    if let Ok(manifest) = serde_json::from_str::<BackupManifest>(&content) {
                                        results.push(manifest);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        results.sort_by(|a, b| b.backup_time.cmp(&a.backup_time));
        results
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_datastore_chunking_and_deduplication() {
        let tmp_dir = std::env::temp_dir().join(format!("pmbs-test-{}", std::process::id()));
        let ds = Datastore::new(&tmp_dir, "test-store").unwrap();

        let data = b"PMBS Pure Rust Enterprise Backup 2026";
        let chunk_id = ds.write_chunk(data).unwrap();
        assert!(chunk_id.starts_with("blake3:"));

        // Deduplication test: re-writing the same data returns same ID without duplicate storage
        let chunk_id_dup = ds.write_chunk(data).unwrap();
        assert_eq!(chunk_id, chunk_id_dup);

        // Verification of read data
        let read_back = ds.read_chunk(&chunk_id).unwrap();
        assert_eq!(read_back, data);

        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_zero_transit_shared_cas_pool_with_meshfs() {
        let tmp_dir = std::env::temp_dir().join(format!("pmbs-shared-cas-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp_dir);
        let meshfs_chunks = tmp_dir.join("meshfs").join("chunks");
        let pmbs_base = tmp_dir.join("pmbs");

        // Simulate MeshFS writing a 4MB-style BLAKE3 chunk directly into `<meshfs_chunks>/<prefix>/<blake3>`
        let payload = b"Zero-Transit Unified CAS Payload between MeshFS, MeshFS-S3, and PMBS v2.4.1";
        let digest = blake3_digest(payload);
        let prefix = &digest[..2];
        let meshfs_chunk_file = meshfs_chunks.join(prefix).join(&digest);
        fs::create_dir_all(meshfs_chunk_file.parent().unwrap()).unwrap();
        fs::set_permissions(&meshfs_chunks, fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(meshfs_chunk_file.parent().unwrap(), fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(&meshfs_chunk_file, payload).unwrap();

        // Open PMBS datastore pointing to the shared MeshFS CAS chunk pool
        let ds = Datastore::with_shared_chunks(&pmbs_base, "datastore-default", &meshfs_chunks).unwrap();
        assert_eq!(ds.chunks_dir, meshfs_chunks);

        // PMBS immediately sees and verifies the chunk written by MeshFS without duplicating bytes!
        assert!(ds.has_chunk(&digest));
        assert_eq!(ds.read_chunk(&digest).unwrap(), payload);

        // Writing the same payload via PMBS deduplicates against the existing MeshFS chunk
        let chunk_id = ds.write_chunk(payload).unwrap();
        assert_eq!(chunk_id, format!("blake3:{}", digest));

        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_v251_quarantine_branch_exclusion_forensic_manifest_and_gc_roots() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "pmbs-v251-forensic-gc-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp_dir);
        let ds = Datastore::new(&tmp_dir, "datastore-default").unwrap();

        // 1. Verify canonical schedule excludes volumes ending in __quarantine
        let all_volumes = ["vol_prod", "vol_prod__quarantine", "vol_db", "vol_hr__quarantine"];
        let canonical_only = filter_canonical_volumes(all_volumes);
        assert_eq!(canonical_only, vec!["vol_prod", "vol_db"]);
        assert!(is_quarantine_volume("vol_prod__quarantine"));
        assert!(!is_quarantine_volume("vol_prod"));

        // 2. Write canonical and forensic chunks
        let canonical_bytes = b"Canonical Clean Production Volume Bytes v2.5.1";
        let canonical_chunk_id = ds.write_chunk(canonical_bytes).unwrap();
        let forensic_bytes = b"Forensic Quarantined Branch Payload Under Investigation";
        let forensic_chunk_id = ds.write_chunk(forensic_bytes).unwrap();

        let canonical_manifest = BackupManifest {
            id: "snap-canonical-01".to_string(),
            backup_type: "volume".to_string(),
            backup_time: chrono::Utc::now().to_rfc3339(),
            files: HashMap::from([(
                "clean.dat".to_string(),
                BackupFile {
                    path: "clean.dat".to_string(),
                    size: canonical_bytes.len() as u64,
                    digest: format!("blake3:{}", blake3_digest(canonical_bytes)),
                    chunks_count: 1,
                    chunks: vec![ChunkRef {
                        id: canonical_chunk_id.clone(),
                        size: canonical_bytes.len(),
                        offset: 0,
                    }],
                },
            )]),
            total_logical_bytes: canonical_bytes.len() as u64,
            chunks_count: 1,
            verified: false,
            verified_at: None,
            manifest_class: ManifestClass::Canonical,
            quarantine: false,
            parent_baseline: None,
            merge_state: None,
            gc_root: true,
        };
        ds.save_snapshot(&canonical_manifest).unwrap();

        // Canonical manifest must reject __quarantine paths
        let mut polluted = canonical_manifest.clone();
        polluted.id = "snap-polluted".to_string();
        let mut qfile = polluted.files.remove("clean.dat").unwrap();
        qfile.path = "vol_prod__quarantine/suspect.dat".to_string();
        polluted.files.insert(qfile.path.clone(), qfile);
        assert!(ds.validate_manifest(&polluted).is_err());

        // 3. Forensic manifest with quarantine: true, parent_baseline (snap_worm_pre_alert_*), merge_state: Pending
        let forensic_manifest = BackupManifest {
            id: "snap-forensic-01".to_string(),
            backup_type: "quarantine".to_string(),
            backup_time: chrono::Utc::now().to_rfc3339(),
            files: HashMap::from([(
                "suspect.bin".to_string(),
                BackupFile {
                    path: "suspect.bin".to_string(),
                    size: forensic_bytes.len() as u64,
                    digest: format!("blake3:{}", blake3_digest(forensic_bytes)),
                    chunks_count: 1,
                    chunks: vec![ChunkRef {
                        id: forensic_chunk_id.clone(),
                        size: forensic_bytes.len(),
                        offset: 0,
                    }],
                },
            )]),
            total_logical_bytes: forensic_bytes.len() as u64,
            chunks_count: 1,
            verified: false,
            verified_at: None,
            manifest_class: ManifestClass::Forensic,
            quarantine: true,
            parent_baseline: Some("snap_worm_pre_alert_20261104_01".to_string()),
            merge_state: Some(MergeState::Pending),
            gc_root: true,
        };
        ds.save_snapshot(&forensic_manifest).unwrap();

        // 4. Verify GC root registration for both Canonical and Forensic active manifests
        let gc_roots = ds.active_gc_roots();
        assert!(gc_roots.contains(&canonical_chunk_id));
        assert!(gc_roots.contains(&forensic_chunk_id));
        assert!(ds.is_gc_root(&canonical_chunk_id));
        assert!(ds.is_gc_root(&forensic_chunk_id));
        assert!(ds.chunks_dir.join(".pmbs_gc_roots.json").is_file());

        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_v252_aes256gcm_chunk_encryption_tamper_rejection_and_law28_exclusion() {
        assert!(is_excluded_derived_cache_target("nosav/cache/thumb.jpg"));
        assert!(is_excluded_derived_cache_target("/var/cache/shaper/nosav/cache/"));
        assert!(is_excluded_derived_cache_target("@space_compta_ged_qdrant/index.bin"));
        assert!(!is_excluded_derived_cache_target("sav/db.sql"));

        let tmp_dir = std::env::temp_dir().join(format!(
            "pmbs-v252-aead-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp_dir);
        let key = [0x5au8; 32];
        let ds = Datastore::with_encryption_key(&tmp_dir, "datastore-default", key).unwrap();

        let payload = b"CREATE TABLE ledger (id INT PRIMARY KEY); -- Tier 2 SQL backup payload";
        let chunk_id = ds.write_chunk(payload).unwrap();
        let chunk_file = ds.chunk_path(&chunk_id).unwrap();
        let on_disk = fs::read(&chunk_file).unwrap();
        assert!(on_disk.starts_with(AEAD_MAGIC));
        assert_eq!(on_disk.len(), payload.len() + AEAD_OVERHEAD);
        assert_eq!(ds.read_chunk(&chunk_id).unwrap(), payload);

        // Flip 1 byte in stored ciphertext -> AES-256-GCM AEAD authentication fails closed!
        let mut tampered = on_disk.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0x01;
        fs::write(&chunk_file, &tampered).unwrap();
        let err = ds.read_chunk(&chunk_id).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(err.to_string().contains("AES-256-GCM tamper detected"));

        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn unkeyed_plaintext_chunk_starting_with_pmbsaead_magic_roundtrips_cleanly() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "pmbs-v252-magic-collision-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp_dir);
        let ds = Datastore::new_internal(&tmp_dir, "datastore-unkeyed", None, None).unwrap();

        let mut payload = b"PMBSAEAD".to_vec();
        payload.extend_from_slice(b"_legitimate_unencrypted_vm_disk_or_file_bytes_v2.5.2");
        let chunk_id = ds.write_chunk(&payload).unwrap();
        assert_eq!(
            chunk_id,
            format!("blake3:{}", blake3::hash(&payload).to_hex())
        );

        // Re-writing deduplicates via read_chunk without false-positive magic rejection
        assert_eq!(ds.write_chunk(&payload).unwrap(), chunk_id);
        assert_eq!(ds.read_chunk(&chunk_id).unwrap(), payload);

        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn encrypted_chunk_read_without_key_reports_requires_encryption_key() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "pmbs-v252-missing-key-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp_dir);
        let key = [0xa5u8; 32];
        let keyed_ds = Datastore::with_encryption_key(&tmp_dir, "datastore-aead", key).unwrap();

        let payload = b"Confidential Tier 2 SQL dump protected by AES-256-GCM";
        let chunk_id = keyed_ds.write_chunk(payload).unwrap();

        let unkeyed_ds =
            Datastore::new_internal(&tmp_dir, "datastore-aead", None, None).unwrap();
        let err = unkeyed_ds.read_chunk(&chunk_id).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        let msg = err.to_string();
        assert!(
            msg.contains("encrypted chunk") && msg.contains("requires PMBS_ENCRYPTION_KEY"),
            "unexpected error message: {msg}"
        );

        let _ = fs::remove_dir_all(&tmp_dir);
    }
}
