use serde::{de::{MapAccess, SeqAccess, Visitor}, Deserialize, Deserializer, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{fs, io::Write, path::{Path, PathBuf}, time::{SystemTime, UNIX_EPOCH}};
use tempfile::NamedTempFile;
use uuid::Uuid;

pub type Result<T> = std::result::Result<T, String>;
const MAX_BYTES: usize = 100 * 1024 * 1024;
const RECOVERY_LIMIT: usize = 2;
const TRASH_LIMIT: usize = 10;
const TRASH_TTL_MS: u64 = 10 * 24 * 60 * 60 * 1000;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrashEntry { pub id: String, pub name: String, pub deleted_at: u64 }
#[derive(Serialize, Deserialize)]
struct TrashedBoard { name: String, deleted_at: u64, content: String }

#[derive(Serialize)]
pub struct BoardFile { pub name: String, pub modified: u64 }
#[derive(Serialize)]
pub struct LoadedBoard { pub name: String, pub content: String, pub revision: String }
#[derive(Serialize)]
pub struct SavedBoard { pub name: String, pub revision: String, pub conflict: bool }

pub fn hash(content: &str) -> String { format!("{:x}", Sha256::digest(content.as_bytes())) }
fn now() -> u64 { SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64 }
fn io(e: impl std::fmt::Display) -> String { e.to_string() }

pub fn valid_name(name: &str) -> Result<()> {
    let stem = name.strip_suffix(".excalidraw").ok_or("文件须以 .excalidraw 结尾")?;
    let base = stem.split('.').next().unwrap_or("").to_ascii_uppercase();
    if stem.is_empty() || name.len() > 180 || stem.trim() != stem || stem.ends_with('.') ||
        name.chars().any(|c| c.is_control() || "<>:\"/\\|?*".contains(c)) || stem.starts_with('.') ||
        ["CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9"].contains(&base.as_str()) {
        return Err("文件名包含不允许的字符、保留名称，或过长".into());
    }
    Ok(())
}

// Retain just the shape needed by the document header. Every key and value,
// including unknown fields, goes through serde_json's normal string, number
// and nesting checks. No element, point or image tree is built.
#[derive(PartialEq)]
enum JsonShape {
    TypeKey, ElementsKey, Excalidraw, Array, Board, Other,
    ReservedKey, NeedsValue,
}

impl<'de> Deserialize<'de> for JsonShape {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        deserializer.deserialize_any(ShapeVisitor)
    }
}

struct ShapeVisitor;

impl<'de> Visitor<'de> for ShapeVisitor {
    type Value = JsonShape;

    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("a JSON value")
    }

    fn visit_unit<E>(self) -> std::result::Result<JsonShape, E> { Ok(JsonShape::Other) }
    fn visit_bool<E>(self, _: bool) -> std::result::Result<JsonShape, E> { Ok(JsonShape::Other) }
    fn visit_i64<E>(self, _: i64) -> std::result::Result<JsonShape, E> { Ok(JsonShape::Other) }
    fn visit_u64<E>(self, _: u64) -> std::result::Result<JsonShape, E> { Ok(JsonShape::Other) }
    fn visit_f64<E>(self, _: f64) -> std::result::Result<JsonShape, E> { Ok(JsonShape::Other) }

    fn visit_str<E>(self, text: &str) -> std::result::Result<JsonShape, E> {
        Ok(match text {
            "type" => JsonShape::TypeKey,
            "elements" => JsonShape::ElementsKey,
            "excalidraw" => JsonShape::Excalidraw,
            key if key.starts_with("$serde_json::private::") => JsonShape::ReservedKey,
            _ => JsonShape::Other,
        })
    }

    fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> std::result::Result<JsonShape, S::Error> {
        let mut shape = JsonShape::Array;
        while let Some(value) = seq.next_element::<JsonShape>()? {
            if value == JsonShape::NeedsValue { shape = JsonShape::NeedsValue; }
        }
        Ok(shape)
    }

    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> std::result::Result<JsonShape, M::Error> {
        let (mut is_excalidraw, mut has_elements, mut needs_value) = (false, false, false);
        while let Some((key, value)) = map.next_entry::<JsonShape, JsonShape>()? {
            // Like Value's map insertion, a later duplicate replaces the earlier value.
            needs_value |= value == JsonShape::NeedsValue;
            match key {
                JsonShape::TypeKey => is_excalidraw = value == JsonShape::Excalidraw,
                JsonShape::ElementsKey => has_elements = value == JsonShape::Array,
                JsonShape::ReservedKey => needs_value = true,
                _ => {}
            }
        }
        Ok(if needs_value {
            JsonShape::NeedsValue
        } else if is_excalidraw && has_elements {
            JsonShape::Board
        } else {
            JsonShape::Other
        })
    }
}

