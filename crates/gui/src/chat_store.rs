//! Profile-scoped chat persistence: chunked storage, index, manifest, and eviction.
//!
//! Layout: `data_dir/chat/<channel_key>/` with index.json, messages/chunk_*.json, images/.

use rip_identity::channel::derive_room_hash;
use rip_identity::storage::LocalGroupData;
use rip_signaling::protocol::GroupInfo;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

use crate::views::in_call::ChatEntry;

const CHUNK_SIZE: usize = 100;
const CHAT_DIR: &str = "chat";
const INDEX_FILE: &str = "index.json";
const MESSAGES_DIR: &str = "messages";
const IMAGES_DIR: &str = "images";
const MANIFEST_FILE: &str = "manifest.json";

/// Lightweight index entry for virtualization (no text/image bytes).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct IndexEntry {
    pub id: u32,
    pub name: String,
    pub timestamp: u64,
    pub text_len: usize,
    pub has_image: bool,
    /// Filename in images/ e.g. "0_5.png"
    pub image_ref: Option<String>,
}

/// Channel index: message count and per-message metadata.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct ChannelIndex {
    pub chunk_size: usize,
    pub entries: Vec<IndexEntry>,
}

/// Manifest entry for eviction (oldest first).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ManifestChunk {
    pub channel_key: String,
    pub chunk_id: u32,
    pub chunk_path: String,
    pub size_bytes: u64,
    pub oldest_ts: u64,
}

/// Profile manifest: all chunks for eviction.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct ProfileManifest {
    pub chunks: Vec<ManifestChunk>,
}

/// Stored message (image as ref, not bytes).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct StoredMessage {
    id: u32,
    name: String,
    text: String,
    timestamp: u64,
    image_ref: Option<String>,
}

/// Resolve channel_key and chat root. Returns None when no profile or channel.
pub fn resolve_channel_path(
    data_dir: &Path,
    selected_group: Option<&str>,
    selected_channel: Option<&str>,
    local_groups: &[LocalGroupData],
    _groups: &[GroupInfo],
) -> Option<(PathBuf, String)> {
    let gid = selected_group?;
    let cid = selected_channel?;
    let chat_root = data_dir.join(CHAT_DIR);

    let channel_key = if let Ok(idx) = gid.parse::<usize>() {
        if idx < local_groups.len() {
            let group = &local_groups[idx];
            if let Ok(ch_idx) = cid.parse::<usize>() {
                if let Some(ch) = group.channels.get(ch_idx) {
                    derive_room_hash(&group.group_pk, &ch.id)
                } else {
                    return None;
                }
            } else {
                return None;
            }
        } else {
            return None;
        }
    } else {
        // Server group: group_id and channel_id are strings
        let mut hasher = Sha256::new();
        hasher.update(gid.as_bytes());
        hasher.update(b":");
        hasher.update(cid.as_bytes());
        let hash: [u8; 32] = hasher.finalize().into();
        let mut hex = String::with_capacity(64);
        for b in hash {
            hex.push_str(&format!("{:02x}", b));
        }
        format!("srv_{}", hex)
    };

    Some((chat_root, channel_key))
}

/// Channel chat root: `data_dir/chat/channel_key/`
pub fn channel_chat_root(data_dir: &Path, channel_key: &str) -> PathBuf {
    data_dir.join(CHAT_DIR).join(channel_key)
}

fn messages_dir(root: &Path) -> PathBuf {
    root.join(MESSAGES_DIR)
}

fn images_dir(root: &Path) -> PathBuf {
    root.join(IMAGES_DIR)
}

fn chunk_path(root: &Path, chunk_id: u32) -> PathBuf {
    messages_dir(root).join(format!("chunk_{:03}.json", chunk_id))
}

fn manifest_path(data_dir: &Path) -> PathBuf {
    data_dir.join(CHAT_DIR).join(MANIFEST_FILE)
}

/// Load channel index. Returns empty index if missing.
pub fn load_index(root: &Path) -> std::io::Result<ChannelIndex> {
    let path = root.join(INDEX_FILE);
    if path.exists() {
        let data = std::fs::read_to_string(&path)?;
        serde_json::from_str(&data)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
    } else {
        Ok(ChannelIndex {
            chunk_size: CHUNK_SIZE,
            entries: Vec::new(),
        })
    }
}

