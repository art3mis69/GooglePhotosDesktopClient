//! Command-line interface for Google Photos Desktop Client.
//!
//! The GUI stays the default when no subcommand is given. CLI commands never
//! open a window and are useful for scripting, automation, and servers.

use lv_core::{AppSettings, LibraryDb};
use lv_google::mobile_client::MobileClient;
use lv_google::{GpItem, GphotosClient, OauthTokenClient};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

pub const APP_NAME: &str = "Google Photos Desktop Client";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub fn usage() -> String {
    format!(
        "{APP_NAME} {VERSION}

USAGE:
    gphotos-desktop [GLOBAL OPTIONS] [COMMAND] [OPTIONS]

If no COMMAND is given, the graphical app opens.

GLOBAL OPTIONS:
    --data-dir <PATH>     Use a custom data folder (settings, library index, caches)
    --portable            Store app data in <exe folder>/data (portable mode)
    -h, --help            Show this help
    -V, --version         Show version

COMMANDS:
    gui                                     Open the graphical app (default)
    list [--local|--cloud|--all] [--videos|--photos] [--limit N] [--json]
                                            List local and/or Google Photos items
    search <QUERY> [--local|--cloud|--all] [--limit N] [--json]
                                            Search names, captions, tags, categories
    albums [--json]                         List Google Photos albums
    download <MEDIA_KEY> [DEST_DIR] [--json]
                                            Download a Google Photos item
    version                                 Print version
    help                                    Show this help

NOTES:
    Portable mode is also enabled automatically when a file named `portable.txt`
    exists next to the executable; data is then stored in `<exe folder>/data`.
"
    )
}

pub fn run(args: &[String]) -> i32 {
    match run_inner(args) {
        Ok(()) => 0,
        Err(e) => {
            lv_log::error("cli", &format!("{e}"));
            eprintln!("error: {}", sanitize_terminal(&format!("{e}")));
            1
        }
    }
}

/// Replace control characters so untrusted media/album names cannot inject
/// ANSI escape sequences into a terminal.
fn sanitize_terminal(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '\n' | '\r' | '\t' => ' ',
            c if c.is_control() => '\u{fffd}',
            c => c,
        })
        .collect()
}

fn run_inner(args: &[String]) -> anyhow::Result<()> {
    let Some(cmd) = args.first().map(String::as_str) else {
        println!("{}", usage());
        return Ok(());
    };
    let rest = &args[1..];
    // Log only the command name — never arguments/query values, which may be
    // private.
    lv_log::info("cli", &format!("command: {cmd}"));
    match cmd {
        "help" | "--help" | "-h" => {
            println!("{}", usage());
            Ok(())
        }
        "version" | "--version" | "-V" => {
            println!("{APP_NAME} {VERSION}");
            Ok(())
        }
        "list" => cmd_list(rest),
        "search" => cmd_search(rest),
        "albums" => cmd_albums(rest),
        "download" => cmd_download(rest),
        other => Err(anyhow::anyhow!(
            "unknown command '{other}'. Run with --help for usage."
        )),
    }
}

#[derive(Default)]
struct CommonOpts {
    json: bool,
    local: bool,
    cloud: bool,
    videos: bool,
    photos: bool,
    limit: Option<usize>,
}

impl CommonOpts {
    fn want_local(&self, _has_cloud_account: bool) -> bool {
        // Default includes local items; only an explicit --cloud excludes them.
        !(self.cloud && !self.local)
    }

    fn want_cloud(&self, has_cloud_account: bool) -> bool {
        if self.local && !self.cloud {
            false
        } else if self.cloud {
            true
        } else {
            has_cloud_account
        }
    }
}