pub fn validate_board(content: &str) -> Result<()> {
    if content.len() > MAX_BYTES { return Err("画布超过 100 MB，请拆分后保存".into()); }
    let valid = match serde_json::from_str::<JsonShape>(content).map_err(io)? {
        JsonShape::Board => true,
        // Features such as raw_value can give serde_json's internal keys
        // special meaning. Defer to Value for those unusual documents.
        JsonShape::NeedsValue => {
            let v: Value = serde_json::from_str(content).map_err(io)?;
            v.get("type").and_then(Value::as_str) == Some("excalidraw")
                && v.get("elements").is_some_and(Value::is_array)
        }
        _ => false,
    };
    if !valid {
        return Err("不是有效的 Excalidraw 画布".into());
    }
    Ok(())
}

/// Tempfile is created on the same volume. persist replaces atomically on Windows and Unix.
pub fn atomic_write(path: &Path, content: &str) -> Result<()> {
    let parent = path.parent().ok_or("无效路径")?;
    fs::create_dir_all(parent).map_err(io)?;
    let mut temp = NamedTempFile::new_in(parent).map_err(io)?;
    temp.write_all(content.as_bytes()).map_err(io)?;
    temp.as_file().sync_all().map_err(io)?;
    temp.persist(path).map_err(io)?;
    Ok(())
}

pub struct Storage { pub root: Option<PathBuf>, pub data: PathBuf }

struct RecoveryFile {
    path: PathBuf,
    time: u64,
    digest: Option<String>,
}

impl RecoveryFile {
    fn content_hash(&self) -> Result<String> {
        match &self.digest {
            Some(value) => Ok(value.clone()),
            None => {
                let text = Storage::read_text(&self.path)?;
                validate_board(&text)?;
                Ok(hash(&text))
            }
        }
    }
}

fn recovery_files(folder: &Path) -> Result<Vec<RecoveryFile>> {
    let mut files = Vec::new();
    for entry in fs::read_dir(folder).map_err(io)? {
        let entry = entry.map_err(io)?;
        if !entry.file_type().map_err(io)?.is_file() { continue; }
        let name = entry.file_name();
        let Some((time, key)) = name.to_str().and_then(|n| n.strip_suffix(".excalidraw"))
            .and_then(|stem| stem.split_once('-')) else { continue };
        let Ok(time) = time.parse::<u64>() else { continue };
        let digest = if key.len() == 64 && key.bytes().all(|b| b.is_ascii_hexdigit()) {
            Some(key.to_owned())
        } else if Uuid::parse_str(key).is_ok() {
            None // Older versions named snapshots with a random UUID.
        } else { continue };
        files.push(RecoveryFile { path: entry.path(), time, digest });
    }
    files.sort_by(|a, b| a.time.cmp(&b.time).then(a.path.cmp(&b.path)));
    Ok(files)
}

fn prune_recovery(files: Vec<RecoveryFile>) -> Result<()> {
    let mut retained = Vec::with_capacity(RECOVERY_LIMIT);
    let mut obsolete = Vec::new();
    for file in files.into_iter().rev() {
        if retained.len() < RECOVERY_LIMIT {
            let digest = file.content_hash()?;
            if !retained.contains(&digest) {
                retained.push(digest);
                continue;
            }
        }
        obsolete.push(file.path);
    }
    for path in obsolete { fs::remove_file(path).map_err(io)?; }
    Ok(())
}

impl Storage {
    pub fn new(data: PathBuf) -> Result<Self> {
        fs::create_dir_all(data.join("recovery")).map_err(io)?;
        let config = data.join("directory.json");
        let root = if config.exists() {
            let text = fs::read_to_string(config).map_err(io)?;
            let raw: String = serde_json::from_str(&text).map_err(io)?;
            Some(PathBuf::from(raw))
        } else { None };
        let storage = Self { root, data };
        if let Err(error) = storage.compact_recovery() {
            eprintln!("Could not finish recovery snapshot cleanup: {error}");
        }
        storage.clean_trash_at(now())?;
        Ok(storage)
    }

    pub fn select(&mut self, path: PathBuf) -> Result<()> {
        let path = path.canonicalize().map_err(io)?;
        if !path.is_dir() { return Err("请选择文件夹".into()); }
        atomic_write(&self.data.join("directory.json"), &serde_json::to_string(&path).map_err(io)?)?;
        self.root = Some(path);
        Ok(())
    }