/// Load profile manifest. Returns empty manifest if missing.
pub fn load_manifest(data_dir: &Path) -> std::io::Result<ProfileManifest> {
    let path = manifest_path(data_dir);
    if path.exists() {
        let data = std::fs::read_to_string(&path)?;
        serde_json::from_str(&data)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
    } else {
        Ok(ProfileManifest::default())
    }
}

/// Load message body for index i. Reads from chunk file.
pub fn load_message(
    root: &Path,
    index: &ChannelIndex,
    i: usize,
) -> std::io::Result<Option<ChatEntry>> {
    if i >= index.entries.len() {
        return Ok(None);
    }
    let chunk_id = (i / CHUNK_SIZE) as u32;
    let local_idx = i % CHUNK_SIZE;
    let path = chunk_path(root, chunk_id);
    if !path.exists() {
        return Ok(None);
    }
    let data = std::fs::read_to_string(&path)?;
    let messages: Vec<StoredMessage> = serde_json::from_str(&data)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    let stored = messages.get(local_idx).cloned();
    let Some(stored) = stored else {
        return Ok(None);
    };
    let image_data = if let Some(ref ref_name) = stored.image_ref {
        let img_path = images_dir(root).join(ref_name);
        std::fs::read(img_path).ok()
    } else {
        None
    };
    Ok(Some(ChatEntry {
        id: stored.id,
        name: stored.name,
        text: stored.text,
        timestamp: stored.timestamp,
        image_data,
    }))
}

/// Load message bodies for indices [start, end). Returns Vec with Some for found, None for missing.
pub fn load_messages_range(
    root: &Path,
    index: &ChannelIndex,
    start: usize,
    end: usize,
) -> std::io::Result<Vec<Option<ChatEntry>>> {
    let end = end.min(index.entries.len());
    let mut out = Vec::with_capacity(end.saturating_sub(start));
    for i in start..end {
        out.push(load_message(root, index, i)?);
    }
    Ok(out)
}

/// Infer image extension from raw bytes.
fn image_ext(bytes: &[u8]) -> &'static str {
    if bytes.len() >= 8 {
        if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            return "png";
        }
        if bytes.len() >= 2 && bytes[0] == 0xff && bytes[1] == 0xd8 {
            return "jpg";
        }
        if bytes.len() >= 6 && (bytes[0..6] == *b"GIF87a" || bytes[0..6] == *b"GIF89a") {
            return "gif";
        }
        if bytes.len() >= 12 && &bytes[8..12] == b"WEBP" {
            return "webp";
        }
    }
    "png"
}

/// Append a message to the store. Creates dirs, chunk, index, manifest. Runs eviction if over limit.
pub fn append_message(
    data_dir: &Path,
    channel_key: &str,
    entry: &ChatEntry,
    limit_mb: Option<u64>,
) -> std::io::Result<()> {
    let root = channel_chat_root(data_dir, channel_key);
    std::fs::create_dir_all(messages_dir(&root))?;
    std::fs::create_dir_all(images_dir(&root))?;

    let mut index = load_index(&root)?;
    let msg_count = index.entries.len();
    let chunk_id = (msg_count / CHUNK_SIZE) as u32;
    let local_idx = msg_count % CHUNK_SIZE;

    let image_ref = if let Some(ref bytes) = entry.image_data {
        let ext = image_ext(bytes);
        let ref_name = format!("{}_{}.{}", chunk_id, local_idx, ext);
        let img_path = images_dir(&root).join(&ref_name);
        std::fs::write(&img_path, bytes)?;
        Some(ref_name)
    } else {
        None
    };

    index.entries.push(IndexEntry {
        id: entry.id,
        name: entry.name.clone(),
        timestamp: entry.timestamp,
        text_len: entry.text.len(),
        has_image: image_ref.is_some(),
        image_ref: image_ref.clone(),
    });

    let stored = StoredMessage {
        id: entry.id,
        name: entry.name.clone(),
        text: entry.text.clone(),
        timestamp: entry.timestamp,
        image_ref: image_ref.clone(),
    };

    let chunk_path = chunk_path(&root, chunk_id);
    let mut messages = if chunk_path.exists() {
        let data = std::fs::read_to_string(&chunk_path)?;
        serde_json::from_str::<Vec<StoredMessage>>(&data).unwrap_or_default()
    } else {
        Vec::new()
    };
    messages.push(stored);
    let json = serde_json::to_string_pretty(&messages)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    std::fs::write(&chunk_path, json)?;

    let chunk_size_bytes = std::fs::metadata(&chunk_path)?.len();
    let img_size_sum = chunk_images_size(&images_dir(&root), chunk_id);
    let chunk_total_size = chunk_size_bytes + img_size_sum;

    let index_path = root.join(INDEX_FILE);
    let index_json = serde_json::to_string_pretty(&index)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    std::fs::write(&index_path, index_json)?;

    let mut manifest = load_manifest(data_dir)?;
    let oldest_ts = if local_idx == 0 {
        entry.timestamp
    } else {
        manifest
            .chunks
            .iter()
            .find(|c| c.channel_key == channel_key && c.chunk_id == chunk_id)
            .map(|c| c.oldest_ts)
            .unwrap_or(entry.timestamp)
    };
    if let Some(mc) = manifest
        .chunks
        .iter_mut()
        .find(|c| c.channel_key == channel_key && c.chunk_id == chunk_id)
    {
        mc.size_bytes = chunk_total_size;
    } else {
        manifest.chunks.push(ManifestChunk {
            channel_key: channel_key.to_string(),
            chunk_id,
            chunk_path: chunk_path.to_string_lossy().into_owned(),
            size_bytes: chunk_total_size,
            oldest_ts,
        });
    }
    save_manifest(data_dir, &manifest)?;

    if let Some(limit) = limit_mb {
        run_eviction(data_dir, limit * 1024 * 1024)?;
    }
    Ok(())
}