fn parse_common(args: &[String]) -> anyhow::Result<(CommonOpts, Vec<String>)> {
    let mut opts = CommonOpts::default();
    let mut positional = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => opts.json = true,
            "--local" => opts.local = true,
            "--cloud" => opts.cloud = true,
            "--all" => {
                opts.local = true;
                opts.cloud = true;
            }
            "--videos" | "--video" => opts.videos = true,
            "--photos" | "--photo" => opts.photos = true,
            "--limit" => {
                i += 1;
                let v = args
                    .get(i)
                    .ok_or_else(|| anyhow::anyhow!("--limit requires a number"))?;
                opts.limit = Some(
                    v.parse::<usize>()
                        .map_err(|_| anyhow::anyhow!("invalid --limit value: {v}"))?,
                );
            }
            s if s.starts_with("--limit=") => {
                let v = &s["--limit=".len()..];
                opts.limit = Some(
                    v.parse::<usize>()
                        .map_err(|_| anyhow::anyhow!("invalid --limit value: {v}"))?,
                );
            }
            s if s.starts_with('-') => {
                return Err(anyhow::anyhow!("unknown option: {s}"));
            }
            s => positional.push(s.to_string()),
        }
        i += 1;
    }
    Ok((opts, positional))
}

struct Row {
    source: &'static str,
    kind: &'static str,
    name: String,
    width: u32,
    height: u32,
    size_bytes: u64,
    timestamp: i64,
    duration_ms: Option<u64>,
    media_key: Option<String>,
    path: Option<String>,
    caption: Option<String>,
    location: Option<String>,
    tags: Vec<String>,
    category: Option<String>,
}

impl Row {
    fn to_json(&self) -> Value {
        json!({
            "source": self.source,
            "type": self.kind,
            "name": self.name,
            "width": self.width,
            "height": self.height,
            "size_bytes": self.size_bytes,
            "timestamp": self.timestamp,
            "duration_ms": self.duration_ms,
            "media_key": self.media_key,
            "path": self.path,
            "caption": self.caption,
            "location": self.location,
            "tags": self.tags,
            "category": self.category,
        })
    }

    fn matches_kind(&self, opts: &CommonOpts) -> bool {
        if opts.videos && opts.photos {
            return true;
        }
        if opts.videos {
            return self.kind == "video";
        }
        if opts.photos {
            return self.kind == "photo";
        }
        true
    }
}

fn load_clients(settings: &AppSettings) -> Option<Box<dyn GphotosClient>> {
    let account = settings.active_account()?;
    let auth = account.auth_data.trim();
    if let Some(path) = auth.strip_prefix("cookies:") {
        return lv_google::web_client::WebClient::new(&PathBuf::from(path.trim()))
            .ok()
            .map(|c| Box::new(c) as Box<dyn GphotosClient>);
    }
    if auth.starts_with("oauth2_") || auth.starts_with("oauth2/") {
        return OauthTokenClient::new(auth)
            .ok()
            .map(|c| Box::new(c) as Box<dyn GphotosClient>);
    }
    MobileClient::new(auth)
        .ok()
        .map(|c| Box::new(c) as Box<dyn GphotosClient>)
}

fn load_label_maps(data_dir: &Path) -> (HashMap<String, Vec<String>>, HashMap<String, String>) {
    let db_path = AppSettings::db_path(data_dir);
    if !db_path.is_file() {
        return (HashMap::new(), HashMap::new());
    }
    match LibraryDb::open(&db_path) {
        Ok(db) => (
            db.all_item_tags().unwrap_or_default(),
            db.all_item_categories().unwrap_or_default(),
        ),
        Err(_) => (HashMap::new(), HashMap::new()),
    }
}

