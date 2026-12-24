use crate::media::{MediaItem, MediaKind, ScannedFile};
use crate::path_codec::{db_to_path, path_to_db};
use anyhow::{Context, Result};
use rusqlite::{Connection, params};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ScanStats {
    pub added: usize,
    pub updated: usize,
    pub unchanged: usize,
    pub removed: usize,
}

pub struct LibraryDb {
    conn: Connection,
}

impl LibraryDb {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("failed to create db directory {}", parent.display()))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
            }
        }
        let conn = Connection::open(path)
            .with_context(|| format!("failed to open SQLite database {}", path.display()))?;
        conn.busy_timeout(std::time::Duration::from_secs(5))
            .context("failed to set SQLite busy timeout")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        }
        let db = Self { conn };
        db.init()?;
        Ok(db)
    }

    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        let db = Self { conn };
        db.init()?;
        Ok(db)
    }

    fn init(&self) -> Result<()> {
        self.conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA foreign_keys = ON;
             CREATE TABLE IF NOT EXISTS media (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 path TEXT NOT NULL UNIQUE,
                 folder_root TEXT NOT NULL,
                 kind TEXT NOT NULL,
                 size INTEGER NOT NULL,
                 mtime INTEGER NOT NULL,
                 display_date INTEGER NOT NULL,
                 exif_date INTEGER,
                 width INTEGER,
                 height INTEGER,
                 metadata_checked INTEGER NOT NULL DEFAULT 0
             );
             CREATE INDEX IF NOT EXISTS idx_media_display_date ON media (display_date DESC);
             CREATE INDEX IF NOT EXISTS idx_media_folder_root ON media (folder_root);
             CREATE TABLE IF NOT EXISTS item_tags (
                 item_key TEXT NOT NULL,
                 tag TEXT NOT NULL,
                 PRIMARY KEY (item_key, tag)
             );
             CREATE TABLE IF NOT EXISTS item_categories (
                 item_key TEXT PRIMARY KEY,
                 category TEXT NOT NULL
             );",
        )?;
        let has_mtime_ns = {
            let mut stmt = self.conn.prepare("PRAGMA table_info(media)")?;
            let names = stmt.query_map([], |row| row.get::<_, String>(1))?;
            let mut found = false;
            for name in names {
                if name? == "mtime_ns" {
                    found = true;
                    break;
                }
            }
            found
        };
        if !has_mtime_ns {
            self.conn.execute_batch(
                "ALTER TABLE media ADD COLUMN mtime_ns INTEGER NOT NULL DEFAULT 0;",
            )?;
        }
        Ok(())
    }

    /// All user-defined tags grouped by item key. Item keys for local media are
    /// `local:<path>` and for cloud items `cloud:<account>:<dedup key>`.
    pub fn all_item_tags(&self) -> Result<HashMap<String, Vec<String>>> {
        let mut stmt = self
            .conn
            .prepare("SELECT item_key, tag FROM item_tags ORDER BY item_key, tag COLLATE NOCASE")?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut out: HashMap<String, Vec<String>> = HashMap::new();
        for row in rows {
            let (key, tag) = row?;
            out.entry(key).or_default().push(tag);
        }
        Ok(out)
    }

    /// All user-defined categories by item key.
    pub fn all_item_categories(&self) -> Result<HashMap<String, String>> {
        let mut stmt = self
            .conn
            .prepare("SELECT item_key, category FROM item_categories")?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut out = HashMap::new();
        for row in rows {
            let (key, category) = row?;
            out.insert(key, category);
        }
        Ok(out)
    }

    /// Replace the complete tag list of an item.
    pub fn set_item_tags(&mut self, item_key: &str, tags: &[String]) -> Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "DELETE FROM item_tags WHERE item_key = ?1",
            params![item_key],
        )?;
        {
            let mut stmt =
                tx.prepare("INSERT OR IGNORE INTO item_tags (item_key, tag) VALUES (?1, ?2)")?;
            for tag in tags {
                let tag = tag.trim();
                if !tag.is_empty() {
                    stmt.execute(params![item_key, tag])?;
                }
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Set (or clear, with `None`) the category of an item.
    pub fn set_item_category(&mut self, item_key: &str, category: Option<&str>) -> Result<()> {
        match category.map(str::trim).filter(|c| !c.is_empty()) {
            Some(cat) => {
                self.conn.execute(
                    "INSERT INTO item_categories (item_key, category) VALUES (?1, ?2)
                     ON CONFLICT(item_key) DO UPDATE SET category = excluded.category",
                    params![item_key, cat],
                )?;
            }
            None => {
                self.conn.execute(
                    "DELETE FROM item_categories WHERE item_key = ?1",
                    params![item_key],
                )?;
            }
        }
        Ok(())
    }

    /// Reconciles scanned files for a single folder root against the index.
    /// Only inserts new rows, updates rows whose size or mtime changed, and removes missing files.
    pub fn sync_folder(
        &mut self,
        folder_root: &Path,
        scanned: &[ScannedFile],
    ) -> Result<ScanStats> {
        let root_str = path_to_db(folder_root);
        let tx = self.conn.transaction()?;

        let mut existing: HashMap<String, (u64, i64, i64)> = HashMap::new();
        {
            let mut stmt =
                tx.prepare("SELECT path, size, mtime, mtime_ns FROM media WHERE folder_root = ?1")?;
            let rows = stmt.query_map(params![root_str], |row| {
                let p: String = row.get(0)?;
                let s: i64 = row.get(1)?;
                let m: i64 = row.get(2)?;
                let ns: i64 = row.get(3)?;
                Ok((p, (s as u64, m, ns)))
            })?;
            for row in rows {
                let (p, sm) = row?;
                existing.insert(p, sm);
            }
        }

        let mut seen = HashSet::with_capacity(scanned.len());
        let mut stats = ScanStats::default();

        {
            let mut insert_stmt = tx.prepare(
                "INSERT INTO media (path, folder_root, kind, size, mtime, mtime_ns, display_date, metadata_checked)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?5, 0)
                 ON CONFLICT(path) DO UPDATE SET
                     folder_root = excluded.folder_root,
                     kind = excluded.kind,
                     size = excluded.size,
                     mtime = excluded.mtime,
                     mtime_ns = excluded.mtime_ns,
                     exif_date = NULL,
                     width = NULL,
                     height = NULL,
                     display_date = excluded.mtime,
                     metadata_checked = 0",
            )?;

            for file in scanned {
                let path_str = path_to_db(&file.path);
                seen.insert(path_str.clone());

                match existing.get(&path_str) {
                    Some(&(old_size, old_mtime, old_mtime_ns))
                        if old_size == file.size
                            && old_mtime == file.mtime
                            && old_mtime_ns == file.mtime_ns =>
                    {
                        stats.unchanged += 1;
                    }
                    Some(_) => {
                        insert_stmt.execute(params![
                            path_str,
                            root_str,
                            file.kind.as_str(),
                            file.size as i64,
                            file.mtime,
                            file.mtime_ns
                        ])?;
                        stats.updated += 1;
                    }
                    None => {
                        insert_stmt.execute(params![
                            path_str,
                            root_str,
                            file.kind.as_str(),
                            file.size as i64,
                            file.mtime,
                            file.mtime_ns
                        ])?;
                        stats.added += 1;
                    }
                }
            }
        }

        {
            let mut delete_stmt = tx.prepare("DELETE FROM media WHERE path = ?1")?;
            let mut delete_tags = tx.prepare("DELETE FROM item_tags WHERE item_key = ?1")?;
            let mut delete_cat = tx.prepare("DELETE FROM item_categories WHERE item_key = ?1")?;
            for old_path in existing.keys() {
                if !seen.contains(old_path) {
                    let key = format!("local:{old_path}");
                    let _ = delete_tags.execute(params![key]);
                    let _ = delete_cat.execute(params![key]);
                    delete_stmt.execute(params![old_path])?;
                    stats.removed += 1;
                }
            }
        }

        tx.commit()?;
        Ok(stats)
    }

    pub fn remove_folder(&mut self, folder_root: &Path) -> Result<usize> {
        let root_str = path_to_db(folder_root);
        let tx = self.conn.transaction()?;
        tx.execute(
            "DELETE FROM item_tags WHERE item_key IN
             (SELECT 'local:' || path FROM media WHERE folder_root = ?1)",
            params![root_str],
        )?;
        tx.execute(
            "DELETE FROM item_categories WHERE item_key IN
             (SELECT 'local:' || path FROM media WHERE folder_root = ?1)",
            params![root_str],
        )?;
        let count = tx.execute(
            "DELETE FROM media WHERE folder_root = ?1",
            params![root_str],
        )?;
        tx.commit()?;
        Ok(count)
    }

    pub fn list_all(&self) -> Result<Vec<MediaItem>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, path, folder_root, kind, size, mtime, display_date, exif_date, width, height, metadata_checked
             FROM media
             ORDER BY display_date DESC, path ASC",
        )?;
        let rows = stmt.query_map([], row_to_media_item)?;
        let mut items = Vec::new();
        for row in rows {
            items.push(row?);
        }
        Ok(items)
    }

    pub fn list_unchecked_metadata(&self, limit: usize) -> Result<Vec<(i64, PathBuf)>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, path FROM media WHERE metadata_checked = 0 AND kind = 'image' LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], |row| {
            let id: i64 = row.get(0)?;
            let path: String = row.get(1)?;
            Ok((id, db_to_path(&path)))
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn update_metadata(
        &self,
        id: i64,
        exif_date: Option<i64>,
        width: Option<u32>,
        height: Option<u32>,
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE media
             SET exif_date = ?1,
                 display_date = COALESCE(?1, mtime),
                 width = ?2,
                 height = ?3,
                 metadata_checked = 1
             WHERE id = ?4",
            params![
                exif_date,
                width.map(|v| v as i64),
                height.map(|v| v as i64),
                id
            ],
        )?;
        Ok(())
    }

    pub fn count(&self) -> Result<usize> {
        let c: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM media", [], |r| r.get(0))?;
        Ok(c as usize)
    }
}

fn row_to_media_item(row: &rusqlite::Row<'_>) -> rusqlite::Result<MediaItem> {
    let path: String = row.get(1)?;
    let folder_root: String = row.get(2)?;
    let kind_str: String = row.get(3)?;
    let size: i64 = row.get(4)?;
    let width: Option<i64> = row.get(8)?;
    let height: Option<i64> = row.get(9)?;
    let checked: i64 = row.get(10)?;
    Ok(MediaItem {
        id: row.get(0)?,
        path: db_to_path(&path),
        folder_root: db_to_path(&folder_root),
        kind: MediaKind::from_db(&kind_str),
        size: size.max(0) as u64,
        mtime: row.get(5)?,
        display_date: row.get(6)?,
        exif_date: row.get(7)?,
        width: width.map(|v| v.max(0) as u32),
        height: height.map(|v| v.max(0) as u32),
        metadata_checked: checked != 0,
    })
}