fn save_manifest(data_dir: &Path, manifest: &ProfileManifest) -> std::io::Result<()> {
    let path = manifest_path(data_dir);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_string_pretty(manifest)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    std::fs::write(&path, json)
}

/// Total size of all chat files under data_dir/chat/.
pub fn total_chat_size(data_dir: &Path) -> std::io::Result<u64> {
    let chat_root = data_dir.join(CHAT_DIR);
    if !chat_root.exists() {
        return Ok(0);
    }
    let mut total = 0u64;
    for entry in std::fs::read_dir(&chat_root)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            total += dir_size(&path)?;
        } else {
            total += entry.metadata()?.len();
        }
    }
    Ok(total)
}

fn chunk_images_size(images_dir: &Path, chunk_id: u32) -> u64 {
    let prefix = format!("{}_{}", chunk_id, "");
    let mut total = 0u64;
    if let Ok(entries) = std::fs::read_dir(images_dir) {
        for e in entries.flatten() {
            if let Some(stem) = e.path().file_stem() {
                if stem.to_string_lossy().starts_with(&prefix) {
                    total += e.metadata().map(|m| m.len()).unwrap_or(0);
                }
            }
        }
    }
    total
}

fn dir_size(path: &Path) -> std::io::Result<u64> {
    let mut total = 0u64;
    for entry in std::fs::read_dir(path)? {
        let entry = entry?;
        let p = entry.path();
        if p.is_dir() {
            total += dir_size(&p)?;
        } else {
            total += entry.metadata()?.len();
        }
    }
    Ok(total)
}

/// Evict oldest chunks until total <= limit_bytes.
fn run_eviction(data_dir: &Path, limit_bytes: u64) -> std::io::Result<()> {
    let mut total = total_chat_size(data_dir)?;
    while total > limit_bytes {
        let mut manifest = load_manifest(data_dir)?;
        if manifest.chunks.is_empty() {
            break;
        }
        manifest.chunks.sort_by_key(|c| c.oldest_ts);
        let oldest = manifest.chunks.remove(0);
        total = total.saturating_sub(oldest.size_bytes);

        let root = channel_chat_root(data_dir, &oldest.channel_key);
        let chunk_path = root
            .join(MESSAGES_DIR)
            .join(format!("chunk_{:03}.json", oldest.chunk_id));
        if chunk_path.exists() {
            let _ = std::fs::remove_file(&chunk_path);
        }
        let img_dir = root.join(IMAGES_DIR);
        if let Ok(entries) = std::fs::read_dir(&img_dir) {
            let prefix = format!("{}_{}", oldest.chunk_id, "");
            for e in entries.flatten() {
                let p = e.path();
                if let Some(stem) = p.file_stem() {
                    if stem.to_string_lossy().starts_with(&prefix) {
                        let _ = std::fs::remove_file(&p);
                    }
                }
            }
        }

        rebuild_index_after_eviction(&root)?;
        save_manifest(data_dir, &manifest)?;
    }
    Ok(())
}