fn load_rows(
    settings: &AppSettings,
    opts: &CommonOpts,
    client: &mut Option<Box<dyn GphotosClient>>,
) -> anyhow::Result<Vec<Row>> {
    let data_dir = AppSettings::default_data_dir();
    let (tags_map, categories) = load_label_maps(&data_dir);
    let has_account = settings.active_account().is_some();
    let mut rows = Vec::new();

    if opts.want_local(has_account) {
        let db_path = AppSettings::db_path(&data_dir);
        let items = if db_path.is_file() {
            LibraryDb::open(&db_path)
                .and_then(|db| db.list_all())
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        for m in items {
            let key = format!("local:{}", lv_core::path_to_db(&m.path));
            let tags = tags_map.get(&key).cloned().unwrap_or_default();
            let category = categories.get(&key).cloned();
            rows.push(Row {
                source: "local",
                kind: if m.kind == lv_core::MediaKind::Video {
                    "video"
                } else {
                    "photo"
                },
                name: m.file_name(),
                width: m.width.unwrap_or(0),
                height: m.height.unwrap_or(0),
                size_bytes: m.size,
                timestamp: m.display_date,
                duration_ms: None,
                media_key: None,
                path: Some(m.path.display().to_string()),
                caption: None,
                location: None,
                tags,
                category,
            });
        }
    }

    if opts.want_cloud(has_account) {
        let Some(account) = settings.active_account() else {
            anyhow::bail!("no Google Photos account configured (Settings → Accounts)");
        };
        if client.is_none() {
            *client = Some(
                load_clients(settings)
                    .ok_or_else(|| anyhow::anyhow!("could not initialize Google Photos client"))?,
            );
        }
        let c = client.as_mut().unwrap();
        let items = c.list_all()?;
        let email = account.email.to_ascii_lowercase();
        let mut seen = HashSet::new();
        for g in items {
            if !g.is_canonical {
                continue;
            }
            let key = format!("cloud:{email}:{}", g.effective_dedup_key());
            if !seen.insert(key.clone()) {
                continue;
            }
            let tags = tags_map.get(&key).cloned().unwrap_or_default();
            let category = categories.get(&key).cloned();
            rows.push(cloud_row(g, tags, category));
        }
    }

    rows.retain(|r| r.matches_kind(opts));
    Ok(rows)
}

fn cloud_row(g: GpItem, tags: Vec<String>, category: Option<String>) -> Row {
    Row {
        source: "cloud",
        kind: if g.is_video { "video" } else { "photo" },
        name: g.display_name(),
        width: g.width,
        height: g.height,
        size_bytes: g.size_bytes,
        timestamp: g.timestamp,
        duration_ms: g.video_duration_ms,
        media_key: Some(g.media_key.clone()),
        path: None,
        caption: g.caption.clone(),
        location: g.location_name.clone(),
        tags,
        category,
    }
}

fn print_rows(rows: &[Row], json: bool) {
    if json {
        let value = json!({
            "count": rows.len(),
            "items": rows.iter().map(Row::to_json).collect::<Vec<_>>(),
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&value).unwrap_or_default()
        );
        return;
    }
    for r in rows {
        let res = if r.width > 0 && r.height > 0 {
            format!("{}x{}", r.width, r.height)
        } else {
            "-".to_string()
        };
        let date = chrono::DateTime::from_timestamp(r.timestamp, 0)
            .map(|d| d.format("%Y-%m-%d %H:%M").to_string())
            .unwrap_or_else(|| r.timestamp.to_string());
        let id = r
            .media_key
            .clone()
            .or_else(|| r.path.clone())
            .unwrap_or_default();
        println!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}",
            sanitize_terminal(r.source),
            sanitize_terminal(r.kind),
            res,
            format_bytes(r.size_bytes),
            date,
            sanitize_terminal(r.name.as_str()),
            sanitize_terminal(id.as_str())
        );
    }
}

fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0usize;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{} {}", bytes, UNITS[0])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn cmd_list(args: &[String]) -> anyhow::Result<()> {
    let (opts, _pos) = parse_common(args)?;
    let data_dir = AppSettings::default_data_dir();
    let settings = AppSettings::load(&data_dir);
    let mut client = None;
    let mut rows = load_rows(&settings, &opts, &mut client)?;
    if let Some(limit) = opts.limit {
        rows.truncate(limit);
    }
    print_rows(&rows, opts.json);
    Ok(())
}

fn cmd_search(args: &[String]) -> anyhow::Result<()> {
    let (opts, pos) = parse_common(args)?;
    let query = pos.first().cloned().ok_or_else(|| {
        anyhow::anyhow!("usage: search <QUERY> [--local|--cloud|--all] [--limit N] [--json]")
    })?;
    let q = query.to_lowercase();
    let data_dir = AppSettings::default_data_dir();
    let settings = AppSettings::load(&data_dir);
    let mut client = None;
    let mut rows = load_rows(&settings, &opts, &mut client)?;
    rows.retain(|r| {
        r.name.to_lowercase().contains(&q)
            || r.caption
                .as_deref()
                .is_some_and(|c| c.to_lowercase().contains(&q))
            || r.location
                .as_deref()
                .is_some_and(|c| c.to_lowercase().contains(&q))
            || r.tags.iter().any(|t| t.to_lowercase().contains(&q))
            || r.category
                .as_deref()
                .is_some_and(|c| c.to_lowercase().contains(&q))
    });
    if let Some(limit) = opts.limit {
        rows.truncate(limit);
    }
    print_rows(&rows, opts.json);
    Ok(())
}