    fn path(&self, name: &str) -> Result<PathBuf> {
        valid_name(name)?;
        let root = self.root.as_ref().ok_or("请先选择画布文件夹")?.canonicalize().map_err(io)?;
        let path = root.join(name);
        if let Ok(meta) = fs::symlink_metadata(&path) {
            if meta.file_type().is_symlink() || !meta.is_file() { return Err("不支持链接或非普通文件".into()); }
            #[cfg(windows)] {
                use std::os::windows::fs::MetadataExt;
                // Reject reparse points that redirect paths (symlinks/junctions). OneDrive
                // cloud placeholders are allowed after canonical parent confinement below.
                if meta.file_attributes() & 0x400 != 0 && path.canonicalize().map_err(io)?.parent() != Some(root.as_path()) {
                    return Err("文件不在已授权目录内".into());
                }
            }
            if path.canonicalize().map_err(io)?.parent() != Some(root.as_path()) { return Err("文件不在已授权目录内".into()); }
        }
        Ok(path)
    }

    fn read_text(path: &Path) -> Result<String> {
        if fs::metadata(path).map_err(io)?.len() > MAX_BYTES as u64 { return Err("文件超过 100 MB".into()); }
        let content = fs::read_to_string(path).map_err(io)?;
        // A synced file may grow between the metadata check and the read.
        if content.len() > MAX_BYTES { return Err("文件超过 100 MB".into()); }
        Ok(content)
    }

    pub fn list(&self) -> Result<Vec<BoardFile>> {
        let root = self.root.as_ref().ok_or("请先选择画布文件夹")?;
        let mut files = Vec::new();
        for entry in fs::read_dir(root).map_err(io)? {
            let entry = entry.map_err(io)?;
            let name = entry.file_name().to_string_lossy().to_string();
            if valid_name(&name).is_ok() && self.path(&name).is_ok() {
                let modified = entry.metadata().map_err(io)?.modified().map_err(io)?.duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64;
                files.push(BoardFile { name, modified });
            }
        }
        files.sort_by(|a,b| b.modified.cmp(&a.modified).then(a.name.cmp(&b.name)));
        Ok(files)
    }

    pub fn read(&self, name: &str) -> Result<LoadedBoard> {
        let content = Self::read_text(&self.path(name)?)?;
        validate_board(&content)?;
        Ok(LoadedBoard {name: name.into(), revision:hash(&content), content})
    }

    pub fn board_revision(&self, name: &str) -> Result<String> {
        // Only the digest crosses IPC. Rename and trash independently re-read
        // and validate the file before checking this revision.
        Ok(self.read(name)?.revision)
    }

    pub fn read_if_changed(&self, name: &str, cached: &str) -> Result<Option<LoadedBoard>> {
        let content = Self::read_text(&self.path(name)?)?;
        let revision = hash(&content);
        // A hit returns no document. On a miss, validate the exact bytes hashed
        // above, even if another program has since replaced the file.
        if revision == cached { return Ok(None); }
        validate_board(&content)?;
        Ok(Some(LoadedBoard { name: name.into(), content, revision }))
    }

    fn recovery_root(&self) -> Result<PathBuf> {
        let data = self.data.canonicalize().map_err(io)?;
        let root = data.join("recovery").canonicalize().map_err(io)?;
        if root.parent() != Some(data.as_path()) { return Err("无效的恢复目录".into()); }
        Ok(root)
    }

    fn compact_recovery(&self) -> Result<()> {
        let root = self.recovery_root()?;
        for entry in fs::read_dir(&root).map_err(io)? {
            let entry = entry.map_err(io)?;
            let key = entry.file_name();
            let key = key.to_string_lossy();
            if key.len() != 64 || !key.bytes().all(|b| b.is_ascii_hexdigit()) ||
                !entry.file_type().map_err(io)?.is_dir() ||
                entry.path().canonicalize().map_err(io)?.parent() != Some(root.as_path()) { continue; }
            let entries = recovery_files(&entry.path())?;
            if entries.len() > RECOVERY_LIMIT || entries.iter().any(|f| f.digest.is_none()) {
                if let Err(error) = prune_recovery(entries) {
                    eprintln!("Keeping recovery files for {key}: {error}");
                }
            }
        }
        Ok(())
    }

    // Callers have already validated the document and name. Keep recovery on
    // the local volume, including when the board directory cannot be reached.
    fn backup(&self, name: &str, content: &str, digest: &str, previous: Option<(&str, &str)>) -> Result<()> {
        let key = hash(&format!("{:?}/{}", self.root, name));
        let root = self.recovery_root()?;
        let folder = root.join(&key);
        fs::create_dir_all(&folder).map_err(io)?;
        if folder.canonicalize().map_err(io)?.parent() != Some(root.as_path()) { return Err("无效的恢复目录".into()); }
        let mut entries = recovery_files(&folder)?;
        let name_path = folder.join("name.json");
        if !name_path.exists() {
            atomic_write(&name_path, &serde_json::to_string(name).map_err(io)?)?;
        }
        let latest = entries.last().map(RecoveryFile::content_hash).transpose()?;
        // The previous on-disk version may predate this app or have been
        // edited elsewhere. Usually it is already the latest recovery file.
        let previous = previous.filter(|(text, key)| *key != digest &&
            latest.as_deref() != Some(*key) && validate_board(text).is_ok());
        if latest.as_deref() == Some(digest) {
            let already_backed_up = match previous {
                None => true,
                Some((_, key)) => entries.iter().rev().nth(1)
                    .map(RecoveryFile::content_hash).transpose()?.as_deref() == Some(key),
            };
            if already_backed_up {
                return if entries.len() > RECOVERY_LIMIT { prune_recovery(entries) } else { Ok(()) };
            }
        }
        for (text, key) in previous.into_iter().chain(std::iter::once((content, digest))) {
            let timestamp = now().max(entries.last().map_or(0, |f| f.time.saturating_add(1)));
            let path = folder.join(format!("{timestamp}-{key}.excalidraw"));
            atomic_write(&path, text)?;
            entries.push(RecoveryFile { path, time: timestamp, digest: Some(key.into()) });
        }
        prune_recovery(entries)
    }

    pub fn save(&self, name: &str, content: &str, expected: Option<&str>) -> Result<SavedBoard> {
        validate_board(content)?;
        valid_name(name)?;
        let digest = hash(content);
        let destination = self.path(name).and_then(|path| {
            let existing = if path.try_exists().map_err(io)? { Some(Self::read_text(&path)?) } else { None };
            Ok((path, existing))
        });
        let (path, existing) = match destination {
            Ok(target) => target,
            Err(error) => {
                self.backup(name, content, &digest, None)?;
                return Err(error);
            }
        };
        let revision = existing.as_deref().map(hash);
        let conflict = revision.as_deref() != expected;
        let (target, actual_name) = if conflict {
            let short_name: String = name.trim_end_matches(".excalidraw").chars().take(24).collect();
            let machine: String = std::env::var("COMPUTERNAME").or_else(|_| std::env::var("HOSTNAME")).unwrap_or_else(|_| "device".into()).chars().filter(|c| c.is_ascii_alphanumeric()).take(16).collect();
            let copy = format!("{}-conflict-{}-{}-{}.excalidraw", short_name, machine, now(), &Uuid::new_v4().to_string()[..8]);
            (self.path(&copy)?, copy)
        } else { (path, name.into()) };
        let previous = existing.as_deref().zip(revision.as_deref()).filter(|_| !conflict);
        self.backup(&actual_name, content, &digest, previous)?;
        atomic_write(&target, content)?;
        Ok(SavedBoard { name: actual_name, revision: digest, conflict })
    }

    pub fn rename(&self, name: &str, new_name: &str, expected: &str) -> Result<()> {
        if name == new_name { return Ok(()); }
        let current = self.read(name)?;
        if current.revision != expected { return Err("文件已被外部修改，请重新打开后重命名".into()); }
        let target = self.path(new_name)?;
        if target.exists() { return Err("目标文件已存在".into()); }
        self.backup(name, &current.content, &current.revision, None)?;
        // hard_link is atomic and fails if target already exists, unlike rename on Unix.
        let source = self.path(name)?;
        fs::hard_link(&source, &target).map_err(io)?;
        fs::remove_file(source).map_err(io)?;
        Ok(())
    }

    pub fn trash(&self, name: &str, expected: &str) -> Result<()> {
        let current = self.read(name)?;
        if current.revision != expected { return Err("文件已被外部修改，请重新打开后删除".into()); }
        let timestamp = now();
        let id = format!("{:020}-{}.json", timestamp, Uuid::new_v4());
        let folder = self.trash_root()?;
        let record = TrashedBoard { name: name.into(), deleted_at: timestamp, content: current.content };
        // Persist a complete recoverable copy before removing the board.
        atomic_write(&folder.join(&id), &serde_json::to_string(&record).map_err(io)?)?;
        fs::remove_file(self.path(name)?).map_err(io)?;
        self.clean_trash_at(timestamp)?;
        Ok(())
    }

    fn trash_root(&self) -> Result<PathBuf> {
        let folder = self.data.join("trash");
        fs::create_dir_all(&folder).map_err(io)?;
        let data = self.data.canonicalize().map_err(io)?;
        let folder = folder.canonicalize().map_err(io)?;
        if folder.parent() != Some(data.as_path()) { return Err("无效的回收站目录".into()); }
        Ok(folder)
    }

    fn trash_path(&self, id: &str) -> Result<PathBuf> {
        if id.len() != 62 || !id.is_ascii() || !id.ends_with(".json") ||
            !id[..20].bytes().all(|c|c.is_ascii_digit()) || id.as_bytes()[20] != b'-' ||
            Uuid::parse_str(&id[21..57]).is_err() {
            return Err("无效的回收站记录".into());
        }
        let root = self.trash_root()?;
        let path = root.join(id);
        let meta = fs::symlink_metadata(&path).map_err(io)?;
        if !meta.is_file() || meta.file_type().is_symlink() || path.canonicalize().map_err(io)?.parent() != Some(root.as_path()) {
            return Err("无效的回收站路径".into());
        }
        Ok(path)
    }

    fn trash_entries(&self) -> Result<Vec<TrashEntry>> {
        let mut entries = Vec::new();
        for item in fs::read_dir(self.trash_root()?).map_err(io)? {
            let item = item.map_err(io)?;
            let id = item.file_name().to_string_lossy().to_string();
            // Only our UUID-named regular files can be read or pruned.
            let Ok(path) = self.trash_path(&id) else { continue };
            if fs::metadata(&path).map_err(io)?.len() > (MAX_BYTES * 2 + 1024) as u64 { return Err("回收站记录过大".into()); }
            let record: TrashedBoard = serde_json::from_str(&fs::read_to_string(path).map_err(io)?).map_err(io)?;
            entries.push(TrashEntry { id, name: record.name, deleted_at: record.deleted_at });
        }
        entries.sort_by(|a,b| b.deleted_at.cmp(&a.deleted_at).then(b.id.cmp(&a.id)));
        Ok(entries)
    }

    fn clean_trash_at(&self, timestamp: u64) -> Result<Vec<TrashEntry>> {
        // Newest first, so expired and over-limit records form a single suffix.
        // Reuse the validated metadata instead of decoding every board twice.
        let mut entries = self.trash_entries()?;
        let keep = entries
            .partition_point(|entry| timestamp.saturating_sub(entry.deleted_at) < TRASH_TTL_MS)
            .min(TRASH_LIMIT);
        for entry in entries.drain(keep..) {
            fs::remove_file(self.trash_path(&entry.id)?).map_err(io)?;
        }
        Ok(entries)
    }

    pub fn list_trash(&self) -> Result<Vec<TrashEntry>> {
        self.clean_trash_at(now())
    }

    pub fn restore_trash(&self, id: &str) -> Result<LoadedBoard> {
        self.clean_trash_at(now())?;
        let path = self.trash_path(id)?;
        let record: TrashedBoard = serde_json::from_str(&fs::read_to_string(&path).map_err(io)?).map_err(io)?;
        validate_board(&record.content)?;
        valid_name(&record.name)?;
        let name = if self.path(&record.name)?.exists() {
            format!("{}-恢复-{}.excalidraw", record.name.trim_end_matches(".excalidraw").chars().take(24).collect::<String>(), &Uuid::new_v4().to_string()[..8])
        } else { record.name };
        let saved = self.save(&name, &record.content, None)?;
        // A failed restore never removes the recoverable copy.
        fs::remove_file(path).map_err(io)?;
        Ok(LoadedBoard { name: saved.name, revision: saved.revision, content: record.content })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const A: &str = r#"{"type":"excalidraw","elements":[],"appState":{}}"#;
    const B: &str = r#"{"type":"excalidraw","elements":[],"appState":{"viewBackgroundColor":"red"}}"#;
    fn setup() -> (tempfile::TempDir, Storage) {
        let temp = tempfile::tempdir().unwrap();
        let mut storage = Storage::new(temp.path().join("settings")).unwrap();
        fs::create_dir(temp.path().join("boards")).unwrap();
        storage.select(temp.path().join("boards")).unwrap();
        (temp, storage)
    }

    fn compare_validation(input: &str) {
        let expected = serde_json::from_str::<Value>(input).is_ok_and(|v| {
            v.get("type").and_then(Value::as_str) == Some("excalidraw")
                && v.get("elements").is_some_and(Value::is_array)
        });
        assert_eq!(validate_board(input).is_ok(), expected, "{input:?}");
    }

    #[test] fn board_validation_matches_value_for_headers_and_duplicate_keys() {
        for input in [
            A, B, "", "null", "false", "0", r#""excalidraw""#, "[]", "{}",
            r#"[{"type":"excalidraw","elements":[]}]"#,
            r#"{"other":{"type":"excalidraw","elements":[]}}"#,
            r#"{"type":"excalidraw","elements":{}}"#,
            r#"{"type":null,"elements":null,"type":"excalidraw","elements":[]}"#,
            r#"{"type":"excalidraw","elements":[],"type":false}"#,
            r#"{"type":"excalidraw","elements":[],"elements":{"elements":[]}}"#,
            r#"{"\u0074ype":"excali\u0064raw","element\u0073":[true,42,null,{}]}"#,
            r#"{"type":"excalidraw","elements":[],"\u0074ype":"other"}"#,
            r#"{"type":"excalidraw","elements":[],}"#,
            r#"{"type":"excalidraw","elements":[]} {}"#,
            r#"{"type":"excalidraw","elements":[]} trailing"#,
            r#"{"$serde_json::private::RawValue":"{\"type\":\"excalidraw\",\"elements\":[]}"}"#,
            r#"{"type":"excalidraw","elements":{"$serde_json::private::RawValue":"[]"}}"#,
        ] {
            compare_validation(input);
        }
        compare_validation(&format!("\t {A}\r\n"));
        compare_validation(&format!("{A}\0"));
        for (idx, _) in A.char_indices() {
            compare_validation(&A[..idx]);
        }
    }

    #[test] fn board_validation_checks_every_nested_value_like_value() {
        for value in [
            "null", "true", "false", "-0", "-9223372036854775809", "18446744073709551616",
            "1e308", "1e309", "-1e9999", "1e-9999", "0e9999", "1.", "00", "+1", "NaN",
            r#""文字🎨""#, r#""\uD83D\uDE00""#, r#""\uD800""#, r#""\uDC00""#,
            r#""\uD800\u0001""#, r#""\u00ZZ""#, r#""\x01""#, "\"\n\"",
            r#"{"\uDFFF":0}"#, r#"{"$serde_json::private::RawValue":"bad"}"#,
            "[null,]", r#"{"a":}"#, r#"{"nested":[{"x":1.25}]}"#,
        ] {
            compare_validation(&format!(r#"{{"type":"excalidraw","elements":[{value}]}}"#));
            compare_validation(&format!(r#"{{"type":"excalidraw","elements":[],"extra":{{"x":{value}}}}}"#));
        }
        for depth in 122..=130 {
            for (open, close) in [("[", "]"), (r#"{"a":"#, "}")] {
                let value = format!("{}0{}", open.repeat(depth), close.repeat(depth));
                compare_validation(&format!(r#"{{"type":"excalidraw","elements":[],"extra":{value}}}"#));
            }
        }
    }

    #[test] fn save_conflict_and_roundtrip() {
        let (_temp,s) = setup();
        let first = s.save("测试.excalidraw", A, None).unwrap();
        assert!(!first.conflict);
        assert_eq!(s.read(&first.name).unwrap().content, A);
        let second = s.save(&first.name, B, Some(&first.revision)).unwrap();
        assert!(!second.conflict);
        let conflict = s.save(&first.name, A, Some(&first.revision)).unwrap();
        assert!(conflict.conflict);
        assert_eq!(s.read(&first.name).unwrap().content, B);
        assert_eq!(s.read(&conflict.name).unwrap().content, A);
    }
    #[test] fn refuses_traversal_reserved_names_and_bad_data() {
        let (_temp,s) = setup();
        for name in ["../a.excalidraw", "C:\\x.excalidraw", "a/b.excalidraw", "CON.excalidraw", ".excalidraw", "x.json"] { assert!(s.save(name,A,None).is_err()); }
        assert!(s.save("a.excalidraw", "{}", None).is_err());
        assert!(s.list().unwrap().is_empty());
    }

    #[test] fn conditional_read_checks_content_even_when_size_and_mtime_match() {
        let (_temp, s) = setup();
        let name = "drawing.excalidraw";
        let path = s.path(name).unwrap();
        fs::write(&path, B).unwrap();
        let modified = fs::metadata(&path).unwrap().modified().unwrap();
        let revision = s.board_revision(name).unwrap();
        assert_eq!(revision, hash(B));
        assert!(s.read_if_changed(name, &revision).unwrap().is_none());

        let changed = B.replace("red", "tan");
        assert_eq!(changed.len(), B.len());
        fs::write(&path, &changed).unwrap();
        fs::File::options().write(true).open(&path).unwrap().set_modified(modified).unwrap();
        let board = s.read_if_changed(name, &revision).unwrap().unwrap();
        assert_eq!(board.name, name);
        assert_eq!(board.content, changed);
        assert_eq!(board.revision, hash(&changed));
        assert!(s.read_if_changed(name, &board.revision).unwrap().is_none());

        // Both operations must detect a change after their preflight query.
        assert!(s.rename(name, "moved.excalidraw", &revision).is_err());
        assert!(s.trash(name, &revision).is_err());
        assert_eq!(fs::read_to_string(path).unwrap(), changed);
        assert!(s.list_trash().unwrap().is_empty());
    }

    #[test] fn revision_queries_enforce_path_size_and_validation_checks() {
        let (temp, s) = setup();
        fs::write(temp.path().join("outside.excalidraw"), A).unwrap();
        fs::write(s.path("bad.excalidraw").unwrap(), "{}").unwrap();
        fs::File::create(s.path("large.excalidraw").unwrap()).unwrap()
            .set_len(MAX_BYTES as u64 + 1).unwrap();
        for name in ["../outside.excalidraw", "missing.excalidraw", "bad.excalidraw", "large.excalidraw"] {
            assert!(s.board_revision(name).is_err());
            assert!(s.read_if_changed(name, &hash(A)).is_err());
        }
    }

    #[test] fn rename_delete_and_recovery() {
        let (_temp,s) = setup();
        let a = s.save("a.excalidraw", A, None).unwrap();
        s.save("b.excalidraw", B, None).unwrap();
        assert!(s.rename("a.excalidraw","b.excalidraw",&a.revision).is_err());
        s.rename("a.excalidraw","c.excalidraw",&a.revision).unwrap();
        assert!(s.trash("c.excalidraw","wrong").is_err());
        s.trash("c.excalidraw",&a.revision).unwrap();
        assert!(s.read("c.excalidraw").is_err());
        assert!(fs::read_dir(s.data.join("recovery")).unwrap().count() > 0);
    }
    #[test] fn settings_survive_new_instance() {
        let (_temp,s) = setup();
        atomic_write(&s.data.join("settings.json"), "{\"version\":1}").unwrap();
        let next = Storage::new(s.data.clone()).unwrap();
        assert_eq!(next.root,s.root);
        assert!(next.data.join("settings.json").exists());
    }
    #[test] fn recovery_remains_available_when_directory_is_missing() {
        let (_temp, s) = setup();
        fs::remove_dir(s.root.as_ref().unwrap()).unwrap();
        assert!(s.save("draft.excalidraw", A, None).is_err());
        let folder=fs::read_dir(s.data.join("recovery")).unwrap().next().unwrap().unwrap().path();
        assert!(fs::read_dir(folder).unwrap().any(|e|fs::read_to_string(e.unwrap().path()).ok().as_deref()==Some(A)));
    }
    #[test] fn recovery_is_ordered_bounded_and_keeps_latest() {
        let (_temp, s) = setup();
        for index in 0..30 {
            let content=format!(r#"{{"type":"excalidraw","elements":[],"sequence":{index}}}"#);
            s.backup("a.excalidraw", &content, &hash(&content), None).unwrap();
        }
        let folder=fs::read_dir(s.data.join("recovery")).unwrap().next().unwrap().unwrap().path();
        let mut files:Vec<_>=fs::read_dir(folder).unwrap().map(|e|e.unwrap().path()).filter(|p|p.extension().is_some_and(|x|x=="excalidraw")).collect();
        files.sort();
        assert_eq!(files.len(),RECOVERY_LIMIT);
        let latest:Value=serde_json::from_str(&fs::read_to_string(files.last().unwrap()).unwrap()).unwrap();
        assert_eq!(latest["sequence"],29);
    }
    #[test] fn corrupt_external_file_is_preserved_and_local_content_saved_as_copy() {
        let (_temp, s) = setup();
        let first=s.save("a.excalidraw",A,None).unwrap();
        fs::write(s.root.as_ref().unwrap().join("a.excalidraw"),"external invalid JSON").unwrap();
        let copy=s.save("a.excalidraw", B, Some(&first.revision)).unwrap();
        assert!(copy.conflict);
        assert_eq!(s.read(&copy.name).unwrap().content,B);
        assert_eq!(fs::read_to_string(s.root.as_ref().unwrap().join("a.excalidraw")).unwrap(),"external invalid JSON");
    }

    #[test] fn compacts_legacy_duplicates_and_keeps_the_latest_two_distinct_versions() {
        let (_temp, s) = setup();
        let dir = s.data.join("recovery").join(hash(&format!("{:?}/a.excalidraw", s.root)));
        fs::create_dir(&dir).unwrap();
        for (i, text) in [B,A,B,B].iter().enumerate() {
            fs::write(dir.join(format!("{}-{}.excalidraw", i+1, Uuid::new_v4())), text).unwrap();
        }
        fs::write(dir.join("unrelated.excalidraw"), "other").unwrap();
        let s = Storage::new(s.data.clone()).unwrap();
        let versions = || recovery_files(&dir).unwrap().iter()
            .map(|entry| fs::read_to_string(&entry.path).unwrap()).collect::<Vec<_>>();
        assert_eq!(versions(), [A,B]);
        assert!(dir.join("unrelated.excalidraw").exists());
        s.backup("a.excalidraw", A, &hash(A), None).unwrap();
        assert_eq!(versions(), [B,A]);
        let files = recovery_files(&dir).unwrap();
        s.backup("a.excalidraw", A, &hash(A), None).unwrap();
        assert_eq!(recovery_files(&dir).unwrap()[1].path, files[1].path);
    }

    #[test] fn first_save_of_existing_board_keeps_the_previous_content() {
        let (_temp, s) = setup();
        let name = "imported.excalidraw";
        fs::write(s.path(name).unwrap(), A).unwrap();
        s.save(name, B, Some(&hash(A))).unwrap();
        let dir = s.data.join("recovery").join(hash(&format!("{:?}/{name}", s.root)));
        let files = recovery_files(&dir).unwrap();
        assert_eq!(files.len(), 2);
        assert_eq!(fs::read_to_string(&files[0].path).unwrap(), A);
        assert_eq!(fs::read_to_string(&files[1].path).unwrap(), B);
        // External edits can be reverted to exactly the latest backup.
        let external = r#"{"type":"excalidraw","elements":[],"custom":true}"#;
        fs::write(s.path(name).unwrap(), external).unwrap();
        s.save(name, B, Some(&hash(external))).unwrap();
        let files = recovery_files(&dir).unwrap();
        assert_eq!(files.len(), 2);
        assert_eq!(fs::read_to_string(&files[0].path).unwrap(), external);
        assert_eq!(fs::read_to_string(&files[1].path).unwrap(), B);
    }

    fn seed_trash(s: &Storage, name: &str, deleted_at: u64) -> String {
        let id = format!("{:020}-{}.json", deleted_at, Uuid::new_v4());
        let record = TrashedBoard { name: name.into(), deleted_at, content: A.into() };
        atomic_write(&s.trash_root().unwrap().join(&id), &serde_json::to_string(&record).unwrap()).unwrap();
        id
    }

    #[test] fn trash_keeps_ten_newest_without_touching_boards_or_backups() {
        let (_temp,s) = setup();
        s.save("active.excalidraw", B, None).unwrap();
        let timestamp = now();
        for index in 0..12 { seed_trash(&s, &format!("{index}.excalidraw"), timestamp - 100 + index); }
        let entries = s.list_trash().unwrap();
        assert_eq!(entries.len(),10);
        assert_eq!(entries.first().unwrap().name,"11.excalidraw");
        assert_eq!(entries.last().unwrap().name,"2.excalidraw");
        assert_eq!(s.read("active.excalidraw").unwrap().content,B);
        assert!(fs::read_dir(s.data.join("recovery")).unwrap().count() > 0);
    }

    #[test] fn trash_expires_at_ten_days_and_on_restart() {
        let (_temp,s) = setup();
        let timestamp = now();
        let id = seed_trash(&s,"expired.excalidraw", timestamp);
        let kept = s.clean_trash_at(timestamp + TRASH_TTL_MS - 1).unwrap();
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].id, id);
        assert!(s.trash_path(&id).is_ok());
        assert!(s.clean_trash_at(timestamp + TRASH_TTL_MS).unwrap().is_empty());
        assert!(s.trash_path(&id).is_err());
        seed_trash(&s,"old.excalidraw", timestamp - TRASH_TTL_MS - 1);
        seed_trash(&s,"recent.excalidraw", timestamp);
        let reopened = Storage::new(s.data.clone()).unwrap();
        assert_eq!(reopened.list_trash().unwrap().len(),1);
        assert_eq!(reopened.list_trash().unwrap()[0].name,"recent.excalidraw");
    }

    #[test] fn trash_cleanup_validates_all_records_before_removing_any() {
        let (_temp, s) = setup();
        let timestamp = now();
        let old = seed_trash(&s, "old.excalidraw", timestamp - TRASH_TTL_MS);
        let broken = seed_trash(&s, "broken.excalidraw", timestamp);
        fs::write(s.trash_path(&broken).unwrap(), "{").unwrap();
        assert!(s.list_trash().is_err());
        assert!(s.trash_path(&old).is_ok());
        assert!(s.trash_path(&broken).is_ok());
    }

    #[test] fn trash_restore_never_overwrites_and_removes_only_after_success() {
        let (temp,mut s) = setup();
        let saved = s.save("drawing.excalidraw", A, None).unwrap();
        s.trash(&saved.name,&saved.revision).unwrap();
        let entries = s.list_trash().unwrap();
        assert_eq!(entries.len(),1);
        s.save("drawing.excalidraw", B, None).unwrap();
        let restored = s.restore_trash(&entries[0].id).unwrap();
        assert_ne!(restored.name,"drawing.excalidraw");
        assert_eq!(restored.content,A);
        assert_eq!(s.read("drawing.excalidraw").unwrap().content,B);
        assert!(s.list_trash().unwrap().is_empty());
        let id = seed_trash(&s,"retry.excalidraw",now());
        let valid_root = s.root.clone();
        s.root = Some(temp.path().join("unavailable"));
        assert!(s.restore_trash(&id).is_err());
        assert_eq!(s.list_trash().unwrap().len(),1);
        s.root = valid_root;
        assert_eq!(s.restore_trash(&id).unwrap().name,"retry.excalidraw");
        assert!(s.list_trash().unwrap().is_empty());
    }

    #[test] fn trash_rejects_invalid_ids_and_keeps_unrelated_files() {
        let (_temp,s) = setup();
        for id in ["../settings.json", "bad.json", &"é".repeat(31)] { assert!(s.restore_trash(id).is_err()); }
        atomic_write(&s.trash_root().unwrap().join("unrelated.json"),"keep").unwrap();
        s.clean_trash_at(u64::MAX).unwrap();
        assert_eq!(fs::read_to_string(s.trash_root().unwrap().join("unrelated.json")).unwrap(),"keep");
    }
}