fn rebuild_index_after_eviction(root: &Path) -> std::io::Result<()> {
    let msg_dir = messages_dir(root);
    if !msg_dir.exists() {
        let index = ChannelIndex {
            chunk_size: CHUNK_SIZE,
            entries: Vec::new(),
        };
        let json = serde_json::to_string_pretty(&index)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        std::fs::write(root.join(INDEX_FILE), json)?;
        return Ok(());
    }
    let mut chunk_files: Vec<_> = std::fs::read_dir(&msg_dir)?
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .collect();
    chunk_files.sort_by_key(|e| e.path());

    let mut entries = Vec::new();
    for f in chunk_files {
        let data = std::fs::read_to_string(f.path())?;
        let messages: Vec<StoredMessage> = serde_json::from_str(&data).unwrap_or_default();
        for m in &messages {
            entries.push(IndexEntry {
                id: m.id,
                name: m.name.clone(),
                timestamp: m.timestamp,
                text_len: m.text.len(),
                has_image: m.image_ref.is_some(),
                image_ref: m.image_ref.clone(),
            });
        }
    }
    let index = ChannelIndex {
        chunk_size: CHUNK_SIZE,
        entries,
    };
    let json = serde_json::to_string_pretty(&index)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    std::fs::write(root.join(INDEX_FILE), json)
}

/// Rebuild index from remaining chunk files after evicting oldest chunk.
#[cfg(test)]
mod tests {
    use super::*;
    use rip_identity::channel::derive_channel_id;
    use rip_identity::storage::LocalGroupData;
    use rip_identity::storage::RendezvousHint;

    #[test]
    fn resolve_channel_path_local_group() {
        let dir = std::env::temp_dir().join("rip_chat_test_resolve");
        let _ = std::fs::create_dir_all(&dir);
        let group_pk = [1u8; 32];
        let ch_id = derive_channel_id(&group_pk, "general");
        let group = LocalGroupData {
            group_pk,
            group_name: "Test".into(),
            channels: vec![rip_identity::channel::ChannelEntry {
                name: "general".into(),
                id: ch_id,
            }],
            rendezvous: RendezvousHint {
                server_url: String::new(),
                server_token: String::new(),
            },
            credential: None,
            delegation: None,
            issuer_delegation: None,
            owner_key_enc: None,
            revocations: Vec::new(),
            pending_invite: None,
            spent_invite_nonces: Vec::new(),
        };
        let local = vec![group];
        let groups: Vec<GroupInfo> = vec![];

        let (root, key) =
            resolve_channel_path(&dir, Some("0"), Some("0"), &local, &groups).unwrap();
        assert_eq!(root, dir.join("chat"));
        assert_eq!(key.len(), 64);
        assert!(key.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(key, derive_room_hash(&[1u8; 32], &ch_id));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_channel_path_server_group() {
        let dir = std::env::temp_dir().join("rip_chat_test_srv");
        let _ = std::fs::create_dir_all(&dir);
        let groups: Vec<LocalGroupData> = vec![];

        let (root, key) =
            resolve_channel_path(&dir, Some("abc-123"), Some("ch-456"), &groups, &[]).unwrap();
        assert_eq!(root, dir.join("chat"));
        assert!(key.starts_with("srv_"));
        assert_eq!(key.len(), 4 + 64);
        assert!(key[4..].chars().all(|c| c.is_ascii_hexdigit()));

        let (_, key2) =
            resolve_channel_path(&dir, Some("abc-123"), Some("ch-456"), &groups, &[]).unwrap();
        assert_eq!(key, key2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn append_and_load_message() {
        let dir = std::env::temp_dir().join("rip_chat_test_append");
        let _ = std::fs::create_dir_all(&dir);
        let key = "test_ch";
        let root = channel_chat_root(&dir, key);
        std::fs::create_dir_all(&root).unwrap();

        let entry = crate::views::in_call::ChatEntry {
            id: 1,
            name: "Alice".into(),
            text: "Hello".into(),
            timestamp: 1000,
            image_data: None,
        };
        append_message(&dir, key, &entry, None).unwrap();

        let index = load_index(&root).unwrap();
        assert_eq!(index.entries.len(), 1);
        assert_eq!(index.entries[0].id, 1);
        assert_eq!(index.entries[0].name, "Alice");
        assert_eq!(index.entries[0].text_len, 5);

        let loaded = load_message(&root, &index, 0).unwrap();
        assert!(loaded.is_some());
        let m = loaded.unwrap();
        assert_eq!(m.text, "Hello");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