fn cmd_albums(args: &[String]) -> anyhow::Result<()> {
    let (opts, _) = parse_common(args)?;
    let data_dir = AppSettings::default_data_dir();
    let settings = AppSettings::load(&data_dir);
    let mut client = load_clients(&settings).ok_or_else(|| {
        anyhow::anyhow!("no Google Photos account configured (Settings → Accounts)")
    })?;
    let albums = client.list_albums()?;
    if opts.json {
        let value = json!({
            "count": albums.len(),
            "albums": albums.iter().map(|a| json!({
                "title": a.title,
                "item_count": a.item_count,
                "media_key": a.media_key,
                "timestamp": a.timestamp,
                "is_shared": a.is_shared,
            })).collect::<Vec<_>>(),
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&value).unwrap_or_default()
        );
    } else {
        for a in &albums {
            println!(
                "{}\t{}\t{}",
                a.item_count,
                sanitize_terminal(a.title.as_str()),
                sanitize_terminal(a.media_key.as_str())
            );
        }
    }
    Ok(())
}

fn sanitize_filename(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.').to_string();
    let mut result = if trimmed.is_empty() {
        "download".to_string()
    } else {
        trimmed
    };
    let stem = result
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit()
            && stem.as_bytes()[3] != b'0');
    if reserved {
        result.insert(0, '_');
    }
    result
}

fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let candidate = dir.join(name);
    if !candidate.exists() {
        return candidate;
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) => (s.to_string(), format!(".{e}")),
        None => (name.to_string(), String::new()),
    };
    for i in 1..10000 {
        let candidate = dir.join(format!("{stem} ({i}){ext}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    dir.join(name)
}

fn cmd_download(args: &[String]) -> anyhow::Result<()> {
    let (opts, pos) = parse_common(args)?;
    let media_key = pos
        .first()
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("usage: download <MEDIA_KEY> [DEST_DIR] [--json]"))?;
    let data_dir = AppSettings::default_data_dir();
    let settings = AppSettings::load(&data_dir);
    let mut client = load_clients(&settings).ok_or_else(|| {
        anyhow::anyhow!("no Google Photos account configured (Settings → Accounts)")
    })?;
    let items = client.list_all()?;
    let item = items
        .into_iter()
        .find(|i| i.media_key == media_key)
        .ok_or_else(|| anyhow::anyhow!("no Google Photos item with media_key {media_key}"))?;
    let dest_dir = pos
        .get(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| settings.resolved_downloads_dir());
    std::fs::create_dir_all(&dest_dir)?;
    let mut name = sanitize_filename(&item.display_name());
    if !name.contains('.')
        && let Some(ext) = item.extension()
    {
        let ext: String = ext
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .take(8)
            .collect();
        if !ext.is_empty() {
            name.push('.');
            name.push_str(&ext);
        }
    }
    let dest = unique_path(&dest_dir, &name);
    let download_result = if item.thumb_needs_auth() {
        client.download_item_to_file(&item, &dest)
    } else {
        let url = client
            .get_item_download_url(&item.media_key)
            .unwrap_or_else(|_| {
                if item.is_video {
                    item.download_video_url()
                } else {
                    item.download_image_url()
                }
            });
        crate::app::download_url_to_file(&url, &dest)
    };
    if let Err(e) = download_result {
        let _ = std::fs::remove_file(&dest);
        return Err(e);
    }
    if opts.json {
        println!(
            "{}",
            json!({"downloaded": dest.display().to_string(), "media_key": media_key, "name": item.display_name()})
        );
    } else {
        println!(
            "Downloaded to {}",
            sanitize_terminal(dest.display().to_string().as_str())
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_output_strips_control_characters() {
        let cleaned = sanitize_terminal("bad\u{1b}[31mname\nnext");
        assert!(!cleaned.contains('\u{1b}'));
        assert!(!cleaned.contains('\n'));
        assert!(cleaned.contains("bad"));
    }
}
