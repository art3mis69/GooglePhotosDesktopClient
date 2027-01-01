use crate::theme::{ThemeFamily, ThemeMode, canvas_bg, paint, pal, palette_for};
use crate::video_client::{VideoMessage, VideoSession};
use gpui::prelude::FluentBuilder;
use gpui::{
    AnyElement, AppContext, Context, FocusHandle, Focusable, FontWeight, ImageSource,
    InteractiveElement, IntoElement, KeyDownEvent, MouseButton, ObjectFit, ParentElement, Render,
    RenderImage, ScrollHandle, SharedString, StatefulInteractiveElement, Styled, StyledImage,
    Window, WindowAppearance, div, img, point, px, relative, rgba, svg,
};
use image::{Frame, RgbaImage};
use lv_core::{
    AppSettings, LibraryDb, MediaItem, MediaKind, WallLayout, compute_wall_layout,
    read_exif_date_and_dims,
};
use lv_google::stream_proxy::{DashVideoVariant, StreamProxy, dash_video_variants};
use lv_google::{GpAlbum, GpItem, GphotosClient, GrowingFileServer};
use lv_platform::ipc::{MAX_FRAME_HEIGHT, MAX_FRAME_WIDTH, VideoCommand};
use lv_platform::{
    extract_thumbnail, open_in_default_app, pick_folder, pick_subtitle_file, process_alive,
    reveal_in_explorer,
};
use notify::{RecursiveMode, Watcher};
use smallvec::smallvec;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Shared handle to a connected Google Photos client, used by background
/// thumbnail/download/action tasks.
type GpClientHandle = Arc<Mutex<Box<dyn GphotosClient>>>;

const SIDEBAR_WIDTH: f32 = 204.0;
const TOPBAR_HEIGHT: f32 = 52.0;
const TOOLBAR_HEIGHT: f32 = 44.0;
const STATUSBAR_HEIGHT: f32 = 26.0;
const PLAYER_ROW_PAD: f32 = 8.0;
const PLAYER_GAP: f32 = 4.0;
const PLAYER_SEEK_H: f32 = 30.0;
const PLAYER_TRANSPORT_H: f32 = 40.0;
const PLAYER_STATUS_H: f32 = 24.0;
const PLAYER_BTN_W: f32 = 30.0;
const PLAYER_BTN_H: f32 = 28.0;
const PLAYER_QUALITY_W: f32 = 78.0;
const PLAYER_CC_W: f32 = 34.0;
const PLAYER_MUTE_W: f32 = 30.0;
const PLAYER_SLIDER_W: f32 = 84.0;
const PLAYER_PCT_W: f32 = 44.0;
const PLAYER_FS_W: f32 = 30.0;
const PLAYER_VLC_W: f32 = 38.0;

/// Horizontal bounds `(start_x, width)` of the full-width MPC-HC-style seek
/// strip in window coordinates. The strip spans the whole window, so mouse
/// x coordinates map directly onto playback time.
fn seek_track_bounds(window_w: f32) -> (f32, f32) {
    (0.0, window_w.max(1.0))
}

/// Human-readable messages that are progress/status text stored in
/// `ViewerState::video_error`, not actual playback failures.
fn video_status_is_loading(msg: &str) -> bool {
    const PREFIXES: [&str; 6] = [
        "Preparing",
        "Downloading",
        "Streaming",
        "Starting",
        "Switching",
        "Loading",
    ];
    PREFIXES.iter().any(|prefix| msg.starts_with(prefix))
}

fn player_volume_slider_bounds(window_w: f32) -> (f32, f32) {
    let right_total = PLAYER_QUALITY_W
        + PLAYER_CC_W
        + PLAYER_MUTE_W
        + PLAYER_SLIDER_W
        + PLAYER_PCT_W
        + PLAYER_FS_W
        + PLAYER_VLC_W
        + 6.0 * PLAYER_GAP;
    let right_start = window_w - PLAYER_ROW_PAD - right_total;
    let slider_start = right_start
        + PLAYER_QUALITY_W
        + PLAYER_GAP
        + PLAYER_CC_W
        + PLAYER_GAP
        + PLAYER_MUTE_W
        + PLAYER_GAP;
    (slider_start, PLAYER_SLIDER_W)
}

const ICON_PLAY: &[u8] = include_bytes!("../assets/icons/play.svg");
const ICON_PAUSE: &[u8] = include_bytes!("../assets/icons/pause.svg");
const ICON_STOP: &[u8] = include_bytes!("../assets/icons/stop.svg");
const ICON_PREV: &[u8] = include_bytes!("../assets/icons/prev.svg");
const ICON_NEXT: &[u8] = include_bytes!("../assets/icons/next.svg");
const ICON_REW: &[u8] = include_bytes!("../assets/icons/rew.svg");
const ICON_FF: &[u8] = include_bytes!("../assets/icons/ff.svg");
const ICON_VOLUME: &[u8] = include_bytes!("../assets/icons/volume.svg");
const ICON_MUTE: &[u8] = include_bytes!("../assets/icons/mute.svg");
const ICON_FULLSCREEN: &[u8] = include_bytes!("../assets/icons/fullscreen.svg");
const ICON_WINDOWED: &[u8] = include_bytes!("../assets/icons/windowed.svg");

/// Compact square icon button used by the MPC-HC-style transport row.
fn player_icon_button(
    id: &'static str,
    icon: &'static [u8],
    enabled: bool,
    active: bool,
    cx: &mut Context<LocalViewApp>,
    on_click: impl Fn(&mut LocalViewApp, &gpui::ClickEvent, &mut Window, &mut Context<LocalViewApp>)
    + 'static,
) -> AnyElement {
    let color = if active {
        0xffffff
    } else if enabled {
        0xdddddd
    } else {
        0x6f6f6f
    };
    div()
        .id(id)
        .w(px(PLAYER_BTN_W))
        .h(px(PLAYER_BTN_H))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded_sm()
        .when(active, |el| el.bg(rgba(0xffffff1f)))
        .when(enabled, |el| {
            el.hover(|s| s.bg(rgba(0xffffff1f))).cursor_pointer()
        })
        .child(
            svg()
                .data(icon)
                .w(px(16.0))
                .h(px(16.0))
                .text_color(paint(color)),
        )
        .on_click(cx.listener(on_click))
        .into_any_element()
}

/// Short container label for the MPC-HC-style status bar (e.g. "MP4", "MKV").
fn video_container_label(file_name: &str) -> String {
    let ext = file_name
        .rsplit_once('.')
        .map(|(_, ext)| ext)
        .unwrap_or("")
        .trim()
        .to_ascii_uppercase();
    match ext.as_str() {
        "" => "Video".to_string(),
        "MP4" | "M4V" => "MP4".to_string(),
        "MKV" => "MKV".to_string(),
        "WEBM" => "WebM".to_string(),
        "MOV" => "MOV".to_string(),
        "AVI" => "AVI".to_string(),
        "TS" | "M2TS" | "MTS" => "MPEG-TS".to_string(),
        other => other.to_string(),
    }
}
const TARGET_ROW_HEIGHT: f32 = 196.0;
const TILE_GAP: f32 = 8.0;
const MAX_INFLIGHT_THUMBS: usize = 12;
const MAX_CACHED_THUMBS: usize = 400;
const EMBEDDED_SETUP_URL: &str = "https://accounts.google.com/EmbeddedSetup";

/// Suggested categories for the category picker. Users can also type a custom
/// one. Google Photos has no writable tags/categories API, so these are stored
/// in the app's own SQLite database (`item_tags` / `item_categories` tables).
const CATEGORY_PRESETS: &[&str] = &[
    "Family",
    "Friends",
    "Work",
    "Travel",
    "Nature",
    "Events",
    "Food",
    "Documents",
    "Other",
];

// Uniform "Tiles" view metrics.
const TILES_W: f32 = 180.0;
const TILES_H: f32 = 128.0;
const TILES_TEXT_H: f32 = 46.0;
const TILES_GAP: f32 = 12.0;
// Row-based view heights.
const LIST_ROW_H: f32 = 34.0;
const DETAILS_ROW_H: f32 = 38.0;
const CONTENT_ROW_H: f32 = 78.0;
const CONTENT_GAP: f32 = 8.0;

// ---------------------------------------------------------------------------
// WallItem — unified view of local and cloud media
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub enum WallItem {
    Local(MediaItem),
    Cloud { account: String, item: GpItem },
}

impl WallItem {
    /// Stable i64 ID for use as a tile key.
    pub fn id(&self) -> i64 {
        match self {
            WallItem::Local(m) => m.id,
            WallItem::Cloud { item, .. } => item.stable_id(),
        }
    }

    pub fn display_date(&self) -> i64 {
        match self {
            WallItem::Local(m) => m.display_date,
            WallItem::Cloud { item, .. } => item.timestamp,
        }
    }

    pub fn is_video(&self) -> bool {
        match self {
            WallItem::Local(m) => m.kind == MediaKind::Video,
            WallItem::Cloud { item, .. } => item.is_video,
        }
    }

    pub fn as_local(&self) -> Option<&MediaItem> {
        match self {
            WallItem::Local(m) => Some(m),
            _ => None,
        }
    }

    pub fn as_cloud(&self) -> Option<&GpItem> {
        match self {
            WallItem::Cloud { item, .. } => Some(item),
            _ => None,
        }
    }

    pub fn cloud_account(&self) -> Option<&str> {
        match self {
            WallItem::Cloud { account, .. } => Some(account.as_str()),
            _ => None,
        }
    }

    pub fn name(&self) -> String {
        match self {
            WallItem::Local(m) => m.file_name(),
            WallItem::Cloud { item, .. } => item.display_name(),
        }
    }

    pub fn size_bytes(&self) -> u64 {
        match self {
            WallItem::Local(m) => m.size,
            WallItem::Cloud { item, .. } => item.size_bytes,
        }
    }

    pub fn duration_ms(&self) -> u64 {
        match self {
            WallItem::Local(_) => 0,
            WallItem::Cloud { item, .. } => item.video_duration_ms.unwrap_or(0),
        }
    }

    /// `(width, height)` in pixels, using 0 for unknown dimensions.
    pub fn width_height(&self) -> (u32, u32) {
        match self {
            WallItem::Local(m) => (m.width.unwrap_or(0), m.height.unwrap_or(0)),
            WallItem::Cloud { item, .. } => (item.width, item.height),
        }
    }

    /// Pixel count used for resolution sorting (0 when unknown).
    pub fn resolution_pixels(&self) -> u64 {
        let (w, h) = self.width_height();
        if w == 0 || h == 0 {
            0
        } else {
            w as u64 * h as u64
        }
    }

    pub fn is_favorite(&self) -> bool {
        match self {
            WallItem::Cloud { item, .. } => item.is_favorite,
            _ => false,
        }
    }

    pub fn is_archived(&self) -> bool {
        match self {
            WallItem::Cloud { item, .. } => item.is_archived,
            _ => false,
        }
    }

    pub fn is_shared_with_me(&self) -> bool {
        match self {
            WallItem::Cloud { item, .. } => {
                item.origin.eq_ignore_ascii_case("shared")
                    || item.origin.eq_ignore_ascii_case("partner")
            }
            _ => false,
        }
    }

    pub fn location_name(&self) -> Option<&str> {
        match self {
            WallItem::Cloud { item, .. } => item.location_name.as_deref().filter(|s| !s.is_empty()),
            _ => None,
        }
    }

    pub fn caption(&self) -> Option<&str> {
        match self {
            WallItem::Cloud { item, .. } => item.caption.as_deref().filter(|s| !s.is_empty()),
            _ => None,
        }
    }

    /// Case-insensitive match against name, caption and place name. `q` must
    /// already be lower-case.
    pub fn matches_query(&self, q: &str) -> bool {
        if self.name().to_lowercase().contains(q) {
            return true;
        }
        if let Some(c) = self.caption()
            && c.to_lowercase().contains(q)
        {
            return true;
        }
        if let Some(l) = self.location_name()
            && l.to_lowercase().contains(q)
        {
            return true;
        }
        false
    }
}

// ---- Tags & categories (app-local metadata) ---------------------------------

/// Storage key for a local item (in the app's SQLite `item_tags` /
/// `item_categories` tables).
fn local_item_key(path: &Path) -> String {
    format!("local:{}", lv_core::path_to_db(path))
}

fn account_display_name(email: &str) -> &str {
    if lv_core::is_encrypted_credential(email) {
        "Account needs re-authentication"
    } else {
        email
    }
}

/// Storage key for a cloud item. Uses the account and the content-based dedup
/// key so library and album copies of the same file share their tags/category.
fn cloud_item_key(account: &str, dedup_key: &str) -> String {
    format!("cloud:{}:{}", account.to_ascii_lowercase(), dedup_key)
}

fn wall_item_key(w: &WallItem) -> String {
    match w {
        WallItem::Local(m) => local_item_key(&m.path),
        WallItem::Cloud { account, item } => cloud_item_key(account, item.effective_dedup_key()),
    }
}

/// Parse a comma/semicolon separated tag input into a clean, case-insensitively
/// deduplicated list (leading `#` removed, 32 chars max per tag, 30 tags max).
fn parse_tags_input(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for part in text.split([',', ';', '\n']) {
        let tag: String = part
            .trim()
            .trim_start_matches('#')
            .trim()
            .chars()
            .take(32)
            .collect();
        if tag.is_empty() {
            continue;
        }
        if !out.iter().any(|t| t.eq_ignore_ascii_case(&tag)) {
            out.push(tag);
        }
        if out.len() >= 30 {
            break;
        }
    }
    out
}

fn normalize_category(text: &str) -> Option<String> {
    let cat: String = text.trim().chars().take(32).collect();
    if cat.is_empty() { None } else { Some(cat) }
}

/// Generic words / file noise ignored when picking recurring filename words as
/// automatic tags (so auto tags favour names, studios and series tokens).
const AUTO_TAG_STOPWORDS: &[&str] = &[
    "the",
    "and",
    "for",
    "with",
    "from",
    "her",
    "his",
    "she",
    "him",
    "you",
    "your",
    "our",
    "their",
    "they",
    "this",
    "that",
    "these",
    "those",
    "are",
    "was",
    "were",
    "has",
    "have",
    "had",
    "not",
    "but",
    "out",
    "off",
    "into",
    "onto",
    "over",
    "under",
    "about",
    "after",
    "before",
    "when",
    "while",
    "who",
    "what",
    "where",
    "why",
    "how",
    "all",
    "any",
    "can",
    "will",
    "just",
    "get",
    "got",
    "gets",
    "getting",
    "one",
    "two",
    "new",
    "old",
    "best",
    "hard",
    "soft",
    "big",
    "small",
    "little",
    "hot",
    "more",
    "most",
    "very",
    "too",
    "also",
    "then",
    "than",
    "them",
    "its",
    "is",
    "be",
    "been",
    "being",
    "do",
    "does",
    "did",
    "done",
    "go",
    "goes",
    "going",
    "went",
    "come",
    "comes",
    "coming",
    "came",
    "take",
    "takes",
    "taking",
    "took",
    "make",
    "makes",
    "making",
    "made",
    "give",
    "gives",
    "giving",
    "gave",
    "let",
    "lets",
    "look",
    "looks",
    "looking",
    "see",
    "sees",
    "seeing",
    "saw",
    "know",
    "knows",
    "knowing",
    "knew",
    "want",
    "wants",
    "wanting",
    "wanted",
    "need",
    "needs",
    "needing",
    "needed",
    "like",
    "likes",
    "liking",
    "liked",
    "time",
    "times",
    "day",
    "days",
    "way",
    "ways",
    "thing",
    "things",
    "man",
    "men",
    "woman",
    "women",
    "girl",
    "girls",
    "guy",
    "guys",
    "boy",
    "boys",
    "friend",
    "friends",
    "wife",
    "husband",
    "mom",
    "dad",
    "mommy",
    "daddy",
    "step",
    "stepmom",
    "stepsis",
    "stepsister",
    "stepbrother",
    "stepdad",
    "sister",
    "brother",
    "milf",
    "teen",
    "teens",
    "babes",
    "babe",
    "blonde",
    "brunette",
    "latina",
    "asian",
    "ebony",
    "black",
    "white",
    "red",
    "pink",
    "beautiful",
    "pretty",
    "cute",
    "perfect",
    "young",
    "petite",
    "busty",
    "huge",
    "tiny",
    "tight",
    "wet",
    "naked",
    "nude",
    "porn",
    "sex",
    "sexy",
    "fuck",
    "fucks",
    "fucked",
    "fucking",
    "cock",
    "cocks",
    "dick",
    "dicks",
    "pussy",
    "ass",
    "tits",
    "boobs",
    "cum",
    "creampie",
    "threesome",
    "hardcore",
    "amateur",
    "homemade",
    "scene",
    "clip",
    "clips",
    "movie",
    "movies",
    "film",
    "films",
    "video",
    "videos",
    "official",
    "watch",
    "full",
    "part",
    "episode",
    "series",
    "collection",
    "compilation",
    "site",
    "com",
    "net",
    "org",
    "www",
    "http",
    "https",
    "mkv",
    "mp4",
    "m4v",
    "avi",
    "mov",
    "wmv",
    "webm",
    "ts",
    "m2ts",
    "jpg",
    "jpeg",
    "png",
    "gif",
    "bmp",
    "heic",
    "hd",
    "fhd",
    "uhd",
    "sd",
    "4k",
    "8k",
    "2k",
    "1080p",
    "720p",
    "480p",
    "360p",
    "2160p",
    "1440p",
    "s169bbs",
    "s169",
    "169bbs",
    "xxx",
    "m3u8",
    "sis",
    "love",
    "face",
    "bed",
    "nails",
    "first",
    "blue",
    "max",
    "girlfriend",
    "boyfriend",
    "roommate",
    "stepdaughter",
    "neighbor",
    "catches",
];

/// Tokenize a filename (extension stripped) into lower-case alphanumeric words
/// suitable for recurring-word auto tags.
fn name_tokens(name: &str) -> Vec<String> {
    let stem = match name.rsplit_once('.') {
        Some((s, ext))
            if !s.is_empty()
                && !ext.is_empty()
                && ext.len() <= 5
                && ext.chars().all(|c| c.is_ascii_alphanumeric()) =>
        {
            s
        }
        _ => name,
    };
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    for c in stem.chars() {
        if c.is_alphanumeric() {
            for lc in c.to_lowercase() {
                cur.push(lc);
            }
        } else if !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out.retain(|t| {
        let n = t.chars().count();
        (3..=24).contains(&n) && !t.chars().all(|c| c.is_ascii_digit())
    });
    out.sort();
    out.dedup();
    out
}

/// Automatic resolution tag for a media's dimensions ("8K", "4K", "1080p",
/// "720p", "480p", "360p", "240p", "SD"), or `None` when dimensions are unknown.
fn resolution_tag(width: u32, height: u32) -> Option<&'static str> {
    if width == 0 || height == 0 {
        return None;
    }
    let short = width.min(height);
    let long = width.max(height);
    Some(if short >= 4000 || long >= 7000 {
        "8K"
    } else if short >= 2000 || long >= 3800 {
        "4K"
    } else if short >= 1400 || long >= 2500 {
        "1440p"
    } else if short >= 1000 || long >= 1900 {
        "1080p"
    } else if short >= 700 || long >= 1200 {
        "720p"
    } else if short >= 460 || long >= 800 {
        "480p"
    } else if short >= 350 || long >= 600 {
        "360p"
    } else if short >= 220 {
        "240p"
    } else {
        "SD"
    })
}

/// Compute automatic tags for `(item_key, filename, width, height)` entries:
/// a resolution tag plus filename words that repeat across enough items
/// (at least 1% of the library, minimum 2 items; top 32 words, stopwords
/// excluded). Pure function so it can be unit-tested.
fn compute_auto_tags(entries: &[(String, String, u32, u32)]) -> HashMap<String, Vec<String>> {
    let distinct = entries.len();
    let min_count = (distinct / 100).max(2);
    let mut counts: HashMap<String, usize> = HashMap::new();
    for (_, name, _, _) in entries {
        for tok in name_tokens(name) {
            *counts.entry(tok).or_default() += 1;
        }
    }
    let mut ranked: Vec<(String, usize)> = counts
        .into_iter()
        .filter(|(tok, count)| *count >= min_count && !AUTO_TAG_STOPWORDS.contains(&tok.as_str()))
        .collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    ranked.truncate(32);
    let recurring: HashSet<String> = ranked.into_iter().map(|(tok, _)| tok).collect();

    let mut auto: HashMap<String, Vec<String>> = HashMap::new();
    for (key, name, w, h) in entries {
        let mut tags: Vec<String> = Vec::new();
        if let Some(rt) = resolution_tag(*w, *h) {
            tags.push(rt.to_string());
        }
        for tok in name_tokens(name) {
            if recurring.contains(&tok) && !tags.iter().any(|t| t.eq_ignore_ascii_case(&tok)) {
                tags.push(tok);
            }
        }
        auto.insert(key.clone(), tags);
    }
    auto
}

// Convert WallItem slice to MediaItem slice for the layout engine (which only needs aspect_ratio
// and id — both are available via WallItem's inherent methods). When `group_by_month` is
// false (name/size/duration sorts), all items share one synthetic bucket so the layout
// engine does not insert month headers between non-chronological items.
fn items_to_media_items(items: &[WallItem], group_by_month: bool) -> Vec<MediaItem> {
    items
        .iter()
        .map(|w| {
            let (width, height) = match w {
                WallItem::Local(m) => (m.width, m.height),
                WallItem::Cloud { item, .. } => (Some(item.width), Some(item.height)),
            };
            let date = if group_by_month { w.display_date() } else { 0 };
            MediaItem {
                id: w.id(),
                path: PathBuf::new(),
                folder_root: PathBuf::new(),
                kind: if w.is_video() {
                    MediaKind::Video
                } else {
                    MediaKind::Image
                },
                size: 0,
                mtime: date,
                display_date: date,
                exif_date: None,
                width,
                height,
                metadata_checked: true,
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn bgra_to_render_image(width: u32, height: u32, bgra: Vec<u8>) -> Option<Arc<RenderImage>> {
    let rgba_buf = RgbaImage::from_raw(width, height, bgra)?;
    let frame = Frame::new(rgba_buf);
    Some(Arc::new(RenderImage::new(smallvec![frame])))
}

fn rgba_to_bgra(mut bytes: Vec<u8>) -> Vec<u8> {
    for px in bytes.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    bytes
}

fn now_micros() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_micros()
}

const MAX_IMAGE_DIM: u32 = 16384;
const MAX_IMAGE_ALLOC: u64 = 256 * 1024 * 1024;

fn image_limits() -> image::Limits {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_DIM);
    limits.max_image_height = Some(MAX_IMAGE_DIM);
    limits.max_alloc = Some(MAX_IMAGE_ALLOC);
    limits
}

fn decode_image_bytes_limited(bytes: &[u8]) -> anyhow::Result<image::DynamicImage> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| anyhow::anyhow!("could not identify image format: {e}"))?;
    reader.limits(image_limits());
    reader
        .decode()
        .map_err(|e| anyhow::anyhow!("failed to decode image: {e}"))
}

const MAX_IMAGE_FILE_BYTES: u64 = 512 * 1024 * 1024;

/// Decode image bytes to RGBA8, applying any embedded ICC profile so
/// wide-gamut photos are converted to sRGB before GPUI renders them.
fn decode_image_bytes_rgba(bytes: &[u8]) -> anyhow::Result<(u32, u32, Vec<u8>)> {
    let dyn_img = decode_image_bytes_limited(bytes)?;
    let mut rgba = dyn_img.to_rgba8();
    let (w, h) = rgba.dimensions();
    crate::image_color::color_manage_rgba(bytes, w, h, rgba.as_mut());
    Ok((w, h, rgba.into_raw()))
}

fn decode_image_path_rgba(path: &Path) -> anyhow::Result<(u32, u32, Vec<u8>)> {
    let meta = std::fs::metadata(path).map_err(|e| anyhow::anyhow!("could not open image: {e}"))?;
    if meta.len() == 0 || meta.len() > MAX_IMAGE_FILE_BYTES {
        anyhow::bail!("image file has an invalid size");
    }
    let bytes = std::fs::read(path).map_err(|e| anyhow::anyhow!("could not read image: {e}"))?;
    decode_image_bytes_rgba(&bytes)
}

fn random_hex(bytes: usize) -> String {
    let len = bytes.clamp(8, 64);
    let mut buf = vec![0u8; len];
    if getrandom::fill(&mut buf).is_err() {
        let seed = now_micros() as u64 ^ ((std::process::id() as u64) << 32);
        for (i, b) in buf.iter_mut().enumerate() {
            *b = (seed.rotate_left((i as u32 * 5) % 64) as u8)
                .wrapping_mul(31)
                .wrapping_add(i as u8);
        }
    }
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(len * 2);
    for b in buf {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn temp_file_name(prefix: &str, ext: &str) -> String {
    format!(
        "{prefix}{}_{}_{}.{}",
        std::process::id(),
        now_micros(),
        random_hex(8),
        ext
    )
}

/// Create a new private temp file (O_EXCL, owner-only on Unix) and return its
/// path. The caller later opens/truncates the existing path for writing.
fn create_private_temp_file(dir: &Path, prefix: &str, ext: &str) -> std::io::Result<PathBuf> {
    for _ in 0..16 {
        let path = dir.join(temp_file_name(prefix, ext));
        let mut opts = std::fs::OpenOptions::new();
        opts.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        match opts.open(&path) {
            Ok(file) => {
                drop(file);
                return Ok(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "could not create a unique temporary file",
    ))
}

/// Random temp path that the caller will create with `create_new` (used by
/// GrowingFileServer::new).
fn private_temp_path(dir: &Path, prefix: &str, ext: &str) -> PathBuf {
    dir.join(temp_file_name(prefix, ext))
}

fn build_ureq_agent(connect_secs: u64, io_secs: u64) -> ureq::Agent {
    let connect = std::time::Duration::from_secs(connect_secs);
    let io = std::time::Duration::from_secs(io_secs);
    ureq::Agent::config_builder()
        .timeout_connect(Some(connect))
        .timeout_recv_response(Some(io))
        .timeout_per_read(Some(io))
        .timeout_per_write(Some(io))
        .max_redirects(0)
        .build()
        .into()
}

fn response_content_length(resp: &ureq::http::Response<ureq::Body>) -> Option<u64> {
    resp.headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
}

/// Fetch a URL and return the bytes, following redirects. Used for public CDN
/// thumbnails (bounded in size and time to avoid memory/CPU exhaustion).
fn fetch_url_bytes(url: &str) -> anyhow::Result<Vec<u8>> {
    use std::io::Read;
    const MAX_BYTES: u64 = 32 * 1024 * 1024;
    let agent = build_ureq_agent(15, 30);
    let resp = lv_google::get_url_with_redirects(&agent, url, &[], true)?;
    if let Some(len) = response_content_length(&resp)
        && len > MAX_BYTES
    {
        anyhow::bail!("response is too large");
    }
    let mut bytes = Vec::new();
    resp.into_body()
        .into_reader()
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_BYTES {
        anyhow::bail!("response is too large");
    }
    Ok(bytes)
}

/// Fetch background image bytes from an online source: `"bing-daily"` resolves
/// Bing's daily photo (1920×1080 JPEG), anything else is fetched as a direct
/// http(s) image URL. Capped at 16 MB with timeouts so it never hangs or eats
/// resources.
fn fetch_background_image_bytes(source: &str) -> anyhow::Result<Vec<u8>> {
    use std::io::Read;
    const MAX_BYTES: u64 = 16 * 1024 * 1024;
    let source = source.trim();
    // Reject control characters in configured URLs before parsing/fetching.
    if source.chars().any(|c| c.is_control()) {
        anyhow::bail!("Background URL contains control characters");
    }
    let url = if source.eq_ignore_ascii_case("bing-daily") {
        let agent = build_ureq_agent(15, 15);
        let resp = lv_google::get_url_with_redirects(
            &agent,
            "https://www.bing.com/HPImageArchive.aspx?format=js&idx=0&n=1&mkt=en-US",
            &[],
            false,
        )
        .map_err(|e| anyhow::anyhow!("Bing wallpaper request failed: {e}"))?;
        let mut body = String::new();
        resp.into_body()
            .into_reader()
            .take(256 * 1024)
            .read_to_string(&mut body)
            .map_err(|e| anyhow::anyhow!("Bing wallpaper response failed: {e}"))?;
        let json: serde_json::Value = serde_json::from_str(&body)
            .map_err(|e| anyhow::anyhow!("Bing wallpaper response invalid: {e}"))?;
        let urlbase = json["images"][0]["urlbase"]
            .as_str()
            .filter(|s| {
                !s.is_empty()
                    && s.starts_with('/')
                    && !s.starts_with("//")
                    && !s.chars().any(|c| c.is_control() || c.is_whitespace())
            })
            .ok_or_else(|| anyhow::anyhow!("Bing wallpaper response had no image"))?;
        format!("https://www.bing.com{urlbase}_1920x1080.jpg")
    } else if source.starts_with("https://") || source.starts_with("http://") {
        source.to_string()
    } else {
        return Err(anyhow::anyhow!(
            "Background URL must start with http:// or https://"
        ));
    };
    let agent = build_ureq_agent(25, 25);
    let resp = lv_google::get_url_with_redirects(&agent, &url, &[], false)
        .map_err(|e| anyhow::anyhow!("background download failed: {e}"))?;
    if let Some(len) = response_content_length(&resp)
        && len > MAX_BYTES
    {
        return Err(anyhow::anyhow!("image is too large (max 16 MB)"));
    }
    let mut bytes = Vec::new();
    resp.into_body()
        .into_reader()
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| anyhow::anyhow!("background download failed: {e}"))?;
    if bytes.is_empty() {
        return Err(anyhow::anyhow!(
            "background download returned an empty file"
        ));
    }
    if bytes.len() as u64 > MAX_BYTES {
        return Err(anyhow::anyhow!("image is too large (max 16 MB)"));
    }
    Ok(bytes)
}

/// Download a cloud item (image or video) to `dest`.
///
/// Mobile-API items (`thumb_needs_auth()`) need a fresh URL and bearer token,
/// so they go through the connected client; web-API items use their public
/// CDN URLs directly.
/// Stream a public CDN URL directly to `dest` without buffering the whole
/// file in memory. Used for non-authenticated web-API items.
pub(crate) fn download_url_to_file(url: &str, dest: &Path) -> anyhow::Result<()> {
    download_url_to_file_headers(url, &[], dest)
}

fn download_url_to_file_headers(
    url: &str,
    headers: &[(String, String)],
    dest: &Path,
) -> anyhow::Result<()> {
    use std::io::{Read, Write};
    let agent = build_ureq_agent(15, 60);
    let mut all_headers = Vec::with_capacity(headers.len() + 1);
    all_headers.push(("Accept-Encoding".to_string(), "identity".to_string()));
    all_headers.extend(headers.iter().cloned());
    let resp = lv_google::get_url_with_redirects(&agent, url, &all_headers, true)?;
    let expected = response_content_length(&resp).unwrap_or(0);
    let mut reader = resp.into_body().into_reader();
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(dest)
        .map_err(|e| anyhow::anyhow!("failed to create {}: {e}", dest.display()))?;
    let mut buf = vec![0u8; 256 * 1024];
    let mut copied = 0u64;
    let result = (|| -> anyhow::Result<()> {
        loop {
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            file.write_all(&buf[..n])?;
            copied += n as u64;
        }
        if expected > 0 && copied != expected {
            anyhow::bail!("download ended early ({copied} of {expected} bytes)");
        }
        file.flush()?;
        Ok(())
    })();
    if result.is_err() {
        drop(file);
        let _ = std::fs::remove_file(dest);
    }
    result
}

fn download_cloud_to_file(
    gp: &GpItem,
    dest: &Path,
    client: &Option<GpClientHandle>,
) -> anyhow::Result<()> {
    if gp.thumb_needs_auth() {
        if let Some(handle) = client {
            // Resolve the signed URL + bearer header under the lock, then
            // release it before streaming the file.
            let source = {
                let mut guard = handle
                    .lock()
                    .map_err(|_| anyhow::anyhow!("Google Photos client lock poisoned"))?;
                guard.get_stream_source(gp)?
            };
            return download_url_to_file_headers(&source.url, &source.headers, dest);
        }
        anyhow::bail!("Google Photos client is not connected");
    }
    let url = if gp.is_video {
        gp.download_video_url()
    } else {
        gp.download_image_url()
    };
    download_url_to_file(&url, dest)
}

/// Progressive original download: streams the original file straight into the
/// growing-file temp path while reporting byte progress through `handle`.
/// Uses the client to resolve a fresh signed URL + bearer header (mobile API)
/// or the public CDN URL (web API).
fn download_original_progressive(
    gp: &GpItem,
    dest: &Path,
    client: &Option<GpClientHandle>,
    handle: &lv_google::growing_file::DownloadHandle,
) -> anyhow::Result<()> {
    use std::io::{Read, Write};
    let source: lv_google::HttpSource = if gp.thumb_needs_auth() {
        let Some(h) = client else {
            anyhow::bail!("Google Photos client is not connected");
        };
        let mut guard = h
            .lock()
            .map_err(|_| anyhow::anyhow!("Google Photos client lock poisoned"))?;
        guard.get_stream_source(gp)?
    } else {
        let url = if gp.is_video {
            gp.download_video_url()
        } else {
            gp.download_image_url()
        };
        lv_google::HttpSource {
            url,
            headers: Vec::new(),
        }
    };
    let agent = build_ureq_agent(15, 60);
    let mut all_headers = Vec::with_capacity(source.headers.len() + 1);
    all_headers.push(("Accept-Encoding".to_string(), "identity".to_string()));
    all_headers.extend(source.headers.iter().cloned());
    let resp = lv_google::get_url_with_redirects(&agent, &source.url, &all_headers, true)?;
    let total = response_content_length(&resp).unwrap_or(gp.size_bytes);
    if total > 0 {
        handle.set_total(total);
    }
    let mut reader = resp.into_body().into_reader();
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .open(dest)
        .map_err(|e| anyhow::anyhow!("failed to create {}: {e}", dest.display()))?;
    let mut buf = vec![0u8; 256 * 1024];
    let mut downloaded = 0u64;
    loop {
        if handle.is_cancelled() {
            anyhow::bail!("download cancelled");
        }
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n])?;
        downloaded += n as u64;
        handle.set_downloaded(downloaded);
    }
    file.flush()?;
    handle.set_downloaded(downloaded);
    handle.finish();
    Ok(())
}

fn default_downloads_dir() -> PathBuf {
    AppSettings::default_downloads_dir()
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

/// Extract the owning PID from one of our temp file names, e.g.
/// `lv_stream_1234_0.mp4`, `localview_cloud_video_1234_<micros>.mp4`,
/// `localview_cloud_original_1234_<micros>.mp4`,
/// `localview_cloud_1234_<micros>.jpg` or `localview_vlc_1234_<micros>.mp4`.
fn temp_owner_pid(name: &str) -> Option<u32> {
    let rest = if let Some(r) = name.strip_prefix("lv_stream_") {
        r
    } else if let Some(r) = name.strip_prefix("localview_cloud_video_") {
        r
    } else if let Some(r) = name.strip_prefix("localview_cloud_original_") {
        r
    } else if let Some(r) = name.strip_prefix("localview_cloud_") {
        r
    } else if let Some(r) = name.strip_prefix("localview_vlc_") {
        r
    } else {
        name.strip_prefix(".gphotos_download_")?
    };
    rest.split('_').next()?.parse::<u32>().ok()
}

/// Remove our temp files left behind by previous instances that crashed or
/// were force-killed (their PID is no longer alive) from `dir`. Files owned by
/// live processes are left untouched. Returns how many files were removed.
fn cleanup_stale_temp_files_in(dir: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let me = std::process::id();
    let mut removed = 0usize;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let Some(pid) = temp_owner_pid(&name) else {
            continue;
        };
        if pid != me && !process_alive(pid) && std::fs::remove_file(entry.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// Clean stale temp files in the system temp directory and (when configured)
/// the custom temporary-files folder.
fn cleanup_stale_temp_files(extra_dir: Option<&Path>) {
    let default_dir = std::env::temp_dir();
    cleanup_stale_temp_files_in(&default_dir);
    if let Some(dir) = extra_dir
        && dir != default_dir
    {
        cleanup_stale_temp_files_in(dir);
    }
}

/// Container classification of a downloading original. Only faststart MP4
/// (`moov` before `mdat`) can be handed to Media Foundation progressively over
/// the growing-file HTTP server; MKV/TS/etc. would make MF stall on open.
#[derive(Clone, Debug, PartialEq, Eq)]
enum OriginalContainer {
    Pending,
    FaststartMp4,
    Mp4Slowstart,
    Other(String),
}

impl OriginalContainer {
    fn can_stream_progressively(&self) -> bool {
        matches!(self, OriginalContainer::FaststartMp4)
    }

    /// Matroska/WebM can be streamed sequentially by the FFmpeg GPU backend
    /// from the growing-file server while the download continues.
    fn can_stream_with_ffmpeg(&self) -> bool {
        matches!(self, OriginalContainer::Other(n) if n == "MKV" || n.contains("WebM"))
    }

    fn label(&self) -> String {
        match self {
            OriginalContainer::Pending => "detecting...".to_string(),
            OriginalContainer::FaststartMp4 => "MP4".to_string(),
            OriginalContainer::Mp4Slowstart => "MP4 (index at end)".to_string(),
            OriginalContainer::Other(n) => n.clone(),
        }
    }
}

/// Inspect the first bytes / top-level boxes of the growing original file.
/// Returns the container and, for faststart MP4, the byte offset where the
/// complete `moov` box ends (playback must not switch before that is buffered).
fn inspect_original_container(path: &Path) -> (OriginalContainer, u64) {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = std::fs::File::open(path) else {
        return (OriginalContainer::Pending, 0);
    };
    let file_len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let mut head = [0u8; 16];
    let n = match f.read(&mut head) {
        Ok(n) => n,
        Err(_) => return (OriginalContainer::Pending, 0),
    };
    if n < 8 {
        return (OriginalContainer::Pending, 0);
    }
    // ISO-BMFF / MP4: walk top-level boxes from the start.
    if &head[4..8] == b"ftyp" {
        let mut pos: u64 = 0;
        for _ in 0..32 {
            if f.seek(SeekFrom::Start(pos)).is_err() {
                return (OriginalContainer::Pending, 0);
            }
            let mut hdr = [0u8; 16];
            let n = match f.read(&mut hdr) {
                Ok(n) => n,
                Err(_) => return (OriginalContainer::Pending, 0),
            };
            if n < 8 {
                return (OriginalContainer::Pending, 0);
            }
            let size32 = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as u64;
            let typ = &hdr[4..8];
            let (size, hdr_len) = if size32 == 1 {
                if n < 16 {
                    return (OriginalContainer::Pending, 0);
                }
                (u64::from_be_bytes(hdr[8..16].try_into().unwrap()), 16u64)
            } else if size32 == 0 {
                (file_len.saturating_sub(pos), 8u64)
            } else {
                (size32, 8u64)
            };
            if typ == b"moov" {
                return (OriginalContainer::FaststartMp4, pos.saturating_add(size));
            }
            if typ == b"mdat" {
                return (OriginalContainer::Mp4Slowstart, 0);
            }
            if size < hdr_len {
                return (OriginalContainer::Other("damaged MP4".into()), 0);
            }
            pos = pos.saturating_add(size);
            if pos >= file_len {
                return (OriginalContainer::Pending, 0);
            }
        }
        return (OriginalContainer::Pending, 0);
    }
    // Matroska / WebM EBML magic.
    if head[0] == 0x1a && head[1] == 0x45 && head[2] == 0xdf && head[3] == 0xa3 {
        return (OriginalContainer::Other("WebM/MKV".into()), 0);
    }
    if &head[0..4] == b"RIFF" {
        return (OriginalContainer::Other("AVI".into()), 0);
    }
    if head[0] == 0x47 {
        // MPEG-TS: 0x47 sync byte every 188 bytes.
        if file_len >= 189 {
            if f.seek(SeekFrom::Start(188)).is_ok() {
                let mut b = [0u8; 1];
                if f.read(&mut b).is_ok() && b[0] == 0x47 {
                    return (OriginalContainer::Other("MPEG-TS".into()), 0);
                }
            }
            return (OriginalContainer::Other("non-MP4".into()), 0);
        }
        return (OriginalContainer::Pending, 0);
    }
    if file_len < 64 * 1024 {
        return (OriginalContainer::Pending, 0);
    }
    (OriginalContainer::Other("non-MP4".into()), 0)
}

// ---------------------------------------------------------------------------
// External subtitles (SRT / WebVTT)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
struct SubtitleCue {
    start_ms: u64,
    end_ms: u64,
    text: String,
}

fn decode_subtitle_bytes(bytes: &[u8]) -> String {
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        String::from_utf8_lossy(rest).into_owned()
    } else if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let units: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&units)
    } else if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let units: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    }
}

fn parse_subtitle_timestamp(s: &str) -> Option<u64> {
    let s = s.trim();
    let parts: Vec<&str> = s.split(':').collect();
    if parts.len() < 2 || parts.len() > 3 {
        return None;
    }
    let (h, m, sec_part) = if parts.len() == 3 {
        (
            parts[0].trim().parse::<u64>().ok()?,
            parts[1].trim().parse::<u64>().ok()?,
            parts[2].trim(),
        )
    } else {
        (0, parts[0].trim().parse::<u64>().ok()?, parts[1].trim())
    };
    let (sec_str, frac_str) = sec_part
        .split_once('.')
        .or_else(|| sec_part.split_once(','))
        .unwrap_or((sec_part, ""));
    let sec = sec_str.trim().parse::<u64>().ok()?;
    let mut ms = 0u64;
    if !frac_str.is_empty() {
        let digits: String = frac_str.chars().take(3).collect();
        let n = digits.parse::<u64>().ok()?;
        ms = match digits.len() {
            1 => n * 100,
            2 => n * 10,
            _ => n,
        };
    }
    Some((h.saturating_mul(3600) + m.saturating_mul(60) + sec) * 1000 + ms)
}

fn strip_subtitle_markup(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_angle = false;
    let mut in_brace = false;
    for ch in s.chars() {
        match ch {
            '<' => in_angle = true,
            '>' => in_angle = false,
            '{' => in_brace = true,
            '}' => in_brace = false,
            _ if !in_angle && !in_brace => out.push(ch),
            _ => {}
        }
    }
    out.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&nbsp;", " ")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
}

/// Parse SRT or WebVTT text into time-sorted cues.
fn parse_subtitle_str(content: &str) -> Vec<SubtitleCue> {
    let normalized = content.replace("\r\n", "\n").replace('\r', "\n");
    let mut cues = Vec::new();
    let mut lines = normalized.lines().peekable();
    while let Some(line) = lines.next() {
        let line_t = line.trim();
        let Some((left, right)) = line_t.split_once("-->") else {
            continue;
        };
        let Some(start) = parse_subtitle_timestamp(left) else {
            continue;
        };
        let end_token = right.split_whitespace().next().unwrap_or("");
        let Some(end) = parse_subtitle_timestamp(end_token) else {
            continue;
        };
        let mut text_lines: Vec<String> = Vec::new();
        while let Some(&next) = lines.peek() {
            let nt = next.trim();
            if nt.is_empty() {
                lines.next();
                break;
            }
            if nt.contains("-->") {
                break;
            }
            lines.next();
            let cleaned = strip_subtitle_markup(next.trim_end()).trim().to_string();
            if !cleaned.is_empty() {
                text_lines.push(cleaned);
            }
        }
        if end > start && !text_lines.is_empty() {
            cues.push(SubtitleCue {
                start_ms: start,
                end_ms: end,
                text: text_lines.join("\n"),
            });
            if cues.len() >= 50_000 {
                break;
            }
        }
    }
    cues.sort_by_key(|c| (c.start_ms, c.end_ms));
    cues
}

fn parse_subtitle_file(path: &Path) -> anyhow::Result<Vec<SubtitleCue>> {
    use std::io::Read;
    const MAX_SUBTITLE_BYTES: u64 = 8 * 1024 * 1024;
    let file = std::fs::File::open(path)
        .map_err(|e| anyhow::anyhow!("failed to open {}: {e}", path.display()))?;
    let mut bytes = Vec::new();
    file.take(MAX_SUBTITLE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| anyhow::anyhow!("failed to read {}: {e}", path.display()))?;
    if bytes.len() as u64 > MAX_SUBTITLE_BYTES {
        anyhow::bail!("subtitle file is too large (max 8 MB)");
    }
    let text = decode_subtitle_bytes(&bytes);
    Ok(parse_subtitle_str(&text))
}

/// Active cue text at `pos_ms` (cues are sorted by start time).
fn subtitle_text_at(cues: &[SubtitleCue], pos_ms: u64) -> Option<&str> {
    if cues.is_empty() {
        return None;
    }
    let idx = cues.partition_point(|c| c.start_ms <= pos_ms);
    let mut i = idx;
    let mut checked = 0;
    while i > 0 && checked < 8 {
        i -= 1;
        checked += 1;
        let c = &cues[i];
        if pos_ms >= c.start_ms && pos_ms < c.end_ms {
            return Some(c.text.as_str());
        }
    }
    None
}

/// Look for a sidecar subtitle next to a local video (same stem, .srt/.vtt).
fn sidecar_subtitles_for(media_path: &Path) -> Option<(PathBuf, Vec<SubtitleCue>)> {
    for ext in ["srt", "vtt"] {
        let candidate = media_path.with_extension(ext);
        if candidate.is_file()
            && let Ok(cues) = parse_subtitle_file(&candidate)
            && !cues.is_empty()
        {
            return Some((candidate, cues));
        }
    }
    None
}

/// Download filename for a cloud item (sanitized, with a sensible extension).
fn cloud_file_name(gp: &GpItem) -> String {
    let mut name = sanitize_filename(&gp.display_name());
    let ext = gp
        .extension()
        .map(|e| {
            e.chars()
                .filter(|c| c.is_ascii_alphanumeric())
                .take(8)
                .collect::<String>()
        })
        .filter(|e| !e.is_empty())
        .unwrap_or_else(|| {
            if gp.is_video {
                "mp4".into()
            } else {
                "jpg".into()
            }
        });
    if !name
        .to_ascii_lowercase()
        .ends_with(&format!(".{}", ext.to_ascii_lowercase()))
    {
        name.push('.');
        name.push_str(&ext);
    }
    name
}

/// One job in a bulk download run.
#[allow(clippy::large_enum_variant)]
enum BulkWJob {
    Local {
        path: PathBuf,
        name: String,
    },
    Cloud {
        item: GpItem,
        client: Option<GpClientHandle>,
        name: String,
    },
}

impl BulkWJob {
    fn file_name(&self) -> &str {
        match self {
            BulkWJob::Local { name, .. } => name,
            BulkWJob::Cloud { name, .. } => name,
        }
    }
}

enum BulkEvent {
    Progress(String),
    Done(String, bool),
}

/// Right-click context menu for a wall item.
#[derive(Clone)]
struct ContextMenuState {
    item_index: usize,
    item_id: i64,
    x: f32,
    y: f32,
    bulk_open: bool,
}

/// Write a file via a private `.part` sibling, then atomically promote it to a
/// unique destination name. Prevents callers from seeing partially written files
/// and reduces collisions between concurrent downloads.
fn write_unique_file_atomic<F>(dir: &Path, name: &str, write: F) -> Result<PathBuf, String>
where
    F: FnOnce(&Path) -> Result<(), String>,
{
    if let Err(e) = std::fs::create_dir_all(dir) {
        return Err(format!("could not create download folder: {e}"));
    }
    // The part name is fixed-length and independent of the user filename so
    // long destination names cannot overflow the component/MAX_PATH limit.
    let part = create_private_temp_file(dir, ".gphotos_download_", "part")
        .map_err(|e| format!("could not create temporary download file: {e}"))?;
    let result = (|| -> Result<PathBuf, String> {
        write(&part)?;
        for _ in 0..100 {
            let dest = unique_path(dir, name);
            match std::fs::hard_link(&part, &dest) {
                Ok(()) => {
                    let _ = std::fs::remove_file(&part);
                    return Ok(dest);
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(_) => {
                    // Filesystems without hard links: reserve the destination
                    // with create_new so a concurrent download cannot be
                    // overwritten, then atomically rename over our reservation.
                    match std::fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&dest)
                    {
                        Ok(reserved) => {
                            drop(reserved);
                            if let Err(e) = std::fs::rename(&part, &dest) {
                                let _ = std::fs::remove_file(&dest);
                                return Err(format!("could not finalize {name}: {e}"));
                            }
                            return Ok(dest);
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                        Err(e) => {
                            return Err(format!("could not reserve final name {name}: {e}"));
                        }
                    }
                }
            }
        }
        Err("could not choose a unique destination name".to_string())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    result
}

fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let candidate = dir.join(name);
    if !candidate.exists() {
        return candidate;
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, format!(".{e}")),
        _ => (name, String::new()),
    };
    for n in 1..10_000 {
        let candidate = dir.join(format!("{stem} ({n}){ext}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    candidate
}

fn format_duration(ms: u64) -> String {
    let total_s = ms / 1000;
    let h = total_s / 3600;
    let m = (total_s % 3600) / 60;
    let s = total_s % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

fn format_bytes(n: u64) -> String {
    if n == 0 {
        "—".to_string()
    } else if n >= 1_000_000_000 {
        format!("{:.2} GB", n as f64 / 1_000_000_000.0)
    } else if n >= 1_000_000 {
        format!("{:.1} MB", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.0} KB", n as f64 / 1_000.0)
    } else {
        format!("{n} B")
    }
}

fn format_date(ts: i64) -> String {
    use chrono::{DateTime, Local};
    DateTime::from_timestamp(ts, 0)
        .map(|dt| {
            dt.with_timezone(&Local)
                .format("%b %d, %Y · %H:%M")
                .to_string()
        })
        .unwrap_or_default()
}

fn format_date_short(ts: i64) -> String {
    use chrono::{DateTime, Local};
    DateTime::from_timestamp(ts, 0)
        .map(|dt| dt.with_timezone(&Local).format("%b %d, %Y").to_string())
        .unwrap_or_default()
}

fn format_date_compact(ts: i64) -> String {
    use chrono::{DateTime, Local};
    DateTime::from_timestamp(ts, 0)
        .map(|dt| {
            dt.with_timezone(&Local)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_default()
}

fn managed_ffmpeg_path(data_dir: &Path) -> PathBuf {
    let exe = if cfg!(windows) {
        "ffmpeg.exe"
    } else {
        "ffmpeg"
    };
    data_dir.join("ffmpeg").join(exe)
}

/// Find an existing system FFmpeg: `FFMPEG_PATH`, standard Windows install
/// locations, then `PATH`.
fn find_system_ffmpeg() -> Option<PathBuf> {
    let exe = if cfg!(windows) {
        "ffmpeg.exe"
    } else {
        "ffmpeg"
    };
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(path) = std::env::var_os("FFMPEG_PATH") {
        let p = PathBuf::from(path);
        if p.is_file() {
            return Some(p);
        }
    }
    if cfg!(windows) {
        for var in ["ProgramFiles", "ProgramFiles(x86)"] {
            if let Some(dir) = std::env::var_os(var) {
                candidates.push(PathBuf::from(&dir).join("ffmpeg").join("bin").join(exe));
            }
        }
    }
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            candidates.push(dir.join(exe));
        }
    }
    candidates.into_iter().find(|p| p.is_file())
}

/// Prefer a user-installed/system FFmpeg. If none is present, use a copy
/// downloaded from Settings into the app data folder.
fn find_ffmpeg(data_dir: &Path) -> Option<PathBuf> {
    find_system_ffmpeg().or_else(|| {
        let managed = managed_ffmpeg_path(data_dir);
        managed.is_file().then_some(managed)
    })
}

const FFMPEG_ZIP_MAX_BYTES: u64 = 320 * 1024 * 1024;
const FFMPEG_EXE_MAX_BYTES: u64 = 512 * 1024 * 1024;

fn read_u16_at(data: &[u8], off: usize) -> Option<u16> {
    let b = data.get(off..off + 2)?;
    Some(u16::from_le_bytes([b[0], b[1]]))
}

fn read_u32_at(data: &[u8], off: usize) -> Option<u32> {
    let b = data.get(off..off + 4)?;
    Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn hex_digest(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn find_eocd(tail: &[u8]) -> Option<usize> {
    if tail.len() < 22 {
        return None;
    }
    let mut pos = tail.len() - 22;
    loop {
        if tail[pos] == 0x50
            && tail[pos + 1] == 0x4b
            && tail[pos + 2] == 0x05
            && tail[pos + 3] == 0x06
        {
            let comment_len = read_u16_at(tail, pos + 20)? as usize;
            if pos + 22 + comment_len <= tail.len() {
                return Some(pos);
            }
        }
        if pos == 0 {
            return None;
        }
        pos -= 1;
    }
}

/// Extract only the `ffmpeg(.exe)` executable from a ZIP archive, verifying
/// its CRC and size before atomically replacing `dest`.
fn extract_ffmpeg_from_zip(zip_path: &Path, dest: &Path) -> Result<(), String> {
    use flate2::read::DeflateDecoder;
    use std::io::{Read, Seek, SeekFrom, Write};

    let mut file = std::fs::File::open(zip_path)
        .map_err(|e| format!("could not open downloaded FFmpeg archive: {e}"))?;
    let len = file
        .metadata()
        .map_err(|e| format!("could not stat FFmpeg archive: {e}"))?
        .len();
    if len == 0 || len > FFMPEG_ZIP_MAX_BYTES {
        return Err("FFmpeg archive has an invalid size".into());
    }
    let tail_len = len.min(65557);
    file.seek(SeekFrom::End(-(tail_len as i64)))
        .map_err(|e| format!("could not read FFmpeg archive: {e}"))?;
    let mut tail = vec![0u8; tail_len as usize];
    file.read_exact(&mut tail)
        .map_err(|e| format!("could not read FFmpeg archive: {e}"))?;
    let eocd = find_eocd(&tail).ok_or("FFmpeg archive is not a valid ZIP file")?;
    let entries = read_u16_at(&tail, eocd + 10).ok_or("invalid ZIP directory")? as usize;
    let cd_size = read_u32_at(&tail, eocd + 12).ok_or("invalid ZIP directory")? as u64;
    let cd_offset = read_u32_at(&tail, eocd + 16).ok_or("invalid ZIP directory")? as u64;
    if cd_offset == 0xFFFF_FFFF || cd_size == 0xFFFF_FFFF || entries == 0xFFFF {
        return Err("FFmpeg ZIP64 archives are not supported".into());
    }
    if cd_size > 32 * 1024 * 1024 || cd_offset.saturating_add(cd_size) > len {
        return Err("FFmpeg archive has an invalid central directory".into());
    }
    file.seek(SeekFrom::Start(cd_offset))
        .map_err(|e| format!("could not read FFmpeg archive: {e}"))?;
    let mut cd = vec![0u8; cd_size as usize];
    file.read_exact(&mut cd)
        .map_err(|e| format!("could not read FFmpeg archive: {e}"))?;
    let target_suffix = if cfg!(windows) {
        "ffmpeg.exe"
    } else {
        "ffmpeg"
    };
    let mut found: Option<(u16, u32, u64, u64, u64)> = None;
    let mut pos = 0usize;
    for _ in 0..entries {
        if cd.get(pos..pos + 46).is_none() || read_u32_at(&cd, pos) != Some(0x0201_4b50) {
            return Err("FFmpeg archive has a corrupt ZIP directory".into());
        }
        let compression = read_u16_at(&cd, pos + 10).ok_or("corrupt ZIP entry")?;
        let crc = read_u32_at(&cd, pos + 16).ok_or("corrupt ZIP entry")?;
        let comp_size = read_u32_at(&cd, pos + 20).ok_or("corrupt ZIP entry")? as u64;
        let uncomp_size = read_u32_at(&cd, pos + 24).ok_or("corrupt ZIP entry")? as u64;
        let name_len = read_u16_at(&cd, pos + 28).ok_or("corrupt ZIP entry")? as usize;
        let extra_len = read_u16_at(&cd, pos + 30).ok_or("corrupt ZIP entry")? as usize;
        let comment_len = read_u16_at(&cd, pos + 32).ok_or("corrupt ZIP entry")? as usize;
        let local_offset = read_u32_at(&cd, pos + 42).ok_or("corrupt ZIP entry")? as u64;
        let name_end = pos
            .checked_add(46)
            .and_then(|v| v.checked_add(name_len))
            .ok_or("corrupt ZIP entry")?;
        let name_bytes = cd.get(pos + 46..name_end).ok_or("corrupt ZIP entry")?;
        let name = String::from_utf8_lossy(name_bytes).replace('\\', "/");
        let file_name = name.rsplit('/').next().unwrap_or("");
        if file_name.eq_ignore_ascii_case(target_suffix)
            && name
                .split('/')
                .all(|part| !part.is_empty() && part != "." && part != "..")
        {
            found = Some((compression, crc, comp_size, uncomp_size, local_offset));
        }
        pos = name_end
            .checked_add(extra_len)
            .and_then(|v| v.checked_add(comment_len))
            .ok_or("corrupt ZIP directory")?;
    }
    let (compression, expected_crc, comp_size, uncomp_size, local_offset) =
        found.ok_or("FFmpeg binary was not found inside the downloaded archive")?;
    if uncomp_size == 0 || uncomp_size > FFMPEG_EXE_MAX_BYTES || comp_size > FFMPEG_ZIP_MAX_BYTES {
        return Err("FFmpeg binary has an invalid size".into());
    }
    if local_offset.saturating_add(30) > len {
        return Err("FFmpeg binary has an invalid archive offset".into());
    }
    file.seek(SeekFrom::Start(local_offset))
        .map_err(|e| format!("could not read FFmpeg archive: {e}"))?;
    let mut local = [0u8; 30];
    file.read_exact(&mut local)
        .map_err(|e| format!("could not read FFmpeg archive: {e}"))?;
    if read_u32_at(&local, 0) != Some(0x0403_4b50) {
        return Err("FFmpeg archive has a corrupt local header".into());
    }
    let local_name_len = read_u16_at(&local, 26).ok_or("corrupt ZIP header")? as u64;
    let local_extra_len = read_u16_at(&local, 28).ok_or("corrupt ZIP header")? as u64;
    let data_offset = local_offset
        .saturating_add(30)
        .saturating_add(local_name_len)
        .saturating_add(local_extra_len);
    if data_offset.saturating_add(comp_size) > len {
        return Err("FFmpeg binary is truncated inside the archive".into());
    }
    file.seek(SeekFrom::Start(data_offset))
        .map_err(|e| format!("could not read FFmpeg archive: {e}"))?;
    let temp_dest = dest.with_file_name(format!(
        ".{}.{}.part",
        dest.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("ffmpeg"),
        std::process::id()
    ));
    let _ = std::fs::remove_file(&temp_dest);
    let mut out = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&temp_dest)
        .map_err(|e| format!("could not create FFmpeg file: {e}"))?;
    let result = (|| -> Result<(), String> {
        let mut crc = crc32fast::Hasher::new();
        let mut written = 0u64;
        let mut buf = [0u8; 128 * 1024];
        let mut read_chunk =
            |reader: &mut dyn Read, out: &mut std::fs::File| -> Result<(), String> {
                loop {
                    let n = reader
                        .read(&mut buf)
                        .map_err(|e| format!("could not extract FFmpeg: {e}"))?;
                    if n == 0 {
                        break;
                    }
                    written += n as u64;
                    if written > uncomp_size {
                        return Err("FFmpeg binary is larger than expected".into());
                    }
                    crc.update(&buf[..n]);
                    out.write_all(&buf[..n])
                        .map_err(|e| format!("could not write FFmpeg: {e}"))?;
                }
                Ok(())
            };
        let mut limited = (&mut file).take(comp_size);
        match compression {
            0 => read_chunk(&mut limited, &mut out)?,
            8 => {
                let mut decoder = DeflateDecoder::new(limited);
                read_chunk(&mut decoder, &mut out)?;
            }
            other => return Err(format!("unsupported ZIP compression method {other}")),
        }
        out.flush()
            .map_err(|e| format!("could not flush FFmpeg: {e}"))?;
        if written != uncomp_size {
            return Err("FFmpeg binary size mismatch".into());
        }
        if crc.finalize() != expected_crc {
            return Err("FFmpeg binary checksum mismatch".into());
        }
        Ok(())
    })();
    drop(out);
    if let Err(e) = result {
        let _ = std::fs::remove_file(&temp_dest);
        return Err(e);
    }
    let _ = std::fs::remove_file(dest);
    std::fs::rename(&temp_dest, dest).map_err(|e| {
        let _ = std::fs::remove_file(&temp_dest);
        format!("could not install FFmpeg: {e}")
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dest, std::fs::Permissions::from_mode(0o755));
    }
    Ok(())
}

/// Download the official-ish BtbN FFmpeg LGPL build for this Windows
/// architecture, verify the SHA-256 published by GitHub, and extract only
/// `ffmpeg.exe` into the app data folder.
fn download_and_install_ffmpeg(
    data_dir: &Path,
    progress: &Arc<Mutex<(u64, u64)>>,
) -> Result<PathBuf, String> {
    use sha2::{Digest, Sha256};
    use std::io::{Read, Write};

    if !cfg!(windows) {
        return Err("Automatic FFmpeg download is only available on Windows. Install FFmpeg with your system package manager.".into());
    }
    let asset_name = match std::env::consts::ARCH {
        "x86_64" => "ffmpeg-master-latest-win64-lgpl.zip",
        "aarch64" => "ffmpeg-master-latest-winarm64-lgpl.zip",
        other => return Err(format!("FFmpeg download is not available for {other}")),
    };
    let agent = build_ureq_agent(15, 60);
    let meta_url = "https://api.github.com/repos/FFmpeg-Builds/FFmpeg-Builds/releases/latest";
    let meta_headers = vec![
        (
            "User-Agent".to_string(),
            "google-photos-desktop-client".to_string(),
        ),
        (
            "Accept".to_string(),
            "application/vnd.github+json".to_string(),
        ),
    ];
    let meta_resp = lv_google::get_url_with_redirects(&agent, meta_url, &meta_headers, false)
        .map_err(|e| format!("could not fetch FFmpeg release information: {e}"))?;
    if !meta_resp.status().is_success() {
        return Err(format!(
            "could not fetch FFmpeg release information (HTTP {})",
            meta_resp.status().as_u16()
        ));
    }
    let mut meta_bytes = Vec::new();
    meta_resp
        .into_body()
        .into_reader()
        .take(8 * 1024 * 1024)
        .read_to_end(&mut meta_bytes)
        .map_err(|e| format!("could not read FFmpeg release information: {e}"))?;
    let meta: serde_json::Value = serde_json::from_slice(&meta_bytes)
        .map_err(|e| format!("invalid FFmpeg release information: {e}"))?;
    let assets = meta
        .get("assets")
        .and_then(|v| v.as_array())
        .ok_or("FFmpeg release information has no assets")?;
    let asset = assets
        .iter()
        .find(|a| {
            a.get("name")
                .and_then(|v| v.as_str())
                .is_some_and(|n| n == asset_name)
        })
        .ok_or("FFmpeg release does not contain the expected Windows build")?;
    let url = asset
        .get("browser_download_url")
        .and_then(|v| v.as_str())
        .ok_or("FFmpeg asset has no download URL")?;
    if !url.starts_with("https://github.com/FFmpeg-Builds/FFmpeg-Builds/releases/download/") {
        return Err("FFmpeg download URL is not from the expected release host".into());
    }
    let expected_sha = asset
        .get("digest")
        .and_then(|v| v.as_str())
        .and_then(|d| d.strip_prefix("sha256:"))
        .ok_or("FFmpeg release metadata has no SHA-256 digest")?;
    if expected_sha.len() != 64 || !expected_sha.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("FFmpeg release metadata has an invalid SHA-256 digest".into());
    }

    let dir = data_dir.join("ffmpeg");
    std::fs::create_dir_all(&dir).map_err(|e| format!("could not create FFmpeg folder: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    let zip_path = dir.join(format!(
        ".ffmpeg_download_{}_{}.zip",
        std::process::id(),
        now_micros()
    ));
    let result = (|| -> Result<PathBuf, String> {
        let mut file = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&zip_path)
            .map_err(|e| format!("could not create FFmpeg download file: {e}"))?;
        let headers = vec![
            (
                "User-Agent".to_string(),
                "google-photos-desktop-client".to_string(),
            ),
            ("Accept".to_string(), "application/octet-stream".to_string()),
            ("Accept-Encoding".to_string(), "identity".to_string()),
        ];
        let resp = lv_google::get_url_with_redirects(&agent, url, &headers, false)
            .map_err(|e| format!("FFmpeg download failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!(
                "FFmpeg download failed (HTTP {})",
                resp.status().as_u16()
            ));
        }
        let total = response_content_length(&resp).unwrap_or(0);
        if total > FFMPEG_ZIP_MAX_BYTES {
            return Err("FFmpeg download is too large".into());
        }
        if let Ok(mut p) = progress.lock() {
            *p = (0, total);
        }
        let mut reader = resp.into_body().into_reader();
        let mut hasher = Sha256::new();
        let mut downloaded = 0u64;
        let mut buf = vec![0u8; 256 * 1024];
        loop {
            let n = reader
                .read(&mut buf)
                .map_err(|e| format!("FFmpeg download failed: {e}"))?;
            if n == 0 {
                break;
            }
            downloaded += n as u64;
            if downloaded > FFMPEG_ZIP_MAX_BYTES {
                return Err("FFmpeg download is too large".into());
            }
            hasher.update(&buf[..n]);
            file.write_all(&buf[..n])
                .map_err(|e| format!("could not write FFmpeg download: {e}"))?;
            if let Ok(mut p) = progress.lock() {
                *p = (downloaded, total);
            }
        }
        file.flush()
            .map_err(|e| format!("could not flush FFmpeg download: {e}"))?;
        drop(file);
        let actual_sha = hex_digest(hasher.finalize().as_slice());
        if !actual_sha.eq_ignore_ascii_case(expected_sha) {
            return Err("FFmpeg download checksum mismatch; file removed".into());
        }
        let dest = managed_ffmpeg_path(data_dir);
        extract_ffmpeg_from_zip(&zip_path, &dest)?;
        let mut cmd = std::process::Command::new(&dest);
        cmd.arg("-version")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        let ok = cmd.status().map(|s| s.success()).unwrap_or(false);
        if !ok {
            let _ = std::fs::remove_file(&dest);
            return Err("downloaded FFmpeg could not be started".into());
        }
        Ok(dest)
    })();
    let _ = std::fs::remove_file(&zip_path);
    result
}

fn find_vlc() -> Option<PathBuf> {
    let exe = if cfg!(windows) { "vlc.exe" } else { "vlc" };
    let mut candidates: Vec<PathBuf> = Vec::new();
    if cfg!(windows) {
        for var in ["ProgramFiles", "ProgramFiles(x86)"] {
            if let Some(dir) = std::env::var_os(var) {
                candidates.push(PathBuf::from(&dir).join("VideoLAN").join("VLC").join(exe));
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        candidates.push(PathBuf::from("/Applications/VLC.app/Contents/MacOS/VLC"));
        if let Some(home) = std::env::var_os("HOME") {
            candidates.push(
                PathBuf::from(home)
                    .join("Applications")
                    .join("VLC.app")
                    .join("Contents")
                    .join("MacOS")
                    .join("VLC"),
            );
        }
    }
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            candidates.push(dir.join(exe));
        }
    }
    candidates.into_iter().find(|p| p.is_file())
}

/// Launch VLC on `target` (path or URL), optionally starting at `start_ms`.
fn launch_vlc(vlc: &Path, target: &str, start_ms: u64) -> std::io::Result<()> {
    let mut cmd = std::process::Command::new(vlc);
    if start_ms >= 1500 {
        cmd.arg(format!("--start-time={:.2}", start_ms as f64 / 1000.0));
    }
    cmd.arg(target);
    cmd.spawn().map(|_| ())
}

/// Normalize a pasted oauth_token cookie value (trims whitespace, strips an
/// optional `oauth_token=` prefix and stray line breaks).
fn clean_oauth_token(text: &str) -> String {
    text.trim()
        .trim_start_matches("oauth_token=")
        .chars()
        .filter(|c| !c.is_whitespace() && !c.is_control())
        .collect()
}

/// One row in the Windows-Explorer-style View menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum ViewMode {
    ExtraLarge,
    Large,
    Medium,
    Small,
    List,
    #[default]
    Details,
    Tiles,
    Content,
}

impl ViewMode {
    const ALL: [ViewMode; 8] = [
        ViewMode::ExtraLarge,
        ViewMode::Large,
        ViewMode::Medium,
        ViewMode::Small,
        ViewMode::List,
        ViewMode::Details,
        ViewMode::Tiles,
        ViewMode::Content,
    ];

    fn key(self) -> &'static str {
        match self {
            ViewMode::ExtraLarge => "xl",
            ViewMode::Large => "large",
            ViewMode::Medium => "medium",
            ViewMode::Small => "small",
            ViewMode::List => "list",
            ViewMode::Details => "details",
            ViewMode::Tiles => "tiles",
            ViewMode::Content => "content",
        }
    }

    fn from_key(key: &str) -> ViewMode {
        match key.trim().to_ascii_lowercase().as_str() {
            "xl" | "extra_large" | "extralarge" => ViewMode::ExtraLarge,
            "large" => ViewMode::Large,
            "medium" => ViewMode::Medium,
            "small" => ViewMode::Small,
            "list" => ViewMode::List,
            "details" => ViewMode::Details,
            "tiles" => ViewMode::Tiles,
            "content" => ViewMode::Content,
            _ => ViewMode::Details,
        }
    }

    fn label(self) -> &'static str {
        match self {
            ViewMode::ExtraLarge => "Extra large icons",
            ViewMode::Large => "Large icons",
            ViewMode::Medium => "Medium icons",
            ViewMode::Small => "Small icons",
            ViewMode::List => "List",
            ViewMode::Details => "Details",
            ViewMode::Tiles => "Tiles",
            ViewMode::Content => "Content",
        }
    }

    /// Small glyph shown in the View menu (evokes the Windows View flyout).
    fn glyph(self) -> &'static str {
        match self {
            ViewMode::ExtraLarge => "▣",
            ViewMode::Large => "▢",
            ViewMode::Medium => "▫",
            ViewMode::Small => "▪",
            ViewMode::List => "≣",
            ViewMode::Details => "☰",
            ViewMode::Tiles => "⊞",
            ViewMode::Content => "☷",
        }
    }

    fn is_grid(self) -> bool {
        matches!(
            self,
            ViewMode::ExtraLarge | ViewMode::Large | ViewMode::Medium | ViewMode::Small
        )
    }

    /// Justified-row target height for icon/grid modes.
    fn target_row_height(self) -> f32 {
        match self {
            ViewMode::ExtraLarge => 320.0,
            ViewMode::Large => 240.0,
            ViewMode::Medium => TARGET_ROW_HEIGHT,
            ViewMode::Small => 118.0,
            _ => TARGET_ROW_HEIGHT,
        }
    }
}

fn origin_label(origin: &str) -> &'static str {
    match origin {
        "self" => "Uploaded by you",
        "shared" => "Shared with you",
        "partner" => "Partner library",
        _ => "Google Photos",
    }
}

/// Create the right API client for a stored account credential.
/// `cookies:<path>` selects the legacy web/cookie client.
fn build_google_client(auth_data: &str) -> anyhow::Result<Box<dyn GphotosClient>> {
    let trimmed = auth_data.trim();
    if let Some(path) = trimmed.strip_prefix("cookies:") {
        use lv_google::web_client::WebClient;
        let path = PathBuf::from(path.trim());
        Ok(Box::new(WebClient::new(&path)?))
    } else if trimmed.starts_with("oauth2_") || trimmed.starts_with("oauth2/") {
        // gotohp Embedded Setup / master tokens.
        use lv_google::OauthTokenClient;
        Ok(Box::new(OauthTokenClient::new(trimmed)?))
    } else {
        // Full androidId=... credential string from the Embedded Setup exchange.
        use lv_google::mobile_client::MobileClient;
        Ok(Box::new(MobileClient::new(trimmed)?))
    }
}

fn detail_row(label: &str, value: String) -> impl IntoElement + use<> {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .text_xs()
                .text_color(paint(pal().muted))
                .child(label.to_string()),
        )
        .child(div().text_sm().text_color(paint(pal().text)).child(value))
}

// ---------------------------------------------------------------------------
// Filter / sort model
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum MediaFilter {
    #[default]
    All,
    Videos,
    Photos,
}

impl MediaFilter {
    fn matches(self, is_video: bool) -> bool {
        match self {
            MediaFilter::All => true,
            MediaFilter::Videos => is_video,
            MediaFilter::Photos => !is_video,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
enum ViewScope {
    #[default]
    All,
    Local,
    Account(String),
    /// One Google Photos album: items of `account` whose `collection_key == key`.
    Album {
        account: String,
        key: String,
        title: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum SortMode {
    #[default]
    Newest,
    Oldest,
    NameAsc,
    NameDesc,
    Largest,
    Smallest,
    Longest,
    ResolutionDesc,
    ResolutionAsc,
}

impl SortMode {
    const ALL: [SortMode; 9] = [
        SortMode::Newest,
        SortMode::Oldest,
        SortMode::NameAsc,
        SortMode::NameDesc,
        SortMode::Largest,
        SortMode::Smallest,
        SortMode::Longest,
        SortMode::ResolutionDesc,
        SortMode::ResolutionAsc,
    ];

    fn label(self) -> &'static str {
        match self {
            SortMode::Newest => "Newest first",
            SortMode::Oldest => "Oldest first",
            SortMode::NameAsc => "Name A–Z",
            SortMode::NameDesc => "Name Z–A",
            SortMode::Largest => "Largest first",
            SortMode::Smallest => "Smallest first",
            SortMode::Longest => "Longest videos",
            SortMode::ResolutionDesc => "Highest resolution first",
            SortMode::ResolutionAsc => "Lowest resolution first",
        }
    }
}

#[derive(Debug, Clone, Default)]
struct ViewFilter {
    query: String,
    scope: ViewScope,
    kind: MediaFilter,
    favorites_only: bool,
    archived_only: bool,
    shared_only: bool,
    has_location: bool,
    has_caption: bool,
    /// Optional tag/category filter (stored in the app's SQLite database).
    tag_filter: Option<String>,
    category_filter: Option<String>,
    sort: SortMode,
}

impl ViewFilter {
    /// Match without app-local labels (kept for callers/tests that don't have
    /// the tags map at hand).
    #[allow(dead_code)]
    fn matches(&self, w: &WallItem, q: &str) -> bool {
        self.matches_with_labels(w, q, &[], None)
    }

    fn matches_with_labels(
        &self,
        w: &WallItem,
        q: &str,
        tags: &[String],
        category: Option<&str>,
    ) -> bool {
        if !self.kind.matches(w.is_video()) {
            return false;
        }
        if self.favorites_only && !w.is_favorite() {
            return false;
        }
        if self.archived_only && !w.is_archived() {
            return false;
        }
        if self.shared_only && !w.is_shared_with_me() {
            return false;
        }
        if self.has_location && w.location_name().is_none() {
            return false;
        }
        if self.has_caption && w.caption().is_none() {
            return false;
        }
        if let Some(want) = &self.tag_filter
            && !tags.iter().any(|t| t.eq_ignore_ascii_case(want))
        {
            return false;
        }
        if let Some(want) = &self.category_filter
            && !category.is_some_and(|c| c.eq_ignore_ascii_case(want))
        {
            return false;
        }
        if !q.is_empty() {
            let label_hit = tags.iter().any(|t| t.to_lowercase().contains(q))
                || category.is_some_and(|c| c.to_lowercase().contains(q));
            if !w.matches_query(q) && !label_hit {
                return false;
            }
        }
        true
    }

    fn extra_filter_count(&self) -> usize {
        let mut n = 0;
        if !self.query.trim().is_empty() {
            n += 1;
        }
        if self.kind != MediaFilter::All {
            n += 1;
        }
        for flag in [
            self.favorites_only,
            self.archived_only,
            self.shared_only,
            self.has_location,
            self.has_caption,
            self.tag_filter.is_some(),
            self.category_filter.is_some(),
        ] {
            if flag {
                n += 1;
            }
        }
        n
    }
}

#[derive(Clone)]
enum SidebarPreset {
    All,
    Local,
    Videos,
    Photos,
    Favorites,
    Archived,
}

// ---------------------------------------------------------------------------
// Thumbnail cache
// ---------------------------------------------------------------------------

enum ThumbState {
    Loading,
    Ready(Arc<RenderImage>),
    Failed,
}

// ---------------------------------------------------------------------------
// Viewer state
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LabelKind {
    Tags,
    Category,
}

#[derive(Clone)]
struct LabelEdit {
    kind: LabelKind,
    draft: String,
}

struct ViewerState {
    item_index: usize,
    item_id: i64,
    /// Snapshot of the item that was opened in the viewer. Used as a fallback
    /// when the wall list is re-filtered while the viewer is open, so the
    /// info card and cloud actions always refer to the viewed item itself.
    wall_snapshot: Option<WallItem>,
    zoom: f32,
    still_image: Option<Arc<RenderImage>>,
    still_error: Option<String>,
    video: Option<Arc<VideoSession>>,
    video_frame: Option<Arc<RenderImage>>,
    video_playing: bool,
    /// True after the video reached EOF; pressing Play restarts it.
    video_ended: bool,
    /// True after the user pressed Stop (paused at the start, not EOF).
    video_stopped: bool,
    video_pos_ms: u64,
    video_duration_ms: u64,
    /// Output frame dimensions reported by the player (for the status bar).
    video_width: u32,
    video_height: u32,
    video_volume: f32,
    /// Last non-zero volume so unmuting restores the user's level.
    video_volume_before_mute: f32,
    video_error: Option<String>,
    /// temp file path for downloaded cloud media (deleted on close)
    cloud_temp_path: Option<PathBuf>,
    /// DASH streaming proxy backing a cloud video (dropped on close)
    stream_proxy: Option<StreamProxy>,
    /// two-step confirmation for moving an item to the trash
    trash_armed: bool,
    /// caption draft while editing
    caption_edit: Option<String>,
    /// whether the floating "i" info overlay is visible
    show_info: bool,
    /// transient hint shown in the viewer top bar (e.g. "Opened in VLC")
    toast: Option<String>,
    /// DASH video renditions offered in the quality menu on the seek bar
    qualities: Vec<DashVideoVariant>,
    /// Cached DASH manifest (used to restart the stream at another quality)
    dash_manifest: Option<String>,
    /// Height of the video rendition currently being streamed
    quality_actual: Option<u32>,
    /// Quality target used when preference is "auto" (based on viewer size)
    auto_height: u32,
    /// Whether the seek-bar quality menu is open
    quality_menu_open: bool,
    /// True while playing the downloaded original (higher than DASH max)
    quality_original: bool,
    /// True while the full-resolution original is still downloading in the
    /// background (DASH stream may keep playing until enough bytes arrived).
    original_downloading: bool,
    /// Local HTTP server exposing the growing original file while it downloads
    growing_server: Option<GrowingFileServer>,
    /// `(downloaded_bytes, total_bytes)` of the original download
    download_progress: Option<(u64, u64)>,
    /// True once the original download has completed
    download_done: bool,
    /// Detected container of the downloading original (faststart MP4 vs other)
    original_container: Option<OriginalContainer>,
    /// End offset of the `moov` box for faststart MP4 originals
    original_header_end: u64,
    /// Whether the "keeping current stream" toast was already shown
    original_nonstream_noted: bool,
    /// External subtitle cues loaded for this video (SRT / WebVTT)
    subtitle_cues: Vec<SubtitleCue>,
    /// Whether the subtitle overlay is visible
    subtitle_enabled: bool,
    /// Display name / path of the loaded subtitle file
    subtitle_name: Option<String>,
    subtitle_path: Option<PathBuf>,
    /// IINA-style overlay controls visibility (auto-hides while playing)
    controls_visible: bool,
    /// True while the seek-bar thumb is being dragged with the mouse.
    seek_dragging: bool,
    /// Hovered seek target shown in the time bubble above the seek bar.
    seek_hover_ms: Option<u64>,
    /// Seek target while dragging the thumb (displayed until the seek lands).
    seek_drag_ms: Option<u64>,
    /// Latest seek target sent to the player. Position updates from frames
    /// decoded before the seek are ignored until a frame near this target
    /// arrives, so the thumb/listener never jumps back to the old position.
    pending_seek_ms: Option<u64>,
    /// True while the volume slider is being dragged with the mouse.
    volume_dragging: bool,
    /// Last position (ms) actually sent to the player while dragging, used to
    /// throttle seek commands during a drag.
    seek_drag_sent_ms: Option<u64>,
    /// Inline tag / category editor in the info card (at most one active).
    label_edit: Option<LabelEdit>,
}

const SIDEBAR_ALBUMS_MAX_H: f32 = 220.0;
const SIDEBAR_TAGS_MAX_H: f32 = 220.0;
const SIDEBAR_CATEGORIES_MAX_H: f32 = 160.0;

impl ViewerState {
    fn new(item_index: usize, item_id: i64) -> Self {
        Self {
            item_index,
            item_id,
            wall_snapshot: None,
            zoom: 1.0,
            still_image: None,
            still_error: None,
            video: None,
            video_frame: None,
            video_playing: false,
            video_ended: false,
            video_stopped: false,
            video_pos_ms: 0,
            video_duration_ms: 0,
            video_width: 0,
            video_height: 0,
            video_volume: 1.0,
            video_volume_before_mute: 1.0,
            video_error: None,
            cloud_temp_path: None,
            stream_proxy: None,
            trash_armed: false,
            caption_edit: None,
            show_info: false,
            toast: None,
            qualities: Vec::new(),
            dash_manifest: None,
            quality_actual: None,
            auto_height: 720,
            quality_menu_open: false,
            quality_original: false,
            original_downloading: false,
            growing_server: None,
            download_progress: None,
            download_done: false,
            original_container: None,
            original_header_end: 0,
            original_nonstream_noted: false,
            subtitle_cues: Vec::new(),
            subtitle_enabled: false,
            subtitle_name: None,
            subtitle_path: None,
            controls_visible: true,
            seek_dragging: false,
            seek_hover_ms: None,
            seek_drag_ms: None,
            pending_seek_ms: None,
            volume_dragging: false,
            seek_drag_sent_ms: None,
            label_edit: None,
        }
    }
}

impl Drop for ViewerState {
    fn drop(&mut self) {
        // Make sure the player is stopped before deleting any temp file it
        // might still have open (e.g. when the whole window is closed while
        // the viewer is open).
        if let Some(session) = self.video.take() {
            session.stop();
        }
        if let Some(tmp) = self.cloud_temp_path.take() {
            let _ = std::fs::remove_file(tmp);
        }
    }
}

enum CloudVideoStart {
    Stream {
        proxy: StreamProxy,
        url: String,
        manifest: String,
        variants: Vec<DashVideoVariant>,
    },
    /// Original was chosen: download and play the original directly (streaming
    /// progressively when the container/backend supports it).
    OriginalOnly {
        manifest: Option<String>,
        variants: Vec<DashVideoVariant>,
    },
    Temp {
        path: PathBuf,
    },
}

/// Tabs of the Settings popup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum SettingsTab {
    #[default]
    Appearance,
    Playback,
    Library,
    Storage,
    Accounts,
}

impl SettingsTab {
    const ALL: [SettingsTab; 5] = [
        SettingsTab::Appearance,
        SettingsTab::Playback,
        SettingsTab::Library,
        SettingsTab::Storage,
        SettingsTab::Accounts,
    ];

    fn label(self) -> &'static str {
        match self {
            SettingsTab::Appearance => "Appearance",
            SettingsTab::Playback => "Playback",
            SettingsTab::Library => "Library",
            SettingsTab::Storage => "Storage",
            SettingsTab::Accounts => "Accounts",
        }
    }

    fn glyph(self) -> &'static str {
        match self {
            SettingsTab::Appearance => "◐",
            SettingsTab::Playback => "▶",
            SettingsTab::Library => "▤",
            SettingsTab::Storage => "▥",
            SettingsTab::Accounts => "☁",
        }
    }
}

// ---------------------------------------------------------------------------
// Google account state
// ---------------------------------------------------------------------------

struct AccountState {
    email: String,
    /// Credential string (secret; never displayed).
    auth_data: String,
    client: Option<GpClientHandle>,
    items: Vec<GpItem>,
    albums: Vec<GpAlbum>,
    loading: bool,
    loaded: bool,
    error: Option<String>,
}

#[derive(Default)]
struct AddAccountModal {
    token: String,
    busy: bool,
    error: Option<String>,
}

// ---------------------------------------------------------------------------
// Main application struct
// ---------------------------------------------------------------------------

pub struct LocalViewApp {
    focus_handle: FocusHandle,
    search_focus: FocusHandle,
    token_focus: FocusHandle,
    caption_focus: FocusHandle,
    label_focus: FocusHandle,
    background_focus: FocusHandle,
    scroll_handle: ScrollHandle,
    data_dir: PathBuf,
    settings: AppSettings,
    /// Cached resolved storage paths so settings rendering does no filesystem
    /// I/O on the UI thread every frame.
    cached_temp_dir: PathBuf,
    cached_downloads_dir: PathBuf,

    local_items: Vec<MediaItem>,
    accounts: Vec<AccountState>,
    /// App-local tags & categories keyed by item key (see `wall_item_key`).
    item_tags: HashMap<String, Vec<String>>,
    item_categories: HashMap<String, String>,
    /// Automatic tags per item key: resolution bucket + recurring filename
    /// words shared by enough items in the library. Recomputed whenever the
    /// local or cloud libraries change; not stored in the database.
    auto_tags: HashMap<String, Vec<String>>,
    /// Decoded wall background image (cached from the configured online
    /// source); `None` shows the flat theme background.
    background_image: Option<Arc<RenderImage>>,
    background_loading: bool,
    background_error: Option<String>,
    background_generation: u64,
    /// Draft text for the custom background image URL input in Settings.
    background_url_draft: String,
    // Filtered + sorted view of local + cloud items.
    items: Arc<[WallItem]>,
    // Layout computed from items (only needs MediaItem-like data).
    layout: Arc<WallLayout>,

    filter: ViewFilter,
    view_mode: ViewMode,
    view_menu_open: bool,
    sort_menu_open: bool,
    account_menu_open: bool,
    /// Collapsed state of the scrollable sidebar sections (albums/tags/
    /// categories). Sections start expanded and remember their state while
    /// the app is running.
    albums_collapsed: bool,
    tags_collapsed: bool,
    categories_collapsed: bool,
    /// Right-click context menu for a media item in the wall.
    context_menu: Option<ContextMenuState>,
    add_account: Option<AddAccountModal>,
    add_account_generation: u64,
    /// Settings popup (appearance, playback, library, accounts).
    settings_open: bool,
    settings_tab: SettingsTab,
    /// OS appearance as reported by the window (used by "System" mode).
    system_dark: bool,
    /// Incremented whenever a video stream (re)starts so stale async results
    /// can be discarded.
    stream_generation: u64,
    /// Epoch for auto-clearing the viewer toast.
    toast_epoch: u64,

    /// Detected VLC executable (for "Open in VLC").
    vlc_path: Option<PathBuf>,
    /// Detected FFmpeg executable (optional GPU video decode/scale backend).
    ffmpeg_path: Option<PathBuf>,
    /// True while Settings is downloading the optional FFmpeg dependency.
    ffmpeg_downloading: bool,
    /// `(downloaded_bytes, total_bytes)` of the FFmpeg download.
    ffmpeg_download_progress: (u64, u64),
    /// Last FFmpeg download error, if any.
    ffmpeg_download_error: Option<String>,
    /// Streaming proxies kept alive after handing a video to VLC.
    vlc_handoffs: Vec<StreamProxy>,
    /// Temp files kept alive after handing a video/image to VLC.
    vlc_temp_files: Vec<PathBuf>,
    /// Growing-file proxy servers kept alive after handing a progressive
    /// original download to VLC.
    vlc_growing_handoffs: Vec<GrowingFileServer>,
    /// True when the viewer toggled the window into fullscreen.
    viewer_fullscreen: bool,

    last_wall_width: f32,
    last_viewport_h: f32,
    /// Logical size of the whole window and its DPI scale factor, used to size
    /// decoded video frames to the physical pixels actually displayed.
    last_window_w: f32,
    last_window_h: f32,
    last_scale_factor: f32,
    last_scroll_y: f32,

    thumbs: HashMap<i64, ThumbState>,
    thumb_order: VecDeque<i64>,
    inflight_thumbs: usize,
    selected: HashSet<i64>,

    scanning: bool,
    scan_generation: u64,
    pending_rescan: bool,
    pending_removed_folders: Vec<PathBuf>,
    /// Native filesystem watcher for indexed local folders. Changes trigger
    /// an automatic debounced rescan.
    folder_watcher: Option<notify::RecommendedWatcher>,
    status_text: SharedString,
    status_is_error: bool,

    viewer: Option<ViewerState>,
    _video_pump_active: bool,
}

impl Focusable for LocalViewApp {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Drop for LocalViewApp {
    fn drop(&mut self) {
        // Stop the player and drop the stream/growing proxies first so their
        // server threads release their temp files before cleanup.
        self.viewer = None;
        self.vlc_handoffs.clear();
        self.vlc_growing_handoffs.clear();
        for path in self.vlc_temp_files.drain(..) {
            let _ = std::fs::remove_file(path);
        }
    }
}

impl LocalViewApp {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let data_dir = AppSettings::default_data_dir();
        let settings = AppSettings::load(&data_dir);
        let configured_temp = if settings.temp_dir.trim().is_empty() {
            None
        } else {
            Some(PathBuf::from(settings.temp_dir.trim()))
        };
        cleanup_stale_temp_files(configured_temp.as_deref());
        let focus_handle = cx.focus_handle();
        let search_focus = cx.focus_handle();
        let token_focus = cx.focus_handle();
        let caption_focus = cx.focus_handle();
        let label_focus = cx.focus_handle();
        let background_focus = cx.focus_handle();
        focus_handle.focus(window, cx);
        let background_url_draft = {
            let url = settings.background_url.trim();
            if url.starts_with("http://") || url.starts_with("https://") {
                url.to_string()
            } else {
                String::new()
            }
        };

        let (item_tags, item_categories) = match LibraryDb::open(&AppSettings::db_path(&data_dir)) {
            Ok(db) => (
                db.all_item_tags().unwrap_or_default(),
                db.all_item_categories().unwrap_or_default(),
            ),
            Err(_) => (HashMap::new(), HashMap::new()),
        };

        let accounts: Vec<AccountState> = settings
            .google_accounts
            .iter()
            .map(|a| {
                let needs_reauth = lv_core::is_encrypted_credential(&a.email)
                    || lv_core::is_encrypted_credential(&a.auth_data);
                AccountState {
                    email: a.email.clone(),
                    auth_data: a.auth_data.clone(),
                    client: None,
                    items: Vec::new(),
                    albums: Vec::new(),
                    loading: false,
                    loaded: needs_reauth,
                    error: needs_reauth.then(|| {
                        "Stored account credentials could not be decrypted. Remove and re-add this account."
                            .to_string()
                    }),
                }
            })
            .collect();

        let view_mode = ViewMode::from_key(&settings.view_mode);
        let ffmpeg_path = find_ffmpeg(&data_dir);
        let system_dark = matches!(
            window.appearance(),
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        );
        let mut app = Self {
            focus_handle,
            search_focus,
            token_focus,
            caption_focus,
            label_focus,
            background_focus,
            scroll_handle: ScrollHandle::new(),
            data_dir,
            settings,
            cached_temp_dir: PathBuf::new(),
            cached_downloads_dir: PathBuf::new(),
            local_items: Vec::new(),
            accounts,
            item_tags,
            item_categories,
            auto_tags: HashMap::new(),
            background_image: None,
            background_loading: false,
            background_error: None,
            background_generation: 0,
            background_url_draft,
            items: Arc::from(Vec::new()),
            layout: Arc::new(WallLayout::default()),
            filter: ViewFilter::default(),
            view_mode,
            view_menu_open: false,
            sort_menu_open: false,
            account_menu_open: false,
            albums_collapsed: false,
            tags_collapsed: false,
            categories_collapsed: false,
            context_menu: None,
            add_account: None,
            add_account_generation: 0,
            settings_open: false,
            settings_tab: SettingsTab::default(),
            system_dark,
            stream_generation: 0,
            toast_epoch: 0,
            vlc_path: find_vlc(),
            ffmpeg_path,
            ffmpeg_downloading: false,
            ffmpeg_download_progress: (0, 0),
            ffmpeg_download_error: None,
            vlc_handoffs: Vec::new(),
            vlc_temp_files: Vec::new(),
            vlc_growing_handoffs: Vec::new(),
            viewer_fullscreen: false,
            last_wall_width: 1080.0,
            last_viewport_h: 720.0,
            last_window_w: 1280.0,
            last_window_h: 720.0,
            last_scale_factor: 1.0,
            last_scroll_y: 0.0,
            thumbs: HashMap::new(),
            thumb_order: VecDeque::new(),
            inflight_thumbs: 0,
            selected: HashSet::new(),
            scanning: false,
            scan_generation: 0,
            pending_rescan: false,
            pending_removed_folders: Vec::new(),
            folder_watcher: None,
            status_text: "Ready".into(),
            status_is_error: false,
            viewer: None,
            _video_pump_active: false,
        };

        app.cached_temp_dir = app.temp_dir();
        app.cached_downloads_dir = app.downloads_dir();
        cleanup_stale_temp_files_in(&app.cached_downloads_dir);

        // Persist migrated settings (legacy single-account fields -> accounts).
        let _ = app.settings.save(&app.data_dir);

        app.load_library_and_rescan(cx);
        app.restart_folder_watcher(cx);
        if let Some(active) = app.settings.active_account().map(|a| a.email.clone()) {
            app.ensure_account_loaded(&active, cx);
        }
        app.init_background(cx);
        app
    }

    // ---- Wall background image (fetched online, cached locally) -----------

    fn background_cache_path(&self) -> PathBuf {
        self.data_dir.join("background.cache")
    }

    /// Load the cached background image on startup; fetch it from the network
    /// only when the cache is missing/corrupt.
    fn init_background(&mut self, cx: &mut Context<Self>) {
        let source = self.settings.background_url.trim().to_string();
        if source.is_empty() {
            return;
        }
        let cache = self.background_cache_path();
        let refresh_bing = source.eq_ignore_ascii_case("bing-daily")
            && std::fs::metadata(&cache)
                .and_then(|m| m.modified())
                .map(|t| {
                    let dt: chrono::DateTime<chrono::Local> = t.into();
                    dt.date_naive() != chrono::Local::now().date_naive()
                })
                .unwrap_or(true);
        if cache.is_file() && !refresh_bing {
            self.background_loading = true;
            let generation = self.background_generation;
            cx.spawn(async move |this, cx| {
                let result = cx
                    .background_spawn(async move {
                        let bytes = std::fs::read(&cache)?;
                        let (w, h, rgba) = decode_image_bytes_rgba(&bytes)?;
                        anyhow::Ok((w, h, rgba_to_bgra(rgba)))
                    })
                    .await;
                let _ = this.update(cx, |app, cx| {
                    if app.background_generation != generation {
                        return;
                    }
                    app.background_loading = false;
                    match result {
                        Ok((w, h, bgra)) => {
                            app.set_background_image(w, h, bgra, cx);
                            cx.notify();
                        }
                        Err(_) => {
                            // Corrupt/old cache: fetch a fresh copy.
                            app.fetch_background(source.clone(), cx);
                        }
                    }
                });
            })
            .detach();
        } else {
            self.fetch_background(source, cx);
        }
    }

    fn set_background_image(
        &mut self,
        width: u32,
        height: u32,
        bgra: Vec<u8>,
        cx: &mut Context<Self>,
    ) {
        if let Some(img) = bgra_to_render_image(width, height, bgra) {
            let old = self.background_image.take();
            self.background_image = Some(img);
            if let Some(prev) = old {
                cx.drop_image(prev, None);
            }
        }
    }

    /// Fetch the configured background (Bing daily photo or direct image URL)
    /// on a background thread, cache the bytes locally and decode once.
    fn fetch_background(&mut self, source: String, cx: &mut Context<Self>) {
        let source = source.trim().to_string();
        if source.is_empty() {
            self.clear_background(cx);
            return;
        }
        self.background_generation = self.background_generation.wrapping_add(1);
        let generation = self.background_generation;
        self.background_loading = true;
        self.background_error = None;
        self.status_text = "Fetching background image…".into();
        self.status_is_error = false;
        let cache_path = self.background_cache_path();
        let cache_tmp = cache_path.with_file_name(format!(
            "background.cache.{}.{}.tmp",
            std::process::id(),
            generation
        ));
        let is_bing = source.eq_ignore_ascii_case("bing-daily");
        cx.notify();
        cx.spawn(async move |this, cx| {
            let source_bg = source.clone();
            let cache_tmp_bg = cache_tmp.clone();
            let result = cx
                .background_spawn(async move {
                    let bytes = fetch_background_image_bytes(&source_bg)?;
                    let (w, h, rgba) = decode_image_bytes_rgba(&bytes)
                        .map_err(|e| anyhow::anyhow!("invalid image: {e}"))?;
                    std::fs::write(&cache_tmp_bg, &bytes)
                        .map_err(|e| anyhow::anyhow!("could not cache background: {e}"))?;
                    anyhow::Ok((w, h, rgba_to_bgra(rgba)))
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                if app.background_generation != generation {
                    let _ = std::fs::remove_file(&cache_tmp);
                    return;
                }
                app.background_loading = false;
                match result {
                    Ok((w, h, bgra)) => {
                        let _ = std::fs::remove_file(&cache_path);
                        let _ = std::fs::rename(&cache_tmp, &cache_path);
                        app.set_background_image(w, h, bgra, cx);
                        app.settings.background_url = if is_bing {
                            "bing-daily".to_string()
                        } else {
                            source.clone()
                        };
                        app.background_url_draft = if is_bing {
                            String::new()
                        } else {
                            source.clone()
                        };
                        app.background_error = None;
                        app.save_settings();
                        app.status_text = "Background image updated".into();
                        app.status_is_error = false;
                    }
                    Err(e) => {
                        let _ = std::fs::remove_file(&cache_tmp);
                        let msg = format!("{e}");
                        lv_log::error("app", &format!("background image failed: {msg}"));
                        app.background_error = Some(msg.clone());
                        app.status_text = format!("Background image failed: {msg}").into();
                        app.status_is_error = true;
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn set_bing_background(&mut self, cx: &mut Context<Self>) {
        self.settings.background_url = "bing-daily".to_string();
        self.background_url_draft.clear();
        self.save_settings();
        self.fetch_background("bing-daily".to_string(), cx);
    }

    fn apply_background_url_draft(&mut self, cx: &mut Context<Self>) {
        let url = self.background_url_draft.trim().to_string();
        if url.is_empty() {
            self.status_text = "Enter an image URL (https://…)".into();
            self.status_is_error = false;
            cx.notify();
            return;
        }
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            self.status_text = "Background URL must start with http:// or https://".into();
            self.status_is_error = true;
            cx.notify();
            return;
        }
        self.background_url_draft = url.clone();
        self.fetch_background(url, cx);
    }

    fn clear_background(&mut self, cx: &mut Context<Self>) {
        self.background_generation = self.background_generation.wrapping_add(1);
        self.settings.background_url.clear();
        self.background_url_draft.clear();
        self.save_settings();
        let _ = std::fs::remove_file(self.background_cache_path());
        if let Some(prev) = self.background_image.take() {
            cx.drop_image(prev, None);
        }
        self.background_loading = false;
        self.background_error = None;
        self.status_text = "Background image cleared — using the flat theme background".into();
        self.status_is_error = false;
        cx.notify();
    }

    fn handle_background_url_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();
        let ctrl = event.keystroke.modifiers.control;
        match key {
            "escape" => {
                self.focus_handle.focus(window, cx);
            }
            "enter" | "return" => self.apply_background_url_draft(cx),
            "backspace" => {
                self.background_url_draft.pop();
                cx.notify();
            }
            "v" if ctrl => {
                if let Some(item) = cx.read_from_clipboard()
                    && let Some(text) = item.text()
                {
                    for c in text.chars() {
                        if !c.is_control() && !c.is_whitespace() {
                            self.background_url_draft.push(c);
                        }
                    }
                }
                cx.notify();
            }
            _ => {
                let ctrl_or_alt =
                    event.keystroke.modifiers.control || event.keystroke.modifiers.alt;
                if !ctrl_or_alt && let Some(ch) = event.keystroke.key_char.as_deref() {
                    for c in ch.chars() {
                        if !c.is_control() && !c.is_whitespace() {
                            self.background_url_draft.push(c);
                        }
                    }
                    cx.notify();
                }
            }
        }
        cx.stop_propagation();
    }

    fn set_status(&mut self, msg: impl Into<SharedString>, is_error: bool, cx: &mut Context<Self>) {
        let msg: SharedString = msg.into();
        if is_error {
            lv_log::error("app", &msg);
        }
        self.status_text = msg;
        self.status_is_error = is_error;
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // Settings, theme and playback preferences
    // -----------------------------------------------------------------------

    fn save_settings(&self) {
        let _ = self.settings.save(&self.data_dir);
    }

    /// Folder used for temporary stream buffers / original downloads. Uses the
    /// configured custom folder when set and usable, otherwise the system temp
    /// directory.
    fn temp_dir(&self) -> PathBuf {
        let configured = self.settings.temp_dir.trim();
        if !configured.is_empty() {
            let dir = PathBuf::from(configured);
            if std::fs::create_dir_all(&dir).is_ok() && dir.is_dir() {
                return dir;
            }
        }
        std::env::temp_dir()
    }

    /// Folder used by "Save to Downloads" / "Save selected". Uses the
    /// configured custom folder when set and usable, otherwise OS Downloads.
    fn downloads_dir(&self) -> PathBuf {
        let configured = self.settings.downloads_dir.trim();
        if !configured.is_empty() {
            let dir = PathBuf::from(configured);
            if std::fs::create_dir_all(&dir).is_ok() && dir.is_dir() {
                return dir;
            }
        }
        default_downloads_dir()
    }

    fn set_temp_dir(&mut self, dir: Option<PathBuf>, cx: &mut Context<Self>) {
        let old = self.temp_dir();
        self.settings.temp_dir = dir.map(|p| p.display().to_string()).unwrap_or_default();
        self.save_settings();
        let new = self.temp_dir();
        self.cached_temp_dir = new.clone();
        cleanup_stale_temp_files(Some(&old));
        cleanup_stale_temp_files(Some(&new));
        let msg = if self.settings.temp_dir.is_empty() {
            format!("Temporary files folder reset to {}", new.display())
        } else {
            format!("Temporary files folder: {}", new.display())
        };
        self.status_text = msg.into();
        self.status_is_error = false;
        cx.notify();
    }

    fn pick_temp_dir(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let picked = cx.background_spawn(async move { pick_folder() }).await;
            if let Some(folder) = picked {
                let _ = this.update(cx, |app, cx| app.set_temp_dir(Some(folder), cx));
            }
        })
        .detach();
    }

    fn set_downloads_dir(&mut self, dir: Option<PathBuf>, cx: &mut Context<Self>) {
        self.settings.downloads_dir = dir.map(|p| p.display().to_string()).unwrap_or_default();
        self.save_settings();
        let new = self.downloads_dir();
        self.cached_downloads_dir = new.clone();
        let msg = if self.settings.downloads_dir.is_empty() {
            format!("Downloads folder reset to {}", new.display())
        } else {
            format!("Downloads folder: {}", new.display())
        };
        self.status_text = msg.into();
        self.status_is_error = false;
        cx.notify();
    }

    fn pick_downloads_dir(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let picked = cx.background_spawn(async move { pick_folder() }).await;
            if let Some(folder) = picked {
                let _ = this.update(cx, |app, cx| app.set_downloads_dir(Some(folder), cx));
            }
        })
        .detach();
    }

    fn clean_temp_now(&mut self, cx: &mut Context<Self>) {
        let default_dir = std::env::temp_dir();
        let mut removed = cleanup_stale_temp_files_in(&default_dir);
        let extra_dir = self.temp_dir();
        if extra_dir != default_dir {
            removed += cleanup_stale_temp_files_in(&extra_dir);
        }
        self.status_text = format!("Cleaned {removed} leftover temp file(s)").into();
        self.status_is_error = false;
        cx.notify();
    }

    fn theme_mode(&self) -> ThemeMode {
        ThemeMode::from_key(&self.settings.theme_mode)
    }

    fn theme_family(&self) -> ThemeFamily {
        ThemeFamily::from_key(&self.settings.theme_name)
    }

    /// Whether the effective appearance is dark for the current mode + OS.
    fn effective_dark(&self) -> bool {
        match self.theme_mode() {
            ThemeMode::System => self.system_dark,
            ThemeMode::Light => false,
            ThemeMode::Dark => true,
        }
    }

    fn set_theme_mode(&mut self, mode: ThemeMode, cx: &mut Context<Self>) {
        self.settings.theme_mode = mode.key().to_string();
        self.save_settings();
        cx.notify();
    }

    fn set_theme_family(&mut self, family: ThemeFamily, cx: &mut Context<Self>) {
        self.settings.theme_name = family.key().to_string();
        self.save_settings();
        cx.notify();
    }

    fn set_video_quality_pref(&mut self, value: &str, cx: &mut Context<Self>) {
        self.settings.video_quality = value.to_string();
        self.save_settings();
        cx.notify();
    }

    fn set_gpu_video_pref(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.settings.video_gpu_acceleration = enabled;
        self.save_settings();
        cx.notify();
    }

    fn refresh_ffmpeg(&mut self, cx: &mut Context<Self>) {
        self.ffmpeg_path = find_ffmpeg(&self.data_dir);
        self.ffmpeg_download_error = None;
        cx.notify();
    }

    fn remove_downloaded_ffmpeg(&mut self, cx: &mut Context<Self>) {
        let managed = managed_ffmpeg_path(&self.data_dir);
        let _ = std::fs::remove_file(&managed);
        self.ffmpeg_path = find_ffmpeg(&self.data_dir);
        self.ffmpeg_download_error = None;
        cx.notify();
    }

    fn download_ffmpeg(&mut self, cx: &mut Context<Self>) {
        if self.ffmpeg_downloading {
            return;
        }
        self.ffmpeg_downloading = true;
        self.ffmpeg_download_progress = (0, 0);
        self.ffmpeg_download_error = None;
        cx.notify();
        let data_dir = self.data_dir.clone();
        let progress = Arc::new(Mutex::new((0u64, 0u64)));
        let result_slot: Arc<Mutex<Option<Result<PathBuf, String>>>> = Arc::new(Mutex::new(None));
        let prog_bg = Arc::clone(&progress);
        let res_bg = Arc::clone(&result_slot);
        std::thread::spawn(move || {
            let result = download_and_install_ffmpeg(&data_dir, &prog_bg);
            if let Ok(mut slot) = res_bg.lock() {
                *slot = Some(result);
            }
        });
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_spawn(async {
                    std::thread::sleep(std::time::Duration::from_millis(200));
                })
                .await;
                let prog = progress.lock().map(|p| *p).unwrap_or((0, 0));
                let result = result_slot.lock().ok().and_then(|mut slot| slot.take());
                let keep = this
                    .update(cx, |app, cx| {
                        if !app.ffmpeg_downloading {
                            return false;
                        }
                        app.ffmpeg_download_progress = prog;
                        if let Some(result) = result {
                            app.ffmpeg_downloading = false;
                            match result {
                                Ok(path) => {
                                    app.ffmpeg_path = Some(path);
                                    app.ffmpeg_download_error = None;
                                }
                                Err(err) => {
                                    app.ffmpeg_download_error = Some(err);
                                }
                            }
                            cx.notify();
                            return false;
                        }
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        })
        .detach();
    }

    fn record_search_history(&mut self, query: &str) {
        let cleaned: String = query.trim().chars().take(120).collect();
        if cleaned.is_empty() {
            return;
        }
        self.settings
            .search_history
            .retain(|s| !s.eq_ignore_ascii_case(&cleaned));
        self.settings.search_history.insert(0, cleaned);
        self.settings.search_history.truncate(8);
        self.save_settings();
    }

    fn clear_search_history(&mut self, cx: &mut Context<Self>) {
        self.settings.search_history.clear();
        self.save_settings();
        cx.notify();
    }

    /// True when the user picked "Original" as the default video quality.
    fn wants_original_quality(&self) -> bool {
        self.settings
            .video_quality
            .trim()
            .eq_ignore_ascii_case("original")
    }

    /// Maximum decoded frame size for the full-screen viewer, in physical
    /// pixels (so HiDPI/4K displays get a sharp frame instead of a blurry
    /// 1080p upscale). Capped to the shared-memory frame limit.
    fn video_limits(&self) -> (u32, u32) {
        let scale = self.last_scale_factor.max(1.0);
        let w = ((self.last_window_w * scale).round() as u32).clamp(640, MAX_FRAME_WIDTH);
        let h = ((self.last_window_h * scale).round() as u32).clamp(360, MAX_FRAME_HEIGHT);
        (w, h)
    }

    fn open_settings(&mut self, cx: &mut Context<Self>) {
        self.settings_open = true;
        self.settings_tab = SettingsTab::Appearance;
        self.sort_menu_open = false;
        self.account_menu_open = false;
        self.view_menu_open = false;
        cx.notify();
    }

    fn close_settings(&mut self, cx: &mut Context<Self>) {
        self.settings_open = false;
        cx.notify();
    }

    /// Explicitly chosen streaming resolution (None = Auto).
    fn explicit_quality_height(&self) -> Option<u32> {
        match self.settings.video_quality.trim() {
            "" | "auto" | "Auto" => None,
            s => s.parse::<u32>().ok().filter(|h| *h > 0),
        }
    }

    /// Deterministically choose the best DASH rendition for the viewer size.
    /// Never probes or depends on network throughput.
    fn pick_auto_height(variants: &[DashVideoVariant], target: u32) -> u32 {
        if variants.is_empty() {
            return target;
        }
        variants
            .iter()
            .filter(|v| v.height > 0 && v.height <= target)
            .max_by_key(|v| (v.height, v.bandwidth))
            .map(|v| v.height)
            .or_else(|| {
                variants
                    .iter()
                    .filter(|v| v.height > 0)
                    .min_by_key(|v| v.height)
                    .map(|v| v.height)
            })
            .unwrap_or(target)
    }

    /// Remove a local folder from the settings and the SQLite index.
    fn remove_folder(&mut self, idx: usize, cx: &mut Context<Self>) {
        if idx >= self.settings.folders.len() {
            return;
        }
        let folder = self.settings.folders.remove(idx);
        self.save_settings();
        self.restart_folder_watcher(cx);
        if !self.pending_removed_folders.iter().any(|f| f == &folder) {
            self.pending_removed_folders.push(folder.clone());
        }
        // Invalidate any in-flight scan so its stale rows cannot overwrite
        // the removal; the queued rescan applies pending removals before
        // scanning the remaining folders.
        self.scan_generation = self.scan_generation.wrapping_add(1);
        self.status_text = format!("Removing {} from library…", folder.display()).into();
        self.status_is_error = false;
        if self.scanning {
            self.pending_rescan = true;
        } else {
            self.load_library_and_rescan(cx);
        }
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // Filtering, sorting + layout
    // -----------------------------------------------------------------------

    fn apply_filter(&mut self) {
        let f = &self.filter;
        let q = f.query.trim().to_lowercase();
        let mut out: Vec<WallItem> = Vec::new();

        let include_local = matches!(f.scope, ViewScope::All | ViewScope::Local);
        if include_local {
            for m in &self.local_items {
                let w = WallItem::Local(m.clone());
                let key = local_item_key(&m.path);
                let tags = self.combined_tags(&key);
                let cat = self.item_categories.get(&key).map(String::as_str);
                if f.matches_with_labels(&w, &q, &tags, cat) {
                    out.push(w);
                }
            }
        }
        match &f.scope {
            ViewScope::Local => {}
            ViewScope::Album { account, key, .. } => {
                if let Some(acc) = self
                    .accounts
                    .iter()
                    .find(|a| a.email.eq_ignore_ascii_case(account))
                {
                    for g in &acc.items {
                        if g.collection_key != *key {
                            continue;
                        }
                        let w = WallItem::Cloud {
                            account: acc.email.clone(),
                            item: g.clone(),
                        };
                        let key = cloud_item_key(&acc.email, g.effective_dedup_key());
                        let tags = self.combined_tags(&key);
                        let cat = self.item_categories.get(&key).map(String::as_str);
                        if f.matches_with_labels(&w, &q, &tags, cat) {
                            out.push(w);
                        }
                    }
                }
            }
            ViewScope::Account(email) => {
                if let Some(acc) = self
                    .accounts
                    .iter()
                    .find(|a| a.email.eq_ignore_ascii_case(email))
                {
                    for g in &acc.items {
                        // The mobile library page also returns non-canonical
                        // copies of items for album memberships; only the
                        // canonical entries belong in the main library view.
                        if !g.is_canonical {
                            continue;
                        }
                        let w = WallItem::Cloud {
                            account: acc.email.clone(),
                            item: g.clone(),
                        };
                        let key = cloud_item_key(&acc.email, g.effective_dedup_key());
                        let tags = self.combined_tags(&key);
                        let cat = self.item_categories.get(&key).map(String::as_str);
                        if f.matches_with_labels(&w, &q, &tags, cat) {
                            out.push(w);
                        }
                    }
                }
            }
            ViewScope::All => {
                let mut seen_cloud: HashSet<&str> = HashSet::new();
                for acc in &self.accounts {
                    for g in &acc.items {
                        if !g.is_canonical {
                            continue;
                        }
                        let w = WallItem::Cloud {
                            account: acc.email.clone(),
                            item: g.clone(),
                        };
                        let key = cloud_item_key(&acc.email, g.effective_dedup_key());
                        let tags = self.combined_tags(&key);
                        let cat = self.item_categories.get(&key).map(String::as_str);
                        if f.matches_with_labels(&w, &q, &tags, cat)
                            && seen_cloud.insert(g.media_key.as_str())
                        {
                            out.push(w);
                        }
                    }
                }
            }
        }

        match f.sort {
            SortMode::Newest => out.sort_by_key(|a| std::cmp::Reverse(a.display_date())),
            SortMode::Oldest => out.sort_by_key(|a| a.display_date()),
            SortMode::NameAsc => out.sort_by(|a, b| {
                a.name()
                    .to_lowercase()
                    .cmp(&b.name().to_lowercase())
                    .then_with(|| b.display_date().cmp(&a.display_date()))
            }),
            SortMode::NameDesc => out.sort_by(|a, b| {
                b.name()
                    .to_lowercase()
                    .cmp(&a.name().to_lowercase())
                    .then_with(|| b.display_date().cmp(&a.display_date()))
            }),
            SortMode::Largest => out.sort_by_key(|a| std::cmp::Reverse(a.size_bytes())),
            SortMode::Smallest => out.sort_by_key(|a| a.size_bytes()),
            SortMode::Longest => out.sort_by(|a, b| {
                b.duration_ms()
                    .cmp(&a.duration_ms())
                    .then_with(|| b.display_date().cmp(&a.display_date()))
            }),
            SortMode::ResolutionDesc => out.sort_by(|a, b| {
                b.resolution_pixels()
                    .cmp(&a.resolution_pixels())
                    .then_with(|| b.display_date().cmp(&a.display_date()))
            }),
            SortMode::ResolutionAsc => out.sort_by(|a, b| {
                let (pa, pb) = (a.resolution_pixels(), b.resolution_pixels());
                // Unknown dimensions always sort last, in both directions.
                match (pa == 0, pb == 0) {
                    (true, true) => b.display_date().cmp(&a.display_date()),
                    (true, false) => std::cmp::Ordering::Greater,
                    (false, true) => std::cmp::Ordering::Less,
                    _ => pa
                        .cmp(&pb)
                        .then_with(|| b.display_date().cmp(&a.display_date())),
                }
            }),
        }

        self.items = Arc::from(out);
        // Keep the open viewer's index in sync when the list order changes
        // (the viewer itself resolves its item by stable id).
        if let Some(ref mut v) = self.viewer
            && let Some(pos) = self.items.iter().position(|w| w.id() == v.item_id)
        {
            v.item_index = pos;
        }
        self.recompute_layout(self.last_wall_width);
    }

    /// Distinct tags and categories used by items in the current scope, with
    /// counts, for the sidebar facets.
    #[allow(clippy::type_complexity)]
    fn label_facets(&self) -> (Vec<(String, usize)>, Vec<(String, usize)>) {
        let mut tags: BTreeMap<String, (String, usize)> = BTreeMap::new();
        let mut cats: BTreeMap<String, (String, usize)> = BTreeMap::new();
        let mut keys: Vec<String> = Vec::new();
        let push_cloud = |acc: &AccountState, g: &GpItem, keys: &mut Vec<String>| {
            keys.push(cloud_item_key(&acc.email, g.effective_dedup_key()));
        };
        if matches!(self.filter.scope, ViewScope::All | ViewScope::Local) {
            keys.extend(self.local_items.iter().map(|m| local_item_key(&m.path)));
        }
        match &self.filter.scope {
            ViewScope::Local => {}
            ViewScope::Album { account, key, .. } => {
                if let Some(acc) = self
                    .accounts
                    .iter()
                    .find(|a| a.email.eq_ignore_ascii_case(account))
                {
                    for g in &acc.items {
                        if g.collection_key == *key {
                            push_cloud(acc, g, &mut keys);
                        }
                    }
                }
            }
            ViewScope::Account(email) => {
                if let Some(acc) = self
                    .accounts
                    .iter()
                    .find(|a| a.email.eq_ignore_ascii_case(email))
                {
                    for g in acc.items.iter().filter(|g| g.is_canonical) {
                        push_cloud(acc, g, &mut keys);
                    }
                }
            }
            ViewScope::All => {
                for acc in &self.accounts {
                    for g in acc.items.iter().filter(|g| g.is_canonical) {
                        push_cloud(acc, g, &mut keys);
                    }
                }
            }
        }
        for key in keys {
            for tag in self.combined_tags(&key) {
                let entry = tags
                    .entry(tag.to_lowercase())
                    .or_insert_with(|| (tag.clone(), 0));
                entry.1 += 1;
            }
            if let Some(cat) = self.item_categories.get(&key) {
                let entry = cats
                    .entry(cat.to_lowercase())
                    .or_insert_with(|| (cat.clone(), 0));
                entry.1 += 1;
            }
        }
        (tags.into_values().collect(), cats.into_values().collect())
    }

    /// The wall item currently shown in the viewer, resolved by stable id so
    /// async list refreshes / re-filters cannot point it at another item.
    fn viewer_wall(&self) -> Option<WallItem> {
        let v = self.viewer.as_ref()?;
        self.items
            .iter()
            .find(|w| w.id() == v.item_id)
            .cloned()
            .or_else(|| v.wall_snapshot.clone())
    }

    fn date_sorted(&self) -> bool {
        matches!(self.filter.sort, SortMode::Newest | SortMode::Oldest)
    }

    fn recompute_layout(&mut self, wall_width: f32) {
        let w = wall_width.max(240.0);
        self.last_wall_width = w;
        if !self.view_mode.is_grid() {
            // Row/tile views virtualize themselves; no justified layout needed.
            self.layout = Arc::new(WallLayout::default());
            return;
        }
        let media_items = items_to_media_items(&self.items, self.date_sorted());
        self.layout = Arc::new(compute_wall_layout(
            &media_items,
            w,
            self.view_mode.target_row_height(),
            TILE_GAP,
        ));
    }

    /// Number of columns in the uniform "Tiles" view.
    fn tile_grid_cols(wall_width: f32) -> usize {
        (((wall_width.max(120.0)) + TILES_GAP) / (TILES_W + TILES_GAP))
            .floor()
            .max(1.0) as usize
    }

    fn set_view_mode(&mut self, mode: ViewMode, cx: &mut Context<Self>) {
        self.view_menu_open = false;
        self.sort_menu_open = false;
        self.account_menu_open = false;
        if self.view_mode == mode {
            cx.notify();
            return;
        }
        self.view_mode = mode;
        self.settings.view_mode = mode.key().to_string();
        let _ = self.settings.save(&self.data_dir);
        self.last_scroll_y = 0.0;
        self.scroll_handle.set_offset(point(px(0.0), px(0.0)));
        self.recompute_layout(self.last_wall_width);
        self.schedule_visible_thumbs(cx);
        cx.notify();
    }

    fn after_filter_change(&mut self, cx: &mut Context<Self>) {
        self.last_scroll_y = 0.0;
        self.scroll_handle.set_offset(point(px(0.0), px(0.0)));
        self.apply_filter();
        self.schedule_visible_thumbs(cx);
        cx.notify();
    }

    fn apply_preset(&mut self, preset: SidebarPreset, cx: &mut Context<Self>) {
        let sort = self.filter.sort;
        self.filter = ViewFilter {
            sort,
            ..ViewFilter::default()
        };
        match preset {
            SidebarPreset::All => {}
            SidebarPreset::Local => self.filter.scope = ViewScope::Local,
            SidebarPreset::Videos => self.filter.kind = MediaFilter::Videos,
            SidebarPreset::Photos => self.filter.kind = MediaFilter::Photos,
            SidebarPreset::Favorites => self.filter.favorites_only = true,
            SidebarPreset::Archived => self.filter.archived_only = true,
        }
        self.sort_menu_open = false;
        self.account_menu_open = false;
        self.after_filter_change(cx);
    }

    fn toggle_favorites(&mut self, cx: &mut Context<Self>) {
        self.filter.favorites_only = !self.filter.favorites_only;
        if self.filter.favorites_only {
            self.filter.archived_only = false;
        }
        self.after_filter_change(cx);
    }

    fn toggle_videos(&mut self, cx: &mut Context<Self>) {
        self.filter.kind = if self.filter.kind == MediaFilter::Videos {
            MediaFilter::All
        } else {
            MediaFilter::Videos
        };
        self.after_filter_change(cx);
    }

    fn toggle_photos(&mut self, cx: &mut Context<Self>) {
        self.filter.kind = if self.filter.kind == MediaFilter::Photos {
            MediaFilter::All
        } else {
            MediaFilter::Photos
        };
        self.after_filter_change(cx);
    }

    fn toggle_archived(&mut self, cx: &mut Context<Self>) {
        self.filter.archived_only = !self.filter.archived_only;
        if self.filter.archived_only {
            self.filter.favorites_only = false;
        }
        self.after_filter_change(cx);
    }

    fn toggle_shared(&mut self, cx: &mut Context<Self>) {
        self.filter.shared_only = !self.filter.shared_only;
        self.after_filter_change(cx);
    }

    fn toggle_location(&mut self, cx: &mut Context<Self>) {
        self.filter.has_location = !self.filter.has_location;
        self.after_filter_change(cx);
    }

    fn toggle_caption(&mut self, cx: &mut Context<Self>) {
        self.filter.has_caption = !self.filter.has_caption;
        self.after_filter_change(cx);
    }

    fn reset_filters(&mut self, cx: &mut Context<Self>) {
        let scope = self.filter.scope.clone();
        let sort = self.filter.sort;
        self.filter = ViewFilter {
            scope,
            sort,
            ..ViewFilter::default()
        };
        self.after_filter_change(cx);
    }

    fn set_sort(&mut self, sort: SortMode, cx: &mut Context<Self>) {
        self.sort_menu_open = false;
        if self.filter.sort != sort {
            self.filter.sort = sort;
            self.after_filter_change(cx);
        } else {
            cx.notify();
        }
    }

    // -----------------------------------------------------------------------
    // Thumbnail cache
    // -----------------------------------------------------------------------

    fn insert_thumb(&mut self, item_id: i64, img: Arc<RenderImage>, cx: &mut Context<Self>) {
        if let Some(ThumbState::Ready(old)) = self.thumbs.insert(item_id, ThumbState::Ready(img)) {
            cx.drop_image(old, None);
        }
        self.thumb_order.retain(|&id| id != item_id);
        self.thumb_order.push_back(item_id);

        while self.thumb_order.len() > MAX_CACHED_THUMBS {
            if let Some(evict_id) = self.thumb_order.pop_front()
                && let Some(ThumbState::Ready(old)) = self.thumbs.remove(&evict_id)
            {
                cx.drop_image(old, None);
            }
        }
    }

    // -----------------------------------------------------------------------
    // Local library scan
    // -----------------------------------------------------------------------

    /// Rebuild the native filesystem watcher for the current local folders.
    /// Watcher events are debounced and trigger a library rescan.
    fn restart_folder_watcher(&mut self, cx: &mut Context<Self>) {
        self.folder_watcher = None;
        let folders: Vec<PathBuf> = self
            .settings
            .folders
            .iter()
            .filter(|folder| folder.is_dir())
            .cloned()
            .collect();
        if folders.is_empty() {
            return;
        }
        let (tx, rx) = async_channel::bounded::<()>(1);
        let watcher_result =
            notify::recommended_watcher(move |result: notify::Result<notify::Event>| {
                if let Ok(event) = result
                    && !matches!(event.kind, notify::EventKind::Access(_))
                {
                    let _ = tx.try_send(());
                }
            });
        let Ok(mut watcher) = watcher_result else {
            lv_log::warn("watch", "could not create filesystem watcher");
            return;
        };
        let mut watched = 0usize;
        for folder in folders {
            if watcher.watch(&folder, RecursiveMode::Recursive).is_ok() {
                watched += 1;
            } else {
                lv_log::warn("watch", "could not watch a local folder");
            }
        }
        lv_log::info("watch", &format!("watching {watched} local folder(s)"));
        if watched == 0 {
            return;
        }
        self.folder_watcher = Some(watcher);
        cx.spawn(async move |this, cx| {
            while rx.recv().await.is_ok() {
                // Debounce bursts of events (copying/importing many files).
                cx.background_spawn(async {
                    std::thread::sleep(std::time::Duration::from_millis(600));
                })
                .await;
                while rx.try_recv().is_ok() {}
                lv_log::info("watch", "local folder changed - rescanning");
                let _ = this.update(cx, |app, cx| {
                    app.status_text = "Folder changed - refreshing library.".into();
                    app.status_is_error = false;
                    app.load_library_and_rescan(cx);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn load_library_and_rescan(&mut self, cx: &mut Context<Self>) {
        if self.scanning {
            self.pending_rescan = true;
            return;
        }
        self.scanning = true;
        self.scan_generation = self.scan_generation.wrapping_add(1);
        let generation = self.scan_generation;
        let pending_removals = std::mem::take(&mut self.pending_removed_folders);
        self.thumbs.clear();
        self.thumb_order.clear();
        self.status_text = if self.settings.folders.is_empty() && pending_removals.is_empty() {
            "Add a folder to start browsing".into()
        } else {
            "Scanning library…".into()
        };
        self.status_is_error = false;

        let db_path = AppSettings::db_path(&self.data_dir);
        let folders = self.settings.folders.clone();

        cx.spawn(async move |this, cx| {
            // Step 1: load existing DB rows immediately.
            let initial_local: Vec<MediaItem> = cx
                .background_spawn({
                    let db_path = db_path.clone();
                    async move {
                        LibraryDb::open(&db_path)
                            .and_then(|db| db.list_all())
                            .unwrap_or_default()
                    }
                })
                .await;

            let _ = this.update(cx, |app, cx| {
                if app.scan_generation != generation {
                    return;
                }
                app.local_items = initial_local;
                app.recompute_auto_tags();
                app.apply_filter();
                app.schedule_visible_thumbs(cx);
                cx.notify();
            });

            if folders.is_empty() && pending_removals.is_empty() {
                let _ = this.update(cx, |app, cx| {
                    if app.scan_generation != generation {
                        app.scanning = false;
                        if app.pending_rescan {
                            app.pending_rescan = false;
                            app.load_library_and_rescan(cx);
                        }
                        cx.notify();
                        return;
                    }
                    app.scanning = false;
                    if app.status_text.starts_with("Scanning") {
                        app.status_text = "Add a folder to start browsing".into();
                    }
                    if app.pending_rescan {
                        app.pending_rescan = false;
                        app.load_library_and_rescan(cx);
                    }
                    cx.notify();
                });
                return;
            }

            // Step 2: reconcile disk.
            let (updated_local, summary_msg) = cx
                .background_spawn({
                    let db_path = db_path.clone();
                    async move {
                        let Ok(mut db) = LibraryDb::open(&db_path) else {
                            return (Vec::new(), "Failed to open SQLite index".to_string());
                        };
                        for removed_root in &pending_removals {
                            let _ = db.remove_folder(removed_root);
                        }
                        let mut added = 0usize;
                        let mut updated = 0usize;
                        let mut removed = 0usize;
                        let mut unavailable: Vec<String> = Vec::new();
                        for folder in &folders {
                            // A disconnected drive / unavailable network share
                            // must not wipe the rows already indexed for it:
                            // skip the sync and keep the existing library entries.
                            if !folder.exists() {
                                unavailable.push(folder.display().to_string());
                                continue;
                            }
                            let (scanned, complete) = lv_core::scan_folder_checked(folder);
                            if !complete {
                                unavailable.push(folder.display().to_string());
                                continue;
                            }
                            if let Ok(stats) = db.sync_folder(folder, &scanned) {
                                added += stats.added;
                                updated += stats.updated;
                                removed += stats.removed;
                            }
                        }
                        let items = db.list_all().unwrap_or_default();
                        let mut msg = format!(
                            "{} local items ({added} added, {updated} updated, {removed} removed)",
                            items.len()
                        );
                        if !unavailable.is_empty() {
                            msg.push_str(&format!(
                                " · unavailable folder(s): {}",
                                unavailable.join(", ")
                            ));
                        }
                        (items, msg)
                    }
                })
                .await;

            let _ = this.update(cx, |app, cx| {
                if app.scan_generation != generation {
                    app.scanning = false;
                    if app.pending_rescan {
                        app.pending_rescan = false;
                        app.load_library_and_rescan(cx);
                    }
                    cx.notify();
                    return;
                }
                app.local_items = updated_local;
                app.recompute_auto_tags();
                app.apply_filter();
                app.scanning = false;
                app.status_text = summary_msg.into();
                app.status_is_error = false;
                if app.pending_rescan {
                    app.pending_rescan = false;
                    app.load_library_and_rescan(cx);
                }
                app.schedule_visible_thumbs(cx);
                cx.notify();
            });

            let still_current = this
                .update(cx, |app, _| app.scan_generation == generation)
                .unwrap_or(false);
            if !still_current {
                return;
            }

            // Step 3: backfill EXIF.
            let exif_updated = cx
                .background_spawn(async move {
                    let Ok(db) = LibraryDb::open(&db_path) else {
                        return None;
                    };
                    let mut did_any = false;
                    for _ in 0..50 {
                        let pending = db.list_unchecked_metadata(200).unwrap_or_default();
                        if pending.is_empty() {
                            break;
                        }
                        did_any = true;
                        for (id, path) in pending {
                            let meta = read_exif_date_and_dims(&path);
                            let _ = db.update_metadata(id, meta.exif_date, meta.width, meta.height);
                        }
                    }
                    if !did_any {
                        return None;
                    }
                    db.list_all().ok()
                })
                .await;

            if let Some(local_items) = exif_updated {
                let _ = this.update(cx, |app, cx| {
                    if app.scan_generation != generation {
                        return;
                    }
                    app.local_items = local_items;
                    app.recompute_auto_tags();
                    app.apply_filter();
                    app.schedule_visible_thumbs(cx);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    // -----------------------------------------------------------------------
    // Google Photos accounts
    // -----------------------------------------------------------------------

    fn account_index(&self, email: &str) -> Option<usize> {
        self.accounts
            .iter()
            .position(|a| a.email.eq_ignore_ascii_case(email))
    }

    fn account_client(&self, email: &str) -> Option<GpClientHandle> {
        self.account_index(email)
            .and_then(|i| self.accounts[i].client.clone())
    }

    /// Load the account's library once (or retry after an error). Does nothing
    /// if the account is already loaded or currently loading.
    fn ensure_account_loaded(&mut self, email: &str, cx: &mut Context<Self>) {
        let Some(idx) = self.account_index(email) else {
            return;
        };
        if self.accounts[idx].loading || self.accounts[idx].loaded {
            return;
        }
        let email = self.accounts[idx].email.clone();
        let auth_data = self.accounts[idx].auth_data.clone();
        self.accounts[idx].loading = true;
        self.accounts[idx].error = None;
        self.set_status(format!("Loading {email}…"), false, cx);

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let mut client = build_google_client(&auth_data)?;
                    let items = client.list_all()?;
                    // Albums come from the same library page; a failure here
                    // should never block the library itself.
                    let albums = client.list_albums().unwrap_or_default();
                    let handle: GpClientHandle = Arc::new(Mutex::new(client));
                    anyhow::Ok((items, albums, handle))
                })
                .await;

            let _ = this.update(cx, |app, cx| {
                let Some(idx) = app.account_index(&email) else {
                    return;
                };
                app.accounts[idx].loading = false;
                match result {
                    Ok((items, albums, client)) => {
                        let count = items.iter().filter(|i| i.is_canonical).count();
                        app.accounts[idx].client = Some(client);
                        app.accounts[idx].items = items;
                        app.accounts[idx].albums = albums;
                        app.accounts[idx].loaded = true;
                        app.accounts[idx].error = None;
                        app.recompute_auto_tags();
                        // Allow previously failed thumbnails to be retried.
                        app.thumbs
                            .retain(|_, state| !matches!(state, ThumbState::Failed));
                        app.status_text = format!("{email}: {count} Google Photos items").into();
                        app.status_is_error = false;
                        app.apply_filter();
                        app.schedule_visible_thumbs(cx);
                    }
                    Err(e) => {
                        let msg = format!("{e}");
                        lv_log::error("api", &format!("library load failed: {msg}"));
                        app.accounts[idx].error = Some(msg.clone());
                        app.status_text = format!("Google Photos error: {msg}").into();
                        app.status_is_error = true;
                        app.apply_filter();
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn open_album(&mut self, account: String, key: String, title: String, cx: &mut Context<Self>) {
        self.ensure_account_loaded(&account, cx);
        let sort = self.filter.sort;
        self.filter = ViewFilter {
            scope: ViewScope::Album {
                account,
                key,
                title,
            },
            sort,
            ..ViewFilter::default()
        };
        self.add_account = None;
        self.settings_open = false;
        self.view_menu_open = false;
        self.sort_menu_open = false;
        self.account_menu_open = false;
        self.after_filter_change(cx);
    }

    fn switch_account(&mut self, email: &str, cx: &mut Context<Self>) {
        let Some(idx) = self.account_index(email) else {
            return;
        };
        let email = self.accounts[idx].email.clone();
        if self.settings.set_active_google_account(&email) {
            let _ = self.settings.save(&self.data_dir);
        }
        self.filter.scope = ViewScope::Account(email.clone());
        self.account_menu_open = false;
        self.sort_menu_open = false;
        self.last_scroll_y = 0.0;
        self.scroll_handle.set_offset(point(px(0.0), px(0.0)));
        self.ensure_account_loaded(&email, cx);
        self.apply_filter();
        self.schedule_visible_thumbs(cx);
        cx.notify();
    }

    fn refresh_active_account(&mut self, cx: &mut Context<Self>) {
        let email = self.settings.active_google_account.clone();
        if email.is_empty() {
            return;
        }
        let Some(idx) = self.account_index(&email) else {
            return;
        };
        if self.accounts[idx].loading {
            return;
        }
        self.accounts[idx].loaded = false;
        self.account_menu_open = false;
        self.ensure_account_loaded(&email, cx);
    }

    fn refresh_account_by_email(&mut self, email: &str, cx: &mut Context<Self>) {
        let Some(idx) = self.account_index(email) else {
            return;
        };
        if self.accounts[idx].loading {
            return;
        }
        self.accounts[idx].loaded = false;
        self.ensure_account_loaded(email, cx);
    }

    fn remove_account(&mut self, email: &str, cx: &mut Context<Self>) {
        if !self.settings.remove_google_account(email) {
            return;
        }
        let _ = self.settings.save(&self.data_dir);
        self.accounts
            .retain(|a| !a.email.eq_ignore_ascii_case(email));
        if matches!(&self.filter.scope, ViewScope::Account(e) if e.eq_ignore_ascii_case(email))
            || matches!(&self.filter.scope, ViewScope::Album { account, .. } if account.eq_ignore_ascii_case(email))
        {
            self.filter.scope = ViewScope::All;
        }
        self.status_text = format!("Removed {email}").into();
        self.status_is_error = false;
        let next_active = self.settings.active_google_account.clone();
        self.apply_filter();
        self.schedule_visible_thumbs(cx);
        if !next_active.is_empty() {
            self.ensure_account_loaded(&next_active, cx);
        }
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // Add-account modal (gotohp Embedded Setup login flow)
    // -----------------------------------------------------------------------

    fn open_add_account(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.add_account = Some(AddAccountModal::default());
        self.account_menu_open = false;
        self.sort_menu_open = false;
        self.token_focus.focus(window, cx);
        cx.notify();
    }

    fn close_add_account(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.add_account_generation = self.add_account_generation.wrapping_add(1);
        if let Some(mut modal) = self.add_account.take() {
            modal.token.clear();
        }
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    fn open_embedded_setup() {
        let _ = open_in_default_app(Path::new(EMBEDDED_SETUP_URL));
    }

    fn paste_token_from_clipboard(&mut self, cx: &mut Context<Self>) {
        let Some(modal) = self.add_account.as_mut() else {
            return;
        };
        if modal.busy {
            return;
        }
        if let Some(item) = cx.read_from_clipboard()
            && let Some(text) = item.text()
        {
            let cleaned = clean_oauth_token(&text);
            if cleaned.is_empty() {
                modal.error =
                    Some("Clipboard is empty — copy the oauth_token cookie value first".into());
            } else {
                modal.token = cleaned;
                modal.error = None;
            }
        }
        cx.notify();
    }

    fn handle_token_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.add_account.is_none() {
            return;
        }
        let key = event.keystroke.key.as_str();
        let ctrl = event.keystroke.modifiers.control;
        match key {
            "escape" => {
                self.close_add_account(window, cx);
            }
            "enter" | "return" => {
                self.submit_add_account(cx);
            }
            "backspace" => {
                if let Some(modal) = self.add_account.as_mut()
                    && !modal.busy
                    && modal.token.pop().is_some()
                {
                    modal.error = None;
                }
            }
            "v" if ctrl => {
                self.paste_token_from_clipboard(cx);
            }
            _ => {
                let ctrl_or_alt =
                    event.keystroke.modifiers.control || event.keystroke.modifiers.alt;
                if !ctrl_or_alt
                    && let Some(ch) = event.keystroke.key_char.as_deref()
                    && let Some(modal) = self.add_account.as_mut()
                    && !modal.busy
                {
                    for c in ch.chars() {
                        if !c.is_control() && !c.is_whitespace() {
                            modal.token.push(c);
                        }
                    }
                    modal.error = None;
                }
            }
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn submit_add_account(&mut self, cx: &mut Context<Self>) {
        let Some(modal) = self.add_account.as_mut() else {
            return;
        };
        if modal.busy {
            return;
        }
        let token = modal.token.trim().to_string();
        if token.len() < 16 {
            modal.error =
                Some("Paste the oauth_token cookie value from the Google sign-in page".into());
            cx.notify();
            return;
        }
        modal.busy = true;
        modal.error = None;
        // The web token is single-use: drop our copy as soon as the exchange starts.
        modal.token.clear();
        self.add_account_generation = self.add_account_generation.wrapping_add(1);
        let generation = self.add_account_generation;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(
                    async move { lv_google::add_google_account_from_oauth_token(&token) },
                )
                .await;

            let _ = this.update(cx, |app, cx| {
                if app.add_account.is_none() || app.add_account_generation != generation {
                    return;
                }
                match result {
                    Ok((email, credential)) => {
                        app.settings.add_google_account(&email, &credential);
                        app.settings.set_active_google_account(&email);
                        let _ = app.settings.save(&app.data_dir);
                        if let Some(idx) = app.account_index(&email) {
                            app.accounts[idx].auth_data = credential;
                            app.accounts[idx].client = None;
                            app.accounts[idx].items.clear();
                            app.accounts[idx].albums.clear();
                            app.accounts[idx].loaded = false;
                            app.accounts[idx].loading = false;
                            app.accounts[idx].error = None;
                            app.recompute_auto_tags();
                        } else {
                            app.accounts.push(AccountState {
                                email: email.clone(),
                                auth_data: credential,
                                client: None,
                                items: Vec::new(),
                                albums: Vec::new(),
                                loading: false,
                                loaded: false,
                                error: None,
                            });
                        }
                        app.add_account = None;
                        app.filter.scope = ViewScope::Account(email.clone());
                        app.status_text = format!("Added Google account {email}").into();
                        app.status_is_error = false;
                        app.ensure_account_loaded(&email, cx);
                        app.apply_filter();
                        app.schedule_visible_thumbs(cx);
                    }
                    Err(e) => {
                        if let Some(m) = app.add_account.as_mut() {
                            m.busy = false;
                            m.error = Some(format!("{e}"));
                        }
                        app.status_text = "Google sign-in failed".into();
                        app.status_is_error = true;
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    // -----------------------------------------------------------------------
    // Thumbnail scheduling
    // -----------------------------------------------------------------------

    /// `(item_index, item_id)` pairs currently visible (plus overscan) for the
    /// active view mode. Used for thumbnail scheduling.
    fn visible_entries(
        &self,
        wall_width: f32,
        scroll_y: f32,
        viewport_h: f32,
        overscan: f32,
    ) -> Vec<(usize, i64)> {
        let n = self.items.len();
        if n == 0 {
            return Vec::new();
        }
        match self.view_mode {
            ViewMode::ExtraLarge | ViewMode::Large | ViewMode::Medium | ViewMode::Small => self
                .layout
                .visible_tile_indices(scroll_y, viewport_h, overscan)
                .into_iter()
                .filter_map(|ti| self.layout.tiles.get(ti))
                .map(|t| (t.item_index, t.item_id))
                .collect(),
            ViewMode::Tiles => {
                let cols = Self::tile_grid_cols(wall_width);
                let row_h = TILES_H + TILES_TEXT_H + TILES_GAP;
                let first_row = ((scroll_y - overscan).max(0.0) / row_h).floor() as usize;
                let last_row = ((scroll_y + viewport_h + overscan) / row_h).ceil() as usize;
                let mut out = Vec::new();
                for row in first_row..=last_row {
                    for c in 0..cols {
                        let idx = row * cols + c;
                        if idx >= n {
                            break;
                        }
                        out.push((idx, self.items[idx].id()));
                    }
                }
                out
            }
            ViewMode::List | ViewMode::Details => {
                let row_h = if self.view_mode == ViewMode::List {
                    LIST_ROW_H
                } else {
                    DETAILS_ROW_H
                };
                let first = ((scroll_y - overscan).max(0.0) / row_h).floor() as usize;
                let last = ((scroll_y + viewport_h + overscan) / row_h).ceil() as usize;
                (first..=last.min(n.saturating_sub(1)))
                    .filter(|&i| i < n)
                    .map(|i| (i, self.items[i].id()))
                    .collect()
            }
            ViewMode::Content => {
                let row_h = CONTENT_ROW_H + CONTENT_GAP;
                let first = ((scroll_y - overscan).max(0.0) / row_h).floor() as usize;
                let last = ((scroll_y + viewport_h + overscan) / row_h).ceil() as usize;
                (first..=last.min(n.saturating_sub(1)))
                    .filter(|&i| i < n)
                    .map(|i| (i, self.items[i].id()))
                    .collect()
            }
        }
    }

    fn schedule_visible_thumbs(&mut self, cx: &mut Context<Self>) {
        if self.inflight_thumbs >= MAX_INFLIGHT_THUMBS {
            return;
        }
        let visible = self.visible_entries(
            self.last_wall_width,
            self.last_scroll_y,
            self.last_viewport_h,
            320.0,
        );

        for (item_index, item_id) in visible {
            if self.inflight_thumbs >= MAX_INFLIGHT_THUMBS {
                break;
            }
            if self.thumbs.contains_key(&item_id) {
                continue;
            }
            let Some(wall_item) = self.items.get(item_index).cloned() else {
                continue;
            };

            match wall_item {
                WallItem::Local(m) => {
                    self.thumbs.insert(item_id, ThumbState::Loading);
                    self.inflight_thumbs += 1;
                    let path = m.path.clone();
                    cx.spawn(async move |this, cx| {
                        let frame = cx
                            .background_spawn(async move { extract_thumbnail(&path, 384).ok() })
                            .await;
                        let _ = this.update(cx, |app, cx| {
                            app.inflight_thumbs = app.inflight_thumbs.saturating_sub(1);
                            if let Some(bmp) = frame {
                                if let Some(img) =
                                    bgra_to_render_image(bmp.width, bmp.height, bmp.bgra)
                                {
                                    app.insert_thumb(item_id, img, cx);
                                } else {
                                    app.thumbs.insert(item_id, ThumbState::Failed);
                                }
                            } else {
                                app.thumbs.insert(item_id, ThumbState::Failed);
                            }
                            app.schedule_visible_thumbs(cx);
                            cx.notify();
                        });
                    })
                    .detach();
                }
                WallItem::Cloud { account, item: gp } => {
                    let Some(client) = self.account_client(&account) else {
                        self.thumbs.insert(item_id, ThumbState::Failed);
                        continue;
                    };
                    self.thumbs.insert(item_id, ThumbState::Loading);
                    self.inflight_thumbs += 1;
                    cx.spawn(async move |this, cx| {
                        let result = cx
                            .background_spawn(async move {
                                let bytes = if gp.thumb_needs_auth() {
                                    let mut guard = client.lock().map_err(|_| {
                                        anyhow::anyhow!("Google Photos client lock poisoned")
                                    })?;
                                    guard.get_thumbnail(&gp.media_key, 384, 384)?
                                } else {
                                    fetch_url_bytes(&gp.thumbnail_url())?
                                };
                                let (w, h, rgba) = decode_image_bytes_rgba(&bytes)?;
                                let frame = lv_platform::resize_bitmap_frame(
                                    lv_platform::BitmapFrame {
                                        width: w,
                                        height: h,
                                        bgra: rgba_to_bgra(rgba),
                                    },
                                    384,
                                )?;
                                anyhow::Ok((frame.width, frame.height, frame.bgra))
                            })
                            .await;
                        let _ = this.update(cx, |app, cx| {
                            app.inflight_thumbs = app.inflight_thumbs.saturating_sub(1);
                            match result {
                                Ok((w, h, bgra)) => {
                                    if let Some(img) = bgra_to_render_image(w, h, bgra) {
                                        app.insert_thumb(item_id, img, cx);
                                    } else {
                                        app.thumbs.insert(item_id, ThumbState::Failed);
                                    }
                                }
                                Err(_) => {
                                    app.thumbs.insert(item_id, ThumbState::Failed);
                                }
                            }
                            app.schedule_visible_thumbs(cx);
                            cx.notify();
                        });
                    })
                    .detach();
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // Add local folder
    // -----------------------------------------------------------------------

    fn add_folder(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let picked = cx.background_spawn(async move { pick_folder() }).await;
            if let Some(folder) = picked {
                let _ = this.update(cx, |app, cx| {
                    if app.settings.add_folder(folder) {
                        let _ = app.settings.save(&app.data_dir);
                    }
                    app.restart_folder_watcher(cx);
                    app.load_library_and_rescan(cx);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    // -----------------------------------------------------------------------
    // Viewer
    // -----------------------------------------------------------------------

    fn open_viewer(&mut self, item_index: usize, cx: &mut Context<Self>) {
        let Some(wall_item) = self.items.get(item_index).cloned() else {
            return;
        };
        let active_query = self.filter.query.clone();
        self.record_search_history(&active_query);
        self.stream_generation += 1;
        self.close_viewer_only(cx);

        match wall_item {
            WallItem::Local(item) => {
                self.open_local_viewer(item_index, item.clone(), cx);
            }
            WallItem::Cloud { account, item } => {
                self.open_cloud_viewer(item_index, account, item, cx);
            }
        }
        cx.notify();
    }

    fn open_local_viewer(&mut self, item_index: usize, item: MediaItem, cx: &mut Context<Self>) {
        let item_id = item.id;
        let snapshot = WallItem::Local(item.clone());
        match item.kind {
            MediaKind::Image => {
                let mut v = ViewerState::new(item_index, item_id);
                v.wall_snapshot = Some(snapshot);
                self.viewer = Some(v);

                let path = item.path.clone();
                let is_heic = lv_core::media::is_heic_like(&path);
                cx.spawn(async move |this, cx| {
                    let result = cx
                        .background_spawn(async move {
                            if is_heic {
                                extract_thumbnail(&path, 1600)
                                    .map(|bmp| (bmp.width, bmp.height, bmp.bgra))
                                    .map_err(|_| {
                                        "HEIC codec not installed. Use Open in default app."
                                            .to_string()
                                    })
                            } else {
                                decode_image_path_rgba(&path)
                                    .map(|(w, h, rgba)| (w, h, rgba_to_bgra(rgba)))
                                    .map_err(|e| format!("Failed to decode image: {e}"))
                            }
                        })
                        .await;

                    let _ = this.update(cx, |app, cx| {
                        if let Some(ref mut v) = app.viewer
                            && v.item_id == item_id
                        {
                            let old = v.still_image.take();
                            match result {
                                Ok((w, h, bgra)) => {
                                    v.still_image = bgra_to_render_image(w, h, bgra);
                                }
                                Err(err) => {
                                    v.still_error = Some(err);
                                }
                            }
                            if let Some(prev) = old {
                                cx.drop_image(prev, None);
                            }
                            cx.notify();
                        }
                    });
                })
                .detach();
            }
            MediaKind::Video => {
                let (max_w, max_h) = self.video_limits();
                self.spawn_video_session(item_index, item_id, &item.path, max_w, max_h, cx);
                if let Some(v) = self.viewer.as_mut() {
                    v.wall_snapshot = Some(snapshot);
                }
                // Auto-load sidecar subtitles (<video name>.srt / .vtt).
                if let Some((sub_path, cues)) = sidecar_subtitles_for(&item.path)
                    && let Some(v) = self.viewer.as_mut()
                {
                    v.subtitle_name = sub_path
                        .file_name()
                        .map(|s| s.to_string_lossy().to_string());
                    v.subtitle_path = Some(sub_path);
                    v.subtitle_cues = cues;
                    v.subtitle_enabled = true;
                }
            }
        }
    }

    fn open_cloud_viewer(
        &mut self,
        item_index: usize,
        account: String,
        gp: GpItem,
        cx: &mut Context<Self>,
    ) {
        let (max_w, max_h) = self.video_limits();
        let client = self.account_client(&account);
        let item_id = gp.stable_id();
        let snapshot = WallItem::Cloud {
            account: account.clone(),
            item: gp.clone(),
        };

        if gp.is_video {
            let duration_ms = gp.video_duration_ms.unwrap_or(0);
            // Prefer 1080p on normal desktop windows (its DASH rendition starts
            // instantly); smaller windows fall back to 720p/480p.
            let auto_target = if max_h >= 680 {
                1080
            } else if max_h >= 480 {
                720
            } else {
                480
            };
            let prefer_original = self.wants_original_quality();
            let temp_root = self.temp_dir();
            let explicit_target = if prefer_original {
                None
            } else {
                self.explicit_quality_height()
            };
            self.stream_generation += 1;
            let generation = self.stream_generation;
            let mut v = ViewerState::new(item_index, item_id);
            v.wall_snapshot = Some(snapshot.clone());
            v.video_duration_ms = duration_ms;
            v.auto_height = auto_target;
            v.video_error = Some(if prefer_original {
                "Downloading original...".to_string()
            } else {
                "Preparing stream...".to_string()
            });
            self.viewer = Some(v);

            // DASH streaming via the mobile API (quality chosen by the saved
            // preference); fall back to a temp download when the manifest is
            // unavailable (e.g. web-cookie accounts or capped videos).
            cx.spawn(async move |this, cx| {
                let result: anyhow::Result<CloudVideoStart> = cx
                    .background_spawn(async move {
                        // 1) DASH streaming via the mobile API.
                        if let Some(handle) = client.clone() {
                            let mut manifest_res = {
                                let mut guard = handle.lock().map_err(|_| {
                                    anyhow::anyhow!("Google Photos client lock poisoned")
                                })?;
                                guard.get_dash_manifest(&gp.media_key)
                            };
                            // One retry for transient network hiccups. A video
                            // without a stream (HTTP 404, still processing) fails
                            // fast and goes straight to the original fallback.
                            if let Err(e) = &manifest_res
                                && !e.to_string().contains("HTTP 404") {
                                    std::thread::sleep(std::time::Duration::from_millis(250));
                                    if let Ok(mut guard) = handle.lock() {
                                        manifest_res = guard.get_dash_manifest(&gp.media_key);
                                    }
                                }
                            match manifest_res {
                                Ok(manifest) => {
                                    let variants =
                                        dash_video_variants(&manifest).unwrap_or_default();
                                    if prefer_original {
                                        // Respect the explicit Original preference:
                                        // stream/download the original directly
                                        // instead of starting a 1080p preview.
                                        return Ok(CloudVideoStart::OriginalOnly {
                                            manifest: Some(manifest),
                                            variants,
                                        });
                                    }
                                    let run_target = explicit_target.unwrap_or_else(|| {
                                        Self::pick_auto_height(&variants, auto_target)
                                    });
                                    let mut last_err = None;
                                    for attempt in 0..2 {
                                        match StreamProxy::start_dash_in(
                                            &manifest,
                                            run_target,
                                            Some(&temp_root),
                                        ) {
                                            Ok(proxy) => {
                                                let url = proxy.url();
                                                return Ok(CloudVideoStart::Stream {
                                                    proxy,
                                                    url,
                                                    manifest,
                                                    variants,
                                                });
                                            }
                                            Err(e) => {
                                                last_err = Some(e);
                                                if attempt == 0 {
                                                    std::thread::sleep(
                                                        std::time::Duration::from_millis(250),
                                                    );
                                                }
                                            }
                                        }
                                    }
                                    // The stream exists but could not be started:
                                    // report it instead of silently downloading a
                                    // possibly multi-GB original.
                                    return Err(anyhow::anyhow!(
                                        "Could not start the stream: {}",
                                        last_err.unwrap_or_else(|| anyhow::anyhow!(
                                            "stream start failed"
                                        ))
                                    ));
                                }
                                Err(e) => {
                                    // No stream (HTTP 404/403) means Google Photos
                                    // has not produced one for this item yet: fall
                                    // through to the original-file fallback below.
                                    // Network/server errors are reported instead of
                                    // launching a possibly multi-GB download.
                                    let msg = e.to_string();
                                    let no_stream = msg.contains("HTTP 404")
                                        || msg.contains("HTTP 403")
                                        || msg.contains("HTTP 400");
                                    if !no_stream {
                                        return Err(anyhow::anyhow!(
                                            "Could not load the video stream: {e}"
                                        ));
                                    }
                                }
                            }
                        }
                        // 2) Fallback: download the original file to a temp path
                        // (keeping the real extension so the player/VLC know the
                        // container, e.g. webm for still-processing uploads).
                        let ext: String = gp
                            .extension()
                            .map(|e| {
                                e.chars()
                                    .filter(|c| c.is_ascii_alphanumeric())
                                    .take(8)
                                    .collect::<String>()
                            })
                            .filter(|e| !e.is_empty())
                            .unwrap_or_else(|| if gp.is_video { "mp4".into() } else { "jpg".into() });
                        let temp_path = create_private_temp_file(
                            &temp_root,
                            "localview_cloud_video_",
                            &ext,
                        )
                        .map_err(|e| anyhow::anyhow!("could not create temp video file: {e}"))?;
                        match download_cloud_to_file(&gp, &temp_path, &client) {
                            Ok(()) => Ok(CloudVideoStart::Temp { path: temp_path }),
                            Err(e) => {
                                let _ = std::fs::remove_file(&temp_path);
                                Err(e)
                            }
                        }
                    })
                    .await;

                let _ = this.update(cx, |app, cx| {
                    let still_current = app.stream_generation == generation
                        && app
                            .viewer
                            .as_ref()
                            .is_some_and(|v| v.item_id == item_id);
                    if !still_current {
                        if let Ok(CloudVideoStart::Temp { path }) = &result {
                            let _ = std::fs::remove_file(path);
                        }
                        // A dropped StreamProxy cleans up its own temp file.
                        return;
                    }

                    match result {
                        Err(e) => {
                            lv_log::error("stream", &format!("video preparation failed: {e}"));
                            if let Some(ref mut v) = app.viewer {
                                v.video_error = Some(format!("Download failed: {e}"));
                            }
                            cx.notify();
                        }
                        Ok(CloudVideoStart::Stream {
                            proxy,
                            url,
                            manifest,
                            variants,
                        }) => {
                            let actual = proxy.video_quality().1;
                            match VideoSession::spawn_url(
                                &url,
                                max_w,
                                max_h,
                                app.settings.video_gpu_acceleration,
                                app.ffmpeg_path.as_deref(),
                            ) {
                                Ok(session) => {
                                    let session = Arc::new(session);
                                    let rx = session.rx.clone();
                                    if let Some(ref mut v) = app.viewer {
                                        v.stream_proxy = Some(proxy);
                                        v.video_error = None;
                                        v.video = Some(session);
                                        v.video_playing = true;
                                        v.qualities = variants;
                                        v.dash_manifest = Some(manifest);
                                        v.quality_actual = if actual > 0 { Some(actual) } else { None };
                                        v.quality_original = false;
                                        v.quality_menu_open = false;
                                        v.controls_visible = true;
                                    }
                                    app._video_pump_active = true;
                                    Self::pump_video_messages(item_id, generation, rx, cx);
                                    let actual_label = if actual > 0 {
                                        format!("Playing {actual}p")
                                    } else {
                                        "Playing stream".to_string()
                                    };
                                    app.set_viewer_toast(actual_label, cx);
                                }
                                Err(err) => {
                                    if let Some(ref mut v) = app.viewer {
                                        v.video_error = Some(format!("{err}"));
                                    }
                                }
                            }
                            cx.notify();
                        }
                        Ok(CloudVideoStart::OriginalOnly {
                            manifest,
                            variants,
                        }) => {
                            if let Some(ref mut v) = app.viewer {
                                v.qualities = variants;
                                v.dash_manifest = manifest;
                                v.quality_actual = None;
                                v.quality_original = false;
                                v.original_downloading = false;
                                v.video_error = Some("Downloading original…".to_string());
                                v.controls_visible = true;
                            }
                            app.play_original_quality(cx);
                            cx.notify();
                        }
                        Ok(CloudVideoStart::Temp { path }) => {
                            let ext = path
                                .extension()
                                .and_then(|e| e.to_str())
                                .unwrap_or("")
                                .to_ascii_lowercase();
                            // Never launch VLC automatically: play in the built-in
                            // player. If decoding is unsupported, show the error and
                            // let the user choose the explicit VLC button.
                            match VideoSession::spawn(
                                &path,
                                max_w,
                                max_h,
                                app.settings.video_gpu_acceleration,
                                app.ffmpeg_path.as_deref(),
                            ) {
                                Ok(session) => {
                                    let session = Arc::new(session);
                                    let rx = session.rx.clone();
                                    if let Some(ref mut v) = app.viewer {
                                        v.cloud_temp_path = Some(path);
                                        v.video_error = None;
                                        v.video = Some(session);
                                        v.video_playing = true;
                                        v.quality_original = true;
                                        v.quality_actual = None;
                                    }
                                    app._video_pump_active = true;
                                    Self::pump_video_messages(item_id, generation, rx, cx);
                                }
                                Err(err) => {
                                    // Keep the downloaded file for the explicit
                                    // VLC button; the viewer cleans it up on close.
                                    if let Some(ref mut v) = app.viewer {
                                        v.cloud_temp_path = Some(path);
                                        v.video_error = Some(format!(
                                            "Could not play the original .{ext} in the built-in player ({err}). Use the VLC button."
                                        ));
                                    }
                                }
                            }
                            cx.notify();
                        }
                    }
                });
            })
            .detach();
        } else {
            // Image: download to a temp file, then decode.
            let mut v = ViewerState::new(item_index, item_id);
            v.wall_snapshot = Some(snapshot);
            v.still_error = Some("Downloading image...".to_string());
            self.viewer = Some(v);

            let temp_root = self.temp_dir();
            cx.spawn(async move |this, cx| {
                let result = cx
                    .background_spawn(async move {
                        let temp_path =
                            create_private_temp_file(&temp_root, "localview_cloud_", "jpg")
                                .map_err(|e| {
                                    anyhow::anyhow!("could not create temp image file: {e}")
                                })?;
                        match download_cloud_to_file(&gp, &temp_path, &client) {
                            Ok(()) => anyhow::Ok(temp_path),
                            Err(e) => {
                                let _ = std::fs::remove_file(&temp_path);
                                Err(e)
                            }
                        }
                    })
                    .await;

                let _ = this.update(cx, |app, cx| {
                    if app.viewer.as_ref().is_none_or(|v| v.item_id != item_id) {
                        if let Ok(path) = &result {
                            let _ = std::fs::remove_file(path);
                        }
                        return;
                    }
                    let Some(ref mut v) = app.viewer else { return };
                    v.still_error = None;

                    match result {
                        Err(e) => {
                            v.still_error = Some(format!("Download failed: {e}"));
                            cx.notify();
                        }
                        Ok(temp_path) => {
                            v.cloud_temp_path = Some(temp_path.clone());
                            cx.spawn(async move |this2, cx2| {
                                let decode_result = cx2
                                    .background_spawn(async move {
                                        decode_image_path_rgba(&temp_path)
                                            .map(|(w, h, rgba)| (w, h, rgba_to_bgra(rgba)))
                                            .map_err(|e| format!("Failed to decode image: {e}"))
                                    })
                                    .await;
                                let _ = this2.update(cx2, |app, cx| {
                                    if let Some(ref mut v) = app.viewer
                                        && v.item_id == item_id
                                    {
                                        match decode_result {
                                            Ok((w, h, bgra)) => {
                                                v.still_image = bgra_to_render_image(w, h, bgra);
                                            }
                                            Err(e) => {
                                                v.still_error = Some(e);
                                            }
                                        }
                                        cx.notify();
                                    }
                                });
                            })
                            .detach();
                        }
                    }
                });
            })
            .detach();
        }
    }

    fn spawn_video_session(
        &mut self,
        item_index: usize,
        item_id: i64,
        path: &Path,
        max_w: u32,
        max_h: u32,
        cx: &mut Context<Self>,
    ) {
        match VideoSession::spawn(
            path,
            max_w,
            max_h,
            self.settings.video_gpu_acceleration,
            self.ffmpeg_path.as_deref(),
        ) {
            Ok(session) => {
                let session = Arc::new(session);
                let rx = session.rx.clone();
                let mut v = ViewerState::new(item_index, item_id);
                v.video = Some(session);
                v.video_playing = true;
                self.viewer = Some(v);
                self._video_pump_active = true;
                let generation = self.stream_generation;
                Self::pump_video_messages(item_id, generation, rx, cx);
            }
            Err(err) => {
                lv_log::error("video", &format!("could not start video session: {err}"));
                let mut v = ViewerState::new(item_index, item_id);
                v.video_error = Some(format!("{err}"));
                self.viewer = Some(v);
            }
        }
    }

    fn pump_video_messages(
        item_id: i64,
        generation: u64,
        rx: async_channel::Receiver<VideoMessage>,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            while let Ok(msg) = rx.recv().await {
                let keep_going = this
                    .update(cx, |app, cx| {
                        if app.stream_generation != generation {
                            return false;
                        }
                        let Some(ref mut v) = app.viewer else {
                            return false;
                        };
                        if v.item_id != item_id {
                            return false;
                        }
                        match msg {
                            VideoMessage::Ready {
                                width,
                                height,
                                duration_ms,
                            } => {
                                // Single-file DASH init segments may report 0;
                                // keep the duration we already know from metadata.
                                if duration_ms > 0 {
                                    v.video_duration_ms = duration_ms;
                                }
                                if width > 0 && height > 0 {
                                    v.video_width = width;
                                    v.video_height = height;
                                }
                                v.video_playing = true;
                                v.video_ended = false;
                                v.video_stopped = false;
                                v.video_error = None;
                                v.pending_seek_ms = None;
                            }
                            VideoMessage::Frame {
                                width,
                                height,
                                position_ms,
                                bgra,
                            } => {
                                if let Some(target) = v.pending_seek_ms {
                                    if target.abs_diff(position_ms) <= 500 {
                                        v.pending_seek_ms = None;
                                    } else {
                                        // A frame decoded before the seek landed.
                                        // Keep the target position and the old
                                        // picture until the seek catches up, so the
                                        // thumb never jumps back to the old spot.
                                        return true;
                                    }
                                }
                                if !v.seek_dragging {
                                    v.video_pos_ms = position_ms;
                                }
                                if width > 0 && height > 0 {
                                    v.video_width = width;
                                    v.video_height = height;
                                }
                                v.video_ended = false;
                                let old = v.video_frame.take();
                                v.video_frame = bgra_to_render_image(width, height, bgra);
                                if let Some(prev) = old {
                                    cx.drop_image(prev, None);
                                }
                            }
                            VideoMessage::Seeked { position_ms } => {
                                // The acknowledgement arrives before the preview
                                // frame is decoded; keep `pending_seek_ms` until a
                                // frame near the target actually arrives so stale
                                // pre-seek frames can never move the thumb back.
                                let _ = position_ms;
                            }
                            VideoMessage::State {
                                playing,
                                position_ms,
                            } => {
                                v.video_playing = playing;
                                if playing {
                                    v.video_ended = false;
                                    v.video_stopped = false;
                                }
                                if v.pending_seek_ms.is_none() && !v.seek_dragging {
                                    v.video_pos_ms = position_ms;
                                }
                            }
                            VideoMessage::Ended => {
                                // Keep the player process and proxies alive: the
                                // backend stays at EOF so Replay/Stop/seek can
                                // reuse the same session instead of re-downloading.
                                v.pending_seek_ms = None;
                                v.video_playing = false;
                                v.video_ended = true;
                                v.video_stopped = false;
                                v.seek_dragging = false;
                                v.seek_drag_ms = None;
                                v.seek_drag_sent_ms = None;
                                if v.video_duration_ms > 0 {
                                    v.video_pos_ms = v.video_duration_ms;
                                }
                            }
                            VideoMessage::Error(err) => {
                                lv_log::error("video", &format!("playback error: {err}"));
                                v.video_error = Some(err);
                                v.pending_seek_ms = None;
                                v.video_playing = false;
                                v.video_stopped = false;
                                if let Some(ref s) = v.video {
                                    s.stop();
                                }
                                v.video = None;
                                v.stream_proxy = None;
                                v.growing_server = None;
                                v.original_downloading = false;
                                v.download_progress = None;
                                cx.notify();
                                return false;
                            }
                        }
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
            let _ = this.update(cx, |app, _cx| {
                app._video_pump_active = false;
            });
        })
        .detach();
    }

    /// Tear down the viewer (player, images, temp files, stream proxy) without
    /// re-filtering the wall.
    fn close_viewer_only(&mut self, cx: &mut Context<Self>) {
        self.stream_generation += 1;
        if let Some(mut v) = self.viewer.take() {
            if let Some(session) = v.video.take() {
                session.stop();
            }
            if let Some(img) = v.video_frame.take() {
                cx.drop_image(img, None);
            }
            if let Some(img) = v.still_image.take() {
                cx.drop_image(img, None);
            }
            // Stop playback before dropping the proxy so the player closes first.
            v.video = None;
            v.stream_proxy = None;
            if let Some(tmp) = v.cloud_temp_path.take() {
                let _ = std::fs::remove_file(tmp);
            }
        }
        self._video_pump_active = false;
    }

    fn close_viewer(&mut self, cx: &mut Context<Self>) {
        self.close_viewer_only(cx);
        // Reflect any favorite/archive/caption changes made while viewing.
        self.apply_filter();
        self.schedule_visible_thumbs(cx);
        cx.notify();
    }

    fn navigate_viewer(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some(ref v) = self.viewer else { return };
        if self.items.is_empty() {
            return;
        }
        let len = self.items.len() as isize;
        let Some(cur) = self.items.iter().position(|w| w.id() == v.item_id) else {
            // The viewed item is no longer in the filtered list; don't open an
            // unrelated item using a stale positional index.
            return;
        };
        let next = (cur as isize + delta).clamp(0, len - 1) as usize;
        if next != cur {
            self.open_viewer(next, cx);
        }
    }

    // -----------------------------------------------------------------------
    // Google Photos item actions
    // -----------------------------------------------------------------------

    fn viewer_cloud(&self) -> Option<(usize, String, GpItem)> {
        let idx = self.viewer.as_ref()?.item_index;
        match self.viewer_wall()? {
            WallItem::Cloud { account, item } => Some((idx, account, item)),
            _ => None,
        }
    }

    /// Update metadata of a cloud item in both the account cache and the
    /// currently displayed list (order is preserved).
    fn update_cloud_meta(&mut self, account: &str, media_key: &str, f: impl Fn(&mut GpItem)) {
        // An item can have two entries with different media keys but the same
        // dedup key (the canonical library entry and an album association), so
        // update all copies to keep library and album views consistent.
        let mut dedup = String::new();
        if let Some(acc) = self
            .accounts
            .iter_mut()
            .find(|a| a.email.eq_ignore_ascii_case(account))
        {
            if let Some(item) = acc.items.iter().find(|i| i.media_key == media_key) {
                dedup = item.effective_dedup_key().to_string();
            }
            for item in acc.items.iter_mut() {
                if item.media_key == media_key
                    || (!dedup.is_empty() && item.effective_dedup_key() == dedup)
                {
                    f(item);
                }
            }
        }
        let mut items: Vec<WallItem> = self.items.to_vec();
        for w in items.iter_mut() {
            if let WallItem::Cloud { account: a, item } = w
                && a.eq_ignore_ascii_case(account)
                && (item.media_key == media_key
                    || (!dedup.is_empty() && item.effective_dedup_key() == dedup))
            {
                f(item);
            }
        }
        self.items = Arc::from(items);
        if let Some(v) = self.viewer.as_mut()
            && let Some(WallItem::Cloud { account: a, item }) = v.wall_snapshot.as_mut()
            && a.eq_ignore_ascii_case(account)
            && (item.media_key == media_key
                || (!dedup.is_empty() && item.effective_dedup_key() == dedup))
        {
            f(item);
        }
    }

    fn remove_cloud_item(&mut self, account: &str, media_key: &str) {
        if let Some(acc) = self
            .accounts
            .iter_mut()
            .find(|a| a.email.eq_ignore_ascii_case(account))
        {
            let dedup = acc
                .items
                .iter()
                .find(|i| i.media_key == media_key)
                .map(|i| i.effective_dedup_key().to_string())
                .unwrap_or_default();
            acc.items.retain(|i| {
                i.media_key != media_key && (dedup.is_empty() || i.effective_dedup_key() != dedup)
            });
        }
        self.recompute_auto_tags();
    }

    /// Run an API call on the account's client in the background and hand the
    /// result back on the UI thread.
    fn run_cloud_action(
        &mut self,
        account: &str,
        busy_msg: String,
        cx: &mut Context<Self>,
        action: impl FnOnce(&mut dyn GphotosClient) -> anyhow::Result<()> + Send + 'static,
        on_result: impl FnOnce(&mut Self, Result<(), String>, &mut Context<Self>) + 'static,
    ) {
        let Some(handle) = self.account_client(account) else {
            on_result(
                self,
                Err("Google Photos client is not connected".to_string()),
                cx,
            );
            return;
        };
        self.status_text = busy_msg.into();
        self.status_is_error = false;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let mut guard = handle
                        .lock()
                        .map_err(|_| anyhow::anyhow!("Google Photos client lock poisoned"))?;
                    action(&mut **guard)
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                on_result(
                    app,
                    result.map_err(|e| {
                        lv_log::error("api", &format!("cloud action failed: {e}"));
                        format!("{e}")
                    }),
                    cx,
                );
            });
        })
        .detach();
    }

    fn toggle_favorite(&mut self, cx: &mut Context<Self>) {
        let Some((_, account, item)) = self.viewer_cloud() else {
            self.set_status("Favorites are available for Google Photos items", false, cx);
            return;
        };
        let new_val = !item.is_favorite;
        let key = item.effective_dedup_key().to_string();
        let media_key = item.media_key.clone();
        let acc_key = account.clone();
        self.update_cloud_meta(&acc_key, &media_key, |g| g.is_favorite = new_val);
        if let Some(v) = self.viewer.as_mut() {
            v.trash_armed = false;
        }
        let ok_msg = if new_val {
            "Added to favorites"
        } else {
            "Removed from favorites"
        };
        let busy = if new_val {
            "Adding to favorites...".to_string()
        } else {
            "Removing from favorites...".to_string()
        };
        let acc2 = account.clone();
        let mk2 = media_key.clone();
        self.run_cloud_action(
            &account,
            busy.to_string(),
            cx,
            move |c| c.set_favorite(&key, new_val),
            move |app, res, cx| {
                match res {
                    Ok(()) => {
                        app.status_text = ok_msg.into();
                        app.status_is_error = false;
                    }
                    Err(e) => {
                        app.update_cloud_meta(&acc2, &mk2, |g| g.is_favorite = !new_val);
                        app.status_text = format!("Favorite failed: {e}").into();
                        app.status_is_error = true;
                    }
                }
                cx.notify();
            },
        );
    }

    fn toggle_archive(&mut self, cx: &mut Context<Self>) {
        let Some((_, account, item)) = self.viewer_cloud() else {
            return;
        };
        let new_val = !item.is_archived;
        let key = item.effective_dedup_key().to_string();
        let media_key = item.media_key.clone();
        let acc_key = account.clone();
        self.update_cloud_meta(&acc_key, &media_key, |g| g.is_archived = new_val);
        if let Some(v) = self.viewer.as_mut() {
            v.trash_armed = false;
        }
        let ok_msg = if new_val {
            "Archived - it will be re-filtered when you close the viewer"
        } else {
            "Removed from archive"
        };
        let busy = if new_val {
            "Archiving...".to_string()
        } else {
            "Unarchiving...".to_string()
        };
        let acc2 = account.clone();
        let mk2 = media_key.clone();
        self.run_cloud_action(
            &account,
            busy.to_string(),
            cx,
            move |c| {
                let keys = [key];
                c.set_archived(&keys, new_val)
            },
            move |app, res, cx| {
                match res {
                    Ok(()) => {
                        app.status_text = ok_msg.into();
                        app.status_is_error = false;
                    }
                    Err(e) => {
                        app.update_cloud_meta(&acc2, &mk2, |g| g.is_archived = !new_val);
                        app.status_text = format!("Archive failed: {e}").into();
                        app.status_is_error = true;
                    }
                }
                cx.notify();
            },
        );
    }

    // ---- Tags & categories (stored in the app's SQLite database) ----------

    fn viewer_item_key(&self) -> Option<String> {
        self.viewer_wall().map(|w| wall_item_key(&w))
    }

    /// Recompute automatic tags (resolution + recurring filename words) from
    /// the current local library and canonical Google Photos items.
    fn recompute_auto_tags(&mut self) {
        let mut entries: Vec<(String, String, u32, u32)> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for m in &self.local_items {
            let key = local_item_key(&m.path);
            if seen.insert(key.clone()) {
                entries.push((
                    key,
                    m.file_name(),
                    m.width.unwrap_or(0),
                    m.height.unwrap_or(0),
                ));
            }
        }
        for acc in &self.accounts {
            for g in acc.items.iter().filter(|g| g.is_canonical) {
                let key = cloud_item_key(&acc.email, g.effective_dedup_key());
                if seen.insert(key.clone()) {
                    entries.push((key, g.display_name(), g.width, g.height));
                }
            }
        }
        self.auto_tags = compute_auto_tags(&entries);
    }

    /// Automatic + user tags for an item key (case-insensitively deduplicated).
    fn combined_tags(&self, key: &str) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for list in [self.auto_tags.get(key), self.item_tags.get(key)]
            .into_iter()
            .flatten()
        {
            for tag in list {
                if !out.iter().any(|t| t.eq_ignore_ascii_case(tag)) {
                    out.push(tag.clone());
                }
            }
        }
        out
    }

    fn save_labels_to_db(&self, key: &str) {
        let db_path = AppSettings::db_path(&self.data_dir);
        if let Ok(mut db) = LibraryDb::open(&db_path) {
            let tags = self.item_tags.get(key).cloned().unwrap_or_default();
            let _ = db.set_item_tags(key, &tags);
            let _ = db.set_item_category(key, self.item_categories.get(key).map(String::as_str));
        }
    }

    fn set_item_tags(&mut self, key: &str, tags: Vec<String>, cx: &mut Context<Self>) {
        if tags.is_empty() {
            self.item_tags.remove(key);
        } else {
            self.item_tags.insert(key.to_string(), tags);
        }
        self.save_labels_to_db(key);
        self.status_text = "Tags updated".into();
        self.status_is_error = false;
        self.apply_filter();
        self.schedule_visible_thumbs(cx);
        cx.notify();
    }

    fn set_item_category(&mut self, key: &str, category: Option<String>, cx: &mut Context<Self>) {
        match category {
            Some(cat) => {
                self.item_categories.insert(key.to_string(), cat);
            }
            None => {
                self.item_categories.remove(key);
            }
        }
        self.save_labels_to_db(key);
        self.status_text = if self.item_categories.contains_key(key) {
            "Category updated".into()
        } else {
            "Category cleared".into()
        };
        self.status_is_error = false;
        self.apply_filter();
        self.schedule_visible_thumbs(cx);
        cx.notify();
    }

    fn start_edit_labels(&mut self, kind: LabelKind, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.viewer_item_key() else {
            return;
        };
        let draft = match kind {
            LabelKind::Tags => self
                .item_tags
                .get(&key)
                .map(|t| t.join(", "))
                .unwrap_or_default(),
            LabelKind::Category => self.item_categories.get(&key).cloned().unwrap_or_default(),
        };
        if let Some(v) = self.viewer.as_mut() {
            v.caption_edit = None;
            v.label_edit = Some(LabelEdit { kind, draft });
            v.trash_armed = false;
        }
        self.label_focus.focus(window, cx);
        cx.notify();
    }

    fn cancel_edit_labels(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(v) = self.viewer.as_mut() {
            v.label_edit = None;
        }
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    fn handle_label_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .viewer
            .as_ref()
            .and_then(|v| v.label_edit.as_ref())
            .is_none()
        {
            return;
        }
        let key = event.keystroke.key.as_str();
        let ctrl = event.keystroke.modifiers.control;
        match key {
            "escape" => self.cancel_edit_labels(window, cx),
            "enter" | "return" => self.save_label_edit(window, cx),
            "backspace" => {
                if let Some(edit) = self.viewer.as_mut().and_then(|v| v.label_edit.as_mut()) {
                    edit.draft.pop();
                }
                cx.notify();
            }
            "v" if ctrl => {
                if let Some(item) = cx.read_from_clipboard()
                    && let Some(text) = item.text()
                    && let Some(edit) = self.viewer.as_mut().and_then(|v| v.label_edit.as_mut())
                {
                    let is_tags = edit.kind == LabelKind::Tags;
                    for c in text.chars() {
                        if c == '\r' || c == '\n' {
                            edit.draft.push(if is_tags { ',' } else { ' ' });
                        } else if !c.is_control() {
                            edit.draft.push(c);
                        }
                    }
                }
                cx.notify();
            }
            _ => {
                let ctrl_or_alt =
                    event.keystroke.modifiers.control || event.keystroke.modifiers.alt;
                if !ctrl_or_alt && let Some(ch) = event.keystroke.key_char.as_deref() {
                    if let Some(edit) = self.viewer.as_mut().and_then(|v| v.label_edit.as_mut()) {
                        let is_tags = edit.kind == LabelKind::Tags;
                        for c in ch.chars() {
                            if c != '\r' && c != '\n' && !c.is_control() {
                                edit.draft.push(c);
                            } else if c == '\n' && is_tags {
                                edit.draft.push(',');
                            }
                        }
                    }
                    cx.notify();
                }
            }
        }
        cx.stop_propagation();
    }

    fn save_label_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.viewer_item_key() else {
            return;
        };
        let Some(edit) = self.viewer.as_mut().and_then(|v| v.label_edit.take()) else {
            return;
        };
        self.focus_handle.focus(window, cx);
        match edit.kind {
            LabelKind::Tags => {
                let tags = parse_tags_input(&edit.draft);
                self.set_item_tags(&key, tags, cx);
            }
            LabelKind::Category => {
                let cat = normalize_category(&edit.draft);
                self.set_item_category(&key, cat, cx);
            }
        }
        cx.notify();
    }

    fn start_edit_caption(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, _, item)) = self.viewer_cloud() else {
            return;
        };
        if let Some(v) = self.viewer.as_mut() {
            v.label_edit = None;
            v.caption_edit = Some(item.caption.clone().unwrap_or_default());
            v.trash_armed = false;
        }
        self.caption_focus.focus(window, cx);
        cx.notify();
    }

    fn cancel_edit_caption(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(v) = self.viewer.as_mut() {
            v.caption_edit = None;
        }
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    fn handle_caption_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .viewer
            .as_ref()
            .and_then(|v| v.caption_edit.as_ref())
            .is_none()
        {
            return;
        }
        let key = event.keystroke.key.as_str();
        let ctrl = event.keystroke.modifiers.control;
        match key {
            "escape" => {
                self.cancel_edit_caption(window, cx);
            }
            "enter" | "return" => {
                self.save_caption(window, cx);
            }
            "backspace" => {
                if let Some(edit) = self.viewer.as_mut().and_then(|v| v.caption_edit.as_mut()) {
                    edit.pop();
                }
                cx.notify();
            }
            "v" if ctrl => {
                if let Some(item) = cx.read_from_clipboard()
                    && let Some(text) = item.text()
                    && let Some(edit) = self.viewer.as_mut().and_then(|v| v.caption_edit.as_mut())
                {
                    for c in text.chars() {
                        if c != '\r' && c != '\n' && !c.is_control() {
                            edit.push(c);
                        }
                    }
                }
                cx.notify();
            }
            _ => {
                let ctrl_or_alt =
                    event.keystroke.modifiers.control || event.keystroke.modifiers.alt;
                if !ctrl_or_alt && let Some(ch) = event.keystroke.key_char.as_deref() {
                    if let Some(edit) = self.viewer.as_mut().and_then(|v| v.caption_edit.as_mut()) {
                        for c in ch.chars() {
                            if c != '\r' && c != '\n' && !c.is_control() {
                                edit.push(c);
                            }
                        }
                    }
                    cx.notify();
                }
            }
        }
        cx.stop_propagation();
    }

    fn save_caption(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, account, item)) = self.viewer_cloud() else {
            return;
        };
        let Some(text) = self.viewer.as_mut().and_then(|v| v.caption_edit.take()) else {
            return;
        };
        self.focus_handle.focus(window, cx);
        let text = text.trim().to_string();
        let new_val = if text.is_empty() {
            None
        } else {
            Some(text.clone())
        };
        if new_val == item.caption {
            cx.notify();
            return;
        }
        let key = item.effective_dedup_key().to_string();
        let media_key = item.media_key.clone();
        let acc_key = account.clone();
        self.update_cloud_meta(&acc_key, &media_key, |g| g.caption = new_val.clone());
        let acc2 = account.clone();
        let mk2 = media_key.clone();
        let old_caption = item.caption.clone();
        self.run_cloud_action(
            &account,
            "Saving caption...".to_string(),
            cx,
            move |c| c.set_caption(&key, &text),
            move |app, res, cx| {
                match res {
                    Ok(()) => {
                        app.status_text = "Caption saved".into();
                        app.status_is_error = false;
                    }
                    Err(e) => {
                        app.update_cloud_meta(&acc2, &mk2, |g| g.caption = old_caption.clone());
                        app.status_text = format!("Caption failed: {e}").into();
                        app.status_is_error = true;
                    }
                }
                cx.notify();
            },
        );
    }

    fn save_cloud_item(&mut self, cx: &mut Context<Self>) {
        let Some((_, account, item)) = self.viewer_cloud() else {
            return;
        };
        let client = self.account_client(&account);
        let mut name = sanitize_filename(&item.display_name());
        if !name.contains('.') {
            name.push_str(if item.is_video { ".mp4" } else { ".jpg" });
        }
        let dir = self.downloads_dir();
        self.status_text = format!("Saving {name}...").into();
        self.status_is_error = false;
        if let Some(v) = self.viewer.as_mut() {
            v.trash_armed = false;
        }
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    write_unique_file_atomic(&dir, &name, |part| {
                        download_cloud_to_file(&item, part, &client).map_err(|e| e.to_string())
                    })
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                match result {
                    Ok(dest) => {
                        app.status_text = format!("Saved to {}", dest.display()).into();
                        app.status_is_error = false;
                    }
                    Err(e) => {
                        app.status_text = format!("Save failed: {e}").into();
                        app.status_is_error = true;
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn arm_or_trash(&mut self, cx: &mut Context<Self>) {
        let Some((_, account, item)) = self.viewer_cloud() else {
            return;
        };
        let armed = self.viewer.as_ref().map(|v| v.trash_armed).unwrap_or(false);
        if !armed {
            if let Some(v) = self.viewer.as_mut() {
                v.trash_armed = true;
            }
            self.set_status(
                "Click Confirm trash to move this item to the Google Photos trash",
                false,
                cx,
            );
            return;
        }
        let key = item.effective_dedup_key().to_string();
        let acc = account.clone();
        let mk = item.media_key.clone();
        let old_index = self.viewer.as_ref().map(|v| v.item_index).unwrap_or(0);
        self.run_cloud_action(
            &account,
            "Moving to trash...".to_string(),
            cx,
            move |c| {
                let keys = [key];
                c.move_to_trash(&keys)
            },
            move |app, res, cx| {
                match res {
                    Ok(()) => {
                        app.remove_cloud_item(&acc, &mk);
                        app.apply_filter();
                        let len = app.items.len();
                        if len == 0 {
                            app.close_viewer_only(cx);
                        } else {
                            let next = old_index.min(len - 1);
                            app.open_viewer(next, cx);
                        }
                        app.status_text = "Moved to Google Photos trash".into();
                        app.status_is_error = false;
                        app.schedule_visible_thumbs(cx);
                    }
                    Err(e) => {
                        if let Some(v) = app.viewer.as_mut() {
                            v.trash_armed = false;
                        }
                        app.status_text = format!("Could not move to trash: {e}").into();
                        app.status_is_error = true;
                    }
                }
                cx.notify();
            },
        );
    }

    // -----------------------------------------------------------------------
    // Search input
    // -----------------------------------------------------------------------

    fn handle_search_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.search_focus.is_focused(window) {
            return;
        }
        let key = event.keystroke.key.as_str();
        let ctrl = event.keystroke.modifiers.control;
        let mut changed = false;
        match key {
            "escape" => {
                if !self.filter.query.is_empty() {
                    let q = self.filter.query.clone();
                    self.record_search_history(&q);
                    self.filter.query.clear();
                    changed = true;
                } else {
                    self.focus_handle.focus(window, cx);
                }
            }
            "backspace" => {
                if self.filter.query.pop().is_some() {
                    changed = true;
                }
            }
            "enter" | "return" => {
                if !self.filter.query.trim().is_empty() {
                    let q = self.filter.query.clone();
                    self.record_search_history(&q);
                    self.after_filter_change(cx);
                }
                self.focus_handle.focus(window, cx);
            }
            "v" if ctrl => {
                if let Some(item) = cx.read_from_clipboard()
                    && let Some(text) = item.text()
                {
                    let cleaned: String = text.trim().chars().filter(|c| !c.is_control()).collect();
                    if !cleaned.is_empty() {
                        self.filter.query.push_str(&cleaned);
                        changed = true;
                    }
                }
            }
            _ => {
                let ctrl_or_alt =
                    event.keystroke.modifiers.control || event.keystroke.modifiers.alt;
                if !ctrl_or_alt && let Some(ch) = event.keystroke.key_char.as_deref() {
                    for c in ch.chars() {
                        if !c.is_control() {
                            self.filter.query.push(c);
                            changed = true;
                        }
                    }
                }
            }
        }
        cx.stop_propagation();
        if changed {
            self.after_filter_change(cx);
        } else {
            cx.notify();
        }
    }

    // -----------------------------------------------------------------------
    // Viewer playback helpers + VLC hand-off
    // -----------------------------------------------------------------------

    fn toggle_play_pause(&mut self, cx: &mut Context<Self>) {
        if let Some(v) = self.viewer.as_ref()
            && v.video.is_none()
            && v.video_ended
        {
            let item_id = v.item_id;
            if let Some(idx) = self.items.iter().position(|w| w.id() == item_id) {
                self.open_viewer(idx, cx);
            }
            return;
        }
        let Some(ref mut v) = self.viewer else { return };
        let Some(ref session) = v.video else { return };
        if v.video_ended {
            // The player stayed alive at EOF: Play restarts it from 0.
            v.video_ended = false;
            v.video_pos_ms = 0;
            v.pending_seek_ms = Some(0);
            v.video_playing = true;
        } else {
            v.video_playing = !v.video_playing;
        }
        v.video_stopped = false;
        session.send(if v.video_playing {
            VideoCommand::Play
        } else {
            VideoCommand::Pause
        });
        cx.notify();
    }

    /// MPC-HC-style Stop: pause playback and return to the first frame.
    fn stop_playback(&mut self, cx: &mut Context<Self>) {
        let Some(ref mut v) = self.viewer else { return };
        let Some(ref session) = v.video else { return };
        session.send(VideoCommand::Pause);
        session.send(VideoCommand::Seek { position_ms: 0 });
        v.video_playing = false;
        v.video_ended = false;
        v.video_stopped = true;
        v.video_pos_ms = 0;
        v.pending_seek_ms = Some(0);
        v.seek_dragging = false;
        v.seek_drag_ms = None;
        v.seek_drag_sent_ms = None;
        v.seek_hover_ms = None;
        cx.notify();
    }

    /// While the original is still downloading, seeking is limited to the
    /// buffered region (the local growing-file proxy cannot serve bytes that
    /// have not arrived yet). Returns the clamped target position.
    fn buffered_seek_limit(v: &ViewerState) -> Option<u64> {
        if !v.quality_original || !v.original_downloading || v.video_duration_ms == 0 {
            return None;
        }
        let (done, total) = v.download_progress?;
        if total == 0 || done >= total {
            return None;
        }
        let frac = (done as f64 / total as f64).clamp(0.0, 1.0);
        Some(
            ((frac * v.video_duration_ms as f64) as u64)
                .min(v.video_duration_ms.saturating_sub(500)),
        )
    }

    fn volume_from_window_x(&mut self, window_x: f32, window_w: f32, cx: &mut Context<Self>) {
        let (start, width) = player_volume_slider_bounds(window_w);
        let level = ((window_x - start) / width.max(1.0)).clamp(0.0, 1.0);
        if let Some(v) = self.viewer.as_mut() {
            v.video_volume = level;
            if level > 0.0 {
                v.video_volume_before_mute = level;
            }
            if let Some(ref session) = v.video {
                session.send(VideoCommand::Volume { level });
            }
        }
        cx.notify();
    }

    /// Map a window x coordinate to a media position on the seek track and
    /// report whether the target was clamped to the buffered range.
    fn seek_target_at(v: &ViewerState, window_x: f32, window_w: f32) -> (u64, bool) {
        if v.video_duration_ms == 0 {
            return (0, false);
        }
        let (start, width) = seek_track_bounds(window_w);
        let frac = ((window_x - start) / width.max(1.0)).clamp(0.0, 1.0);
        let raw = (frac * v.video_duration_ms as f32) as u64;
        if let Some(limit) = Self::buffered_seek_limit(v)
            && raw > limit
        {
            return (limit, true);
        }
        (raw, false)
    }

    /// Update the dragged seek target, throttling seek commands sent to the
    /// player while the mouse stays down.
    fn seek_bar_to_window_x(
        &mut self,
        window_x: f32,
        window_w: f32,
        cx: &mut Context<Self>,
        force_send: bool,
    ) {
        let mut clamped = false;
        let mut sent = false;
        if let Some(v) = self.viewer.as_mut() {
            if v.video_duration_ms == 0 {
                return;
            }
            let (target_ms, was_clamped) = Self::seek_target_at(v, window_x, window_w);
            v.seek_drag_ms = Some(target_ms);
            v.seek_hover_ms = None;
            let should_send = force_send
                || v.seek_drag_sent_ms
                    .is_none_or(|last| last.abs_diff(target_ms) >= 250);
            if should_send && let Some(ref s) = v.video {
                s.send(VideoCommand::Seek {
                    position_ms: target_ms,
                });
                v.seek_drag_sent_ms = Some(target_ms);
                v.pending_seek_ms = Some(target_ms);
                v.video_ended = false;
                v.video_stopped = false;
                sent = true;
                clamped = was_clamped;
            }
        }
        // Only notify once when the user releases/clicks outside the buffered
        // range, so drag updates don't spam toasts.
        if clamped && sent && force_send {
            self.set_viewer_toast("Buffered range only - original is still downloading", cx);
        }
        cx.notify();
    }

    fn finish_seek_drag(&mut self, window_x: f32, window_w: f32, cx: &mut Context<Self>) {
        let mut clamped = false;
        let mut target = None;
        if let Some(v) = self.viewer.as_mut() {
            if !v.seek_dragging && v.seek_drag_ms.is_none() {
                return;
            }
            let (target_ms, was_clamped) = Self::seek_target_at(v, window_x, window_w);
            target = Some(target_ms);
            clamped = was_clamped;
            // A plain click already sent this exact target on mouse-down;
            // don't restart the decoder a second time for the same spot.
            if v.seek_drag_sent_ms == Some(target_ms) {
                // Still waiting for that seek: hold the UI at the target.
                // Already landed: keep the exact decoded position.
                if v.pending_seek_ms.is_some() {
                    v.video_pos_ms = target_ms;
                }
            } else {
                v.video_pos_ms = target_ms;
                if let Some(ref s) = v.video {
                    s.send(VideoCommand::Seek {
                        position_ms: target_ms,
                    });
                    v.pending_seek_ms = Some(target_ms);
                    v.video_ended = false;
                    v.video_stopped = false;
                }
            }
            v.seek_dragging = false;
            v.seek_drag_sent_ms = None;
            v.seek_drag_ms = None;
            v.seek_hover_ms = None;
        }
        if clamped && target.is_some() {
            self.set_viewer_toast("Buffered range only - original is still downloading", cx);
        }
        cx.notify();
    }

    /// Seek to an absolute position, clamping to the media duration and (while
    /// the original is still downloading) to the buffered range.
    fn seek_video_to(&mut self, target_ms: u64, cx: &mut Context<Self>) {
        let mut clamped_hit = false;
        {
            let Some(ref mut v) = self.viewer else { return };
            let Some(ref session) = v.video else { return };
            let mut target = target_ms;
            if v.video_duration_ms > 0 {
                target = target.min(v.video_duration_ms.saturating_sub(500));
            }
            if let Some(limit) = Self::buffered_seek_limit(v)
                && target > limit
            {
                target = limit;
                clamped_hit = true;
            }
            v.video_pos_ms = target;
            v.pending_seek_ms = Some(target);
            v.video_ended = false;
            v.video_stopped = false;
            session.send(VideoCommand::Seek {
                position_ms: target,
            });
        }
        if clamped_hit {
            self.set_viewer_toast("Buffered range only - original is still downloading", cx);
        }
        cx.notify();
    }

    fn seek_video_by(&mut self, delta_ms: i64, cx: &mut Context<Self>) {
        let Some(ref v) = self.viewer else { return };
        let cur = v.video_pos_ms as i64;
        let target = (cur + delta_ms).max(0) as u64;
        self.seek_video_to(target, cx);
    }

    fn adjust_volume(&mut self, delta: f32, cx: &mut Context<Self>) {
        let Some(ref mut v) = self.viewer else { return };
        let Some(ref session) = v.video else { return };
        let new_vol = (v.video_volume + delta).clamp(0.0, 1.0);
        v.video_volume = new_vol;
        if new_vol > 0.0 {
            v.video_volume_before_mute = new_vol;
        }
        session.send(VideoCommand::Volume { level: new_vol });
        cx.notify();
    }

    fn toggle_mute(&mut self, cx: &mut Context<Self>) {
        let Some(ref mut v) = self.viewer else { return };
        let Some(ref session) = v.video else { return };
        if v.video_volume > 0.0 {
            v.video_volume_before_mute = v.video_volume;
            v.video_volume = 0.0;
        } else {
            v.video_volume = if v.video_volume_before_mute > 0.0 {
                v.video_volume_before_mute
            } else {
                0.8
            };
        }
        session.send(VideoCommand::Volume {
            level: v.video_volume,
        });
        cx.notify();
    }

    fn toggle_info(&mut self, cx: &mut Context<Self>) {
        if let Some(v) = self.viewer.as_mut() {
            v.show_info = !v.show_info;
            if !v.show_info {
                v.caption_edit = None;
                v.label_edit = None;
            }
        }
        cx.notify();
    }

    /// Pick an .srt / .vtt file and load it as subtitles for the running video.
    fn pick_subtitles(&mut self, cx: &mut Context<Self>) {
        let Some(item_id) = self.viewer.as_ref().map(|v| v.item_id) else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let picked = cx.background_spawn(async { pick_subtitle_file() }).await;
            let Some(path) = picked else {
                return;
            };
            let path_bg = path.clone();
            let result = cx
                .background_spawn(async move { parse_subtitle_file(&path_bg) })
                .await;
            let _ = this.update(cx, |app, cx| {
                let Some(v) = app.viewer.as_mut() else {
                    return;
                };
                if v.item_id != item_id {
                    return;
                }
                match result {
                    Ok(cues) if !cues.is_empty() => {
                        let n = cues.len();
                        let name = path
                            .file_name()
                            .map(|s| s.to_string_lossy().to_string())
                            .unwrap_or_else(|| "subtitles".to_string());
                        v.subtitle_cues = cues;
                        v.subtitle_enabled = true;
                        v.subtitle_name = Some(name.clone());
                        v.subtitle_path = Some(path.clone());
                        app.set_viewer_toast(format!("Loaded {n} subtitle cues from {name}"), cx);
                    }
                    Ok(_) => app.set_viewer_toast("Subtitle file has no cues", cx),
                    Err(e) => app.set_viewer_toast(format!("Subtitle load failed: {e}"), cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// CC button / B key: toggle loaded subtitles, or pick a file if none loaded.
    fn toggle_subtitles(&mut self, cx: &mut Context<Self>) {
        let Some(v) = self.viewer.as_mut() else {
            return;
        };
        if v.subtitle_cues.is_empty() {
            self.pick_subtitles(cx);
            return;
        }
        v.subtitle_enabled = !v.subtitle_enabled;
        let on = v.subtitle_enabled;
        let name = v.subtitle_name.clone().unwrap_or_default();
        self.set_viewer_toast(
            if on {
                format!("Subtitles on - {name}")
            } else {
                "Subtitles off".to_string()
            },
            cx,
        );
        cx.notify();
    }

    fn toggle_fullscreen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.viewer.is_none() {
            return;
        }
        window.toggle_fullscreen();
        self.viewer_fullscreen = !self.viewer_fullscreen;
        cx.notify();
    }

    fn set_viewer_toast(&mut self, msg: impl Into<String>, cx: &mut Context<Self>) {
        let msg = msg.into();
        if let Some(v) = self.viewer.as_mut() {
            v.toast = Some(msg);
        }
        self.toast_epoch += 1;
        let epoch = self.toast_epoch;
        cx.spawn(async move |this, cx| {
            cx.background_spawn(async {
                std::thread::sleep(std::time::Duration::from_millis(2800));
            })
            .await;
            let _ = this.update(cx, |app, cx| {
                if app.toast_epoch != epoch {
                    return;
                }
                if let Some(v) = app.viewer.as_mut()
                    && v.toast.is_some()
                {
                    v.toast = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Restart the current cloud video stream at a different resolution
    /// (`None` = Auto, deterministic for the viewer size) while keeping the
    /// playback position. The choice is saved as the default quality.
    fn restart_stream_at_quality(&mut self, target: Option<u32>, cx: &mut Context<Self>) {
        let Some(v) = self.viewer.as_ref() else {
            return;
        };
        let Some(manifest) = v.dash_manifest.clone() else {
            self.set_viewer_toast("Quality switching needs a DASH stream", cx);
            return;
        };
        if self
            .viewer_wall()
            .and_then(|w| w.as_cloud().cloned())
            .is_none()
        {
            return;
        }
        let item_id = v.item_id;
        let pos = v.video_pos_ms;
        let auto_target = v.auto_height;

        self.settings.video_quality = match target {
            Some(h) => h.to_string(),
            None => "auto".to_string(),
        };
        self.save_settings();

        self.stream_generation += 1;
        let generation = self.stream_generation;
        let (max_w, max_h) = self.video_limits();

        let label = match target {
            Some(h) => format!("{h}p"),
            None => format!("Auto (up to {auto_target}p)"),
        };
        if let Some(v) = self.viewer.as_mut() {
            v.quality_menu_open = false;
            v.trash_armed = false;
            v.caption_edit = None;
            v.label_edit = None;
            if let Some(session) = v.video.take() {
                session.stop();
            }
            v.video = None;
            v.stream_proxy = None;
            // Leaving the downloaded-original mode frees its temp file.
            if let Some(tmp) = v.cloud_temp_path.take() {
                let _ = std::fs::remove_file(tmp);
            }
            v.quality_original = false;
            v.original_downloading = false;
            v.growing_server = None;
            v.download_progress = None;
            v.download_done = false;
            v.original_container = None;
            v.original_header_end = 0;
            v.original_nonstream_noted = false;
            v.video_playing = false;
            v.video_ended = false;
            v.video_stopped = false;
            v.pending_seek_ms = None;
            v.video_error = Some(format!("Switching to {label}..."));
            v.controls_visible = true;
        }
        self.set_viewer_toast(format!("Switching quality: {label}..."), cx);
        cx.notify();
        let temp_root = self.temp_dir();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let variants = dash_video_variants(&manifest).unwrap_or_default();
                    let run_target =
                        target.unwrap_or_else(|| Self::pick_auto_height(&variants, auto_target));
                    let proxy =
                        StreamProxy::start_dash_in(&manifest, run_target, Some(&temp_root))?;
                    let url = proxy.url();
                    let actual = proxy.video_quality();
                    anyhow::Ok((proxy, url, actual))
                })
                .await;

            let _ = this.update(cx, |app, cx| {
                let still_current = app.stream_generation == generation
                    && app.viewer.as_ref().is_some_and(|v| v.item_id == item_id);
                if !still_current {
                    return;
                }
                match result {
                    Err(e) => {
                        lv_log::error("stream", &format!("quality switch failed: {e}"));
                        if let Some(v) = app.viewer.as_mut() {
                            v.video_error = Some(format!("Quality switch failed: {e}"));
                        }
                        app.set_viewer_toast("Quality switch failed", cx);
                    }
                    Ok((proxy, url, (_, actual_h))) => {
                        match VideoSession::spawn_url_at(
                            &url,
                            max_w,
                            max_h,
                            pos,
                            app.settings.video_gpu_acceleration,
                            app.ffmpeg_path.as_deref(),
                        ) {
                            Ok(session) => {
                                let session = Arc::new(session);
                                let rx = session.rx.clone();
                                if let Some(v) = app.viewer.as_mut() {
                                    v.stream_proxy = Some(proxy);
                                    v.video_error = None;
                                    v.video = Some(session);
                                    v.video_playing = true;
                                    v.video_ended = false;
                                    v.video_stopped = false;
                                    v.quality_original = false;
                                    if actual_h > 0 {
                                        v.quality_actual = Some(actual_h);
                                    }
                                    v.controls_visible = true;
                                }
                                let toast_msg = if actual_h > 0 {
                                    format!("Playing {actual_h}p")
                                } else {
                                    "Playing stream".to_string()
                                };
                                app.set_viewer_toast(toast_msg, cx);
                                app._video_pump_active = true;
                                Self::pump_video_messages(item_id, generation, rx, cx);
                            }
                            Err(err) => {
                                if let Some(v) = app.viewer.as_mut() {
                                    v.video_error = Some(format!("{err}"));
                                }
                            }
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Play the full original file (up to 8K) instead of the 1080p-capped DASH
    /// renditions. Google Photos serves originals as a plain full-body download
    /// that ignores HTTP Range. Faststart MP4 originals (`moov` before `mdat`)
    /// are streamed progressively through a local growing-file HTTP proxy:
    /// DASH keeps playing until the `moov` box + playhead bytes are buffered,
    /// then playback switches to the original (seekable inside the downloaded
    /// region) while the rest downloads. Other containers (MKV, TS, MP4 with
    /// the index at the end) cannot be opened progressively by Media
    /// Foundation, so the current stream simply keeps playing while the
    /// original downloads in the background and is played locally (or in VLC
    /// for Matroska) once complete.
    fn play_original_quality(&mut self, cx: &mut Context<Self>) {
        let Some(v) = self.viewer.as_ref() else {
            return;
        };
        let Some(wall_item) = self.viewer_wall() else {
            return;
        };
        let WallItem::Cloud { account, item: gp } = wall_item else {
            return;
        };
        if !gp.is_video {
            return;
        }
        if v.quality_original || v.original_downloading {
            if let Some(v) = self.viewer.as_mut() {
                v.quality_menu_open = false;
            }
            cx.notify();
            return;
        }
        let item_id = v.item_id;
        let client = self.account_client(&account);
        let label = format!("{}x{}", gp.width, gp.height);
        let total_hint = gp.size_bytes;
        // Choosing Original (from the quality menu) makes it the saved default
        // for future videos, like the resolution choices.
        if !self.wants_original_quality() {
            self.settings.video_quality = "original".to_string();
            self.save_settings();
        }
        // Keep the real extension so local playback / VLC know the container.
        let orig_ext: String = gp
            .extension()
            .map(|e| {
                e.chars()
                    .filter(|c| c.is_ascii_alphanumeric())
                    .take(8)
                    .collect::<String>()
            })
            .filter(|e| !e.is_empty())
            .unwrap_or_else(|| "mp4".to_string());
        let path = private_temp_path(&self.temp_dir(), "localview_cloud_original_", &orig_ext);
        let server = match GrowingFileServer::new(path.clone(), total_hint) {
            Ok(s) => s,
            Err(e) => {
                self.set_viewer_toast(format!("Could not start original download: {e}"), cx);
                cx.notify();
                return;
            }
        };
        let server_url = server.url();
        let handle = server.handle();
        let original_generation = self.stream_generation;
        if let Some(v) = self.viewer.as_mut() {
            v.quality_menu_open = false;
            v.trash_armed = false;
            v.caption_edit = None;
            v.label_edit = None;
            v.original_downloading = true;
            v.quality_original = false;
            v.download_progress = Some((0, total_hint));
            v.download_done = false;
            v.original_container = None;
            v.original_header_end = 0;
            v.original_nonstream_noted = false;
            v.growing_server = Some(server);
            v.controls_visible = true;
        }
        let had_stream = self.viewer.as_ref().is_some_and(|v| v.video.is_some());
        self.set_viewer_toast(
            if had_stream {
                format!("Downloading original {label} - streaming continues while it buffers...")
            } else {
                format!("Downloading original {label}...")
            },
            cx,
        );
        cx.notify();

        // Background writer: append bytes into the growing temp file.
        let gp_bg = gp.clone();
        let path_bg = path.clone();
        let path_cleanup = path.clone();
        let client_bg = client.clone();
        let handle_bg = handle.clone();
        let handle_write = handle.clone();
        cx.spawn(async move |_this, cx| {
            let res = cx
                .background_spawn(async move {
                    download_original_progressive(&gp_bg, &path_bg, &client_bg, &handle_write)
                })
                .await;
            if handle_bg.is_cancelled() {
                // The viewer closed or switched quality while the download was
                // still running: the writer now holds no handle, so clean up.
                let _ = std::fs::remove_file(&path_cleanup);
            } else if let Err(e) = res {
                handle_bg.fail(format!("{e}"));
            }
        })
        .detach();

        // UI poll loop: update the buffered range and switch to the original
        // according to the detected container.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_spawn(async {
                    std::thread::sleep(std::time::Duration::from_millis(150));
                })
                .await;
                let keep = this
                    .update(cx, |app, cx| {
                        let mut toast: Option<String> = None;
                        let mut switch_growing: Option<u64> = None;
                        let mut switch_local: Option<u64> = None;
                        let mut fully_buffered_now = false;
                        let mut keep_going = false;
                        let ffmpeg_ok = app.ffmpeg_path.is_some()
                            && app.settings.video_gpu_acceleration;

                        {
                            let Some(v) = app.viewer.as_mut() else {
                                return false;
                            };
                            if app.stream_generation != original_generation || v.item_id != item_id {
                                return false;
                            }
                            let Some(server) = v.growing_server.as_ref() else {
                                return false;
                            };
                            let snap = server.snapshot();
                            let file_path = server.path().to_path_buf();
                            let total = if snap.total > 0 { snap.total } else { total_hint };
                            if snap.error.is_none() {
                                v.download_progress = Some((snap.downloaded, total));
                                if v.original_downloading && v.video.is_none() {
                                    v.video_error = Some(if total > 0 {
                                        let pct = ((snap.downloaded as f64 / total as f64) * 100.0)
                                            .clamp(0.0, 100.0)
                                            as u32;
                                        format!("Downloading original {pct}%...")
                                    } else {
                                        "Downloading original...".to_string()
                                    });
                                }
                            }
                            if let Some(err) = snap.error.clone() {
                                lv_log::error("stream", &format!("original download failed: {err}"));
                                toast = Some(format!("Original download failed: {err}"));
                                v.original_downloading = false;
                                v.download_progress = None;
                                v.download_done = false;
                                v.growing_server = None;
                                v.video_error = Some(format!("Original download failed: {err}"));
                                cx.notify();
                            } else {
                                if snap.done {
                                    v.download_done = true;
                                    v.original_downloading = false;
                                    v.download_progress = Some((total, total));
                                }
                                // Detect the container once enough header bytes exist.
                                let (container, header_end) = match v.original_container.clone()
                                {
                                    Some(c) => (c, v.original_header_end),
                                    None => {
                                        let (mut c, end) = inspect_original_container(&file_path);
                                        if c == OriginalContainer::Pending && snap.done {
                                            c = OriginalContainer::Other("file".into());
                                        }
                                        if c != OriginalContainer::Pending {
                                            v.original_container = Some(c.clone());
                                            v.original_header_end = end;
                                            let progressive = c.can_stream_progressively()
                                                || (ffmpeg_ok && c.can_stream_with_ffmpeg());
                                            if !progressive && !v.original_nonstream_noted {
                                                v.original_nonstream_noted = true;
                                                let name = c.label();
                                                toast = Some(if v.video.is_some() {
                                                    format!(
                                                        "Original is {name} - keeping the current stream while it downloads in the background"
                                                    )
                                                } else {
                                                    format!(
                                                        "Original is {name} - downloading the original in the background"
                                                    )
                                                });
                                            }
                                        }
                                        (c, end)
                                    }
                                };
                                if !v.quality_original {
                                    let pos = v.video_pos_ms;
                                    let webm_progressive =
                                        ffmpeg_ok && container.can_stream_with_ffmpeg();
                                    if container.can_stream_progressively() || webm_progressive {
                                        let dur = v.video_duration_ms;
                                        let need_pos = if dur > 0 && total > 0 {
                                            ((pos as f64 / dur as f64) * total as f64) as u64
                                        } else {
                                            0
                                        };
                                        let header_min = if webm_progressive {
                                            1024 * 1024
                                        } else {
                                            header_end.max(64 * 1024)
                                        };
                                        let lead = if webm_progressive {
                                            1024 * 1024
                                        } else {
                                            2 * 1024 * 1024
                                        };
                                        let header_min = header_min.min(total.max(1));
                                        // Matroska/WebM seeking needs the Cues
                                        // index, which usually sits at the end of
                                        // the file; seeking a still-growing file
                                        // would block until the download finishes.
                                        // Only start those progressively from the
                                        // very beginning; mid-playback switches
                                        // wait for the complete download.
                                        let can_start_now = !webm_progressive || pos == 0;
                                        let ready = snap.done
                                            || (can_start_now
                                                && total > 0
                                                && snap.downloaded >= header_min
                                                && snap.downloaded
                                                    >= need_pos.saturating_add(lead));
                                        if ready {
                                            switch_growing = Some(pos);
                                        }
                                    } else if snap.done
                                        && !matches!(container, OriginalContainer::Pending)
                                    {
                                        switch_local = Some(pos);
                                    }
                                } else if snap.done {
                                    fully_buffered_now = true;
                                }
                                keep_going = !snap.done;
                            }
                        }

                        if let Some(msg) = toast {
                            app.set_viewer_toast(msg, cx);
                        }

                        if let Some(cur_pos) = switch_growing {
                            let was_done = app
                                .viewer
                                .as_ref()
                                .is_some_and(|v| v.download_done);
                            if let Some(v) = app.viewer.as_mut() {
                                if let Some(session) = v.video.take() {
                                    session.stop();
                                }
                                v.stream_proxy = None;
                            }
                            app.stream_generation += 1;
                            let gen2 = app.stream_generation;
                            let (max_w, max_h) = app.video_limits();
                            match VideoSession::spawn_url_at(
                                &server_url,
                                max_w,
                                max_h,
                                cur_pos,
                                app.settings.video_gpu_acceleration,
                                app.ffmpeg_path.as_deref(),
                            ) {
                                Ok(session) => {
                                    let session = Arc::new(session);
                                    let rx = session.rx.clone();
                                    if let Some(v) = app.viewer.as_mut() {
                                        v.video = Some(session);
                                        v.video_pos_ms = cur_pos;
                                        v.pending_seek_ms = None;
                                        v.video_error = Some("Starting original stream...".into());
                                        v.video_playing = true;
                                        v.video_ended = false;
                                        v.video_stopped = false;
                                        v.quality_original = true;
                                        v.quality_actual = None;
                                        v.controls_visible = true;
                                    }
                                    let msg = if was_done {
                                        format!("Playing original {label}")
                                    } else {
                                        format!(
                                            "Playing original {label} - still buffering in background"
                                        )
                                    };
                                    app.set_viewer_toast(msg, cx);
                                    app._video_pump_active = true;
                                    Self::pump_video_messages(item_id, gen2, rx, cx);
                                }
                                Err(err) => {
                                    if let Some(v) = app.viewer.as_mut() {
                                        v.video_error = Some(format!("{err}"));
                                    }
                                }
                            }
                        }

                        if let Some(cur_pos) = switch_local {
                            let local_path = app
                                .viewer
                                .as_ref()
                                .and_then(|v| v.growing_server.as_ref())
                                .map(|s| s.path().to_path_buf());
                            if let Some(path) = local_path {
                                if let Some(v) = app.viewer.as_mut() {
                                    if let Some(session) = v.video.take() {
                                        session.stop();
                                    }
                                    v.stream_proxy = None;
                                }
                                app.stream_generation += 1;
                                let gen2 = app.stream_generation;
                                let (max_w, max_h) = app.video_limits();
                                match VideoSession::spawn_path_at(
                                    &path,
                                    max_w,
                                    max_h,
                                    cur_pos,
                                    app.settings.video_gpu_acceleration,
                                    app.ffmpeg_path.as_deref(),
                                ) {
                                    Ok(session) => {
                                        let session = Arc::new(session);
                                        let rx = session.rx.clone();
                                        if let Some(v) = app.viewer.as_mut() {
                                            v.video = Some(session);
                                            v.video_pos_ms = cur_pos;
                                            v.pending_seek_ms = None;
                                            v.video_error = None;
                                            v.video_playing = true;
                                            v.video_ended = false;
                                            v.video_stopped = false;
                                            v.quality_original = true;
                                            v.quality_actual = None;
                                            v.controls_visible = true;
                                        }
                                        app.set_viewer_toast(
                                            format!("Playing original {label}"),
                                            cx,
                                        );
                                        app._video_pump_active = true;
                                        Self::pump_video_messages(item_id, gen2, rx, cx);
                                    }
                                    Err(err) => {
                                        if let Some(v) = app.viewer.as_mut() {
                                            v.video_error = Some(format!("{err}"));
                                        }
                                    }
                                }
                            }
                        }

                        if fully_buffered_now {
                            app.set_viewer_toast(format!("Original {label} fully buffered"), cx);
                        }
                        cx.notify();
                        keep_going
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        })
        .detach();
    }

    /// Launch the current video in VLC (handing off the live stream proxy or
    /// temp file so VLC keeps playing even if the viewer closes).
    fn open_current_in_vlc(&mut self, cx: &mut Context<Self>) {
        let Some(v) = self.viewer.as_ref() else {
            return;
        };
        let Some(wall_item) = self.viewer_wall() else {
            return;
        };
        let pos_ms = v.video_pos_ms;
        let Some(vlc) = self.vlc_path.clone() else {
            if let Some(v) = self.viewer.as_mut() {
                v.toast = Some("VLC not found - install VLC or add it to PATH".into());
            }
            cx.notify();
            return;
        };

        match wall_item {
            WallItem::Local(m) => {
                if m.kind != MediaKind::Video {
                    return;
                }
                let path = m.path.to_string_lossy().to_string();
                match launch_vlc(&vlc, &path, pos_ms) {
                    Ok(()) => self.set_viewer_toast(format!("Opened {} in VLC", m.file_name()), cx),
                    Err(e) => self.set_viewer_toast(format!("Could not launch VLC: {e}"), cx),
                }
                cx.notify();
            }
            WallItem::Cloud { account, item } => {
                // 0) A progressive original download is already available as a
                // local growing-file URL; hand the server (and ongoing download)
                // to VLC.
                let growing_target = if let Some(server) =
                    self.viewer.as_mut().and_then(|v| v.growing_server.take())
                {
                    // Once complete, hand VLC the real local file (correct
                    // extension for MKV/TS/etc.); while downloading, use the
                    // growing-file HTTP URL.
                    let done = self.viewer.as_ref().is_some_and(|v| v.download_done);
                    let url = if done {
                        server.path().display().to_string()
                    } else {
                        server.url()
                    };
                    Some((server, url))
                } else {
                    None
                };
                if let Some((server, url)) = growing_target {
                    match launch_vlc(&vlc, &url, pos_ms) {
                        Ok(()) => {
                            if let Some(session) = self.viewer.as_mut().and_then(|v| v.video.take())
                            {
                                session.stop();
                            }
                            self.vlc_growing_handoffs.push(server);
                            while self.vlc_growing_handoffs.len() > 4 {
                                self.vlc_growing_handoffs.remove(0);
                            }
                            if let Some(v) = self.viewer.as_mut() {
                                v.video = None;
                                v.video_playing = false;
                                v.original_downloading = false;
                                v.quality_original = false;
                                v.download_progress = None;
                            }
                            self.set_viewer_toast(
                                format!("Streaming original {} in VLC", item.display_name()),
                                cx,
                            );
                        }
                        Err(e) => {
                            if let Some(v) = self.viewer.as_mut() {
                                v.growing_server = Some(server);
                            }
                            self.set_viewer_toast(format!("Could not launch VLC: {e}"), cx);
                        }
                    }
                    cx.notify();
                    return;
                }
                // 1) Reuse the live DASH stream proxy if the viewer already has one.
                let existing_proxy = self.viewer.as_mut().and_then(|v| v.stream_proxy.take());
                if let Some(proxy) = existing_proxy {
                    let url = proxy.url();
                    match launch_vlc(&vlc, &url, pos_ms) {
                        Ok(()) => {
                            self.vlc_handoffs.push(proxy);
                            while self.vlc_handoffs.len() > 4 {
                                self.vlc_handoffs.remove(0);
                            }
                            self.set_viewer_toast(
                                format!("Streaming {} in VLC", item.display_name()),
                                cx,
                            );
                        }
                        Err(e) => {
                            if let Some(v) = self.viewer.as_mut() {
                                v.stream_proxy = Some(proxy);
                            }
                            self.set_viewer_toast(format!("Could not launch VLC: {e}"), cx);
                        }
                    }
                    cx.notify();
                    return;
                }
                // 2) Reuse a downloaded temp file (hand it off so closing the
                // viewer does not delete it while VLC reads it).
                let existing_path = self.viewer.as_mut().and_then(|v| v.cloud_temp_path.take());
                if let Some(path) = existing_path {
                    let target = path.to_string_lossy().to_string();
                    match launch_vlc(&vlc, &target, pos_ms) {
                        Ok(()) => {
                            self.vlc_temp_files.push(path);
                            while self.vlc_temp_files.len() > 8 {
                                let old = self.vlc_temp_files.remove(0);
                                let _ = std::fs::remove_file(old);
                            }
                            self.set_viewer_toast(
                                format!("Opened {} in VLC", item.display_name()),
                                cx,
                            );
                        }
                        Err(e) => {
                            if let Some(v) = self.viewer.as_mut() {
                                v.cloud_temp_path = Some(path);
                            }
                            self.set_viewer_toast(format!("Could not launch VLC: {e}"), cx);
                        }
                    }
                    cx.notify();
                    return;
                }
                // 3) Start a stream proxy or download a temp copy in the background.
                let client = self.account_client(&account);
                let item_bg = item.clone();
                let temp_root = self.temp_dir();
                self.set_viewer_toast(format!("Opening {} in VLC...", item.display_name()), cx);
                cx.notify();
                cx.spawn(async move |this, cx| {
                    let result: anyhow::Result<(Option<StreamProxy>, Option<PathBuf>, String)> = cx
                        .background_spawn(async move {
                            if item_bg.is_video
                                && let Some(handle) = client.clone()
                            {
                                let manifest = {
                                    let mut guard = handle.lock().map_err(|_| {
                                        anyhow::anyhow!("Google Photos client lock poisoned")
                                    })?;
                                    guard.get_dash_manifest(&item_bg.media_key)
                                };
                                if let Ok(manifest) = manifest
                                    && let Ok(proxy) = StreamProxy::start_dash_in(
                                        &manifest,
                                        1080,
                                        Some(&temp_root),
                                    )
                                {
                                    let url = proxy.url();
                                    return Ok((Some(proxy), None, url));
                                }
                            }
                            let ext: String = item_bg
                                .extension()
                                .unwrap_or_else(|| {
                                    if item_bg.is_video {
                                        "mp4".to_string()
                                    } else {
                                        "jpg".to_string()
                                    }
                                })
                                .chars()
                                .filter(|c| c.is_ascii_alphanumeric())
                                .take(8)
                                .collect();
                            let ext = if ext.is_empty() {
                                "mp4".to_string()
                            } else {
                                ext
                            };
                            let path = create_private_temp_file(&temp_root, "localview_vlc_", &ext)
                                .map_err(|e| {
                                    anyhow::anyhow!("could not create VLC temp file: {e}")
                                })?;
                            match download_cloud_to_file(&item_bg, &path, &client) {
                                Ok(()) => {
                                    let s = path.to_string_lossy().to_string();
                                    Ok((None, Some(path), s))
                                }
                                Err(e) => {
                                    let _ = std::fs::remove_file(&path);
                                    Err(e)
                                }
                            }
                        })
                        .await;
                    let temp_cleanup = match &result {
                        Ok((_, Some(p), _)) => Some(p.clone()),
                        _ => None,
                    };
                    let updated = this.update(cx, |app, cx| {
                        match result {
                            Ok((proxy, temp, target)) => match launch_vlc(&vlc, &target, pos_ms) {
                                Ok(()) => {
                                    if let Some(p) = proxy {
                                        app.vlc_handoffs.push(p);
                                        while app.vlc_handoffs.len() > 4 {
                                            app.vlc_handoffs.remove(0);
                                        }
                                    }
                                    if let Some(p) = temp {
                                        app.vlc_temp_files.push(p);
                                        while app.vlc_temp_files.len() > 8 {
                                            let old = app.vlc_temp_files.remove(0);
                                            let _ = std::fs::remove_file(old);
                                        }
                                    }
                                    app.set_viewer_toast("Opened in VLC", cx);
                                }
                                Err(e) => {
                                    // Launch failed: release proxy/temp resources
                                    // immediately instead of retaining handoffs.
                                    drop(proxy);
                                    if let Some(p) = temp {
                                        let _ = std::fs::remove_file(p);
                                    }
                                    app.set_viewer_toast(format!("Could not launch VLC: {e}"), cx);
                                }
                            },
                            Err(e) => app.set_viewer_toast(format!("VLC hand-off failed: {e}"), cx),
                        }
                        cx.notify();
                    });
                    if updated.is_err() {
                        // App closed while the hand-off was preparing: clean up.
                        if let Some(p) = temp_cleanup {
                            let _ = std::fs::remove_file(p);
                        }
                    }
                })
                .detach();
            }
        }
    }

    // -----------------------------------------------------------------------
    // Context menu + downloads
    // -----------------------------------------------------------------------

    fn open_context_menu(
        &mut self,
        item_index: usize,
        item_id: i64,
        position: gpui::Point<gpui::Pixels>,
        cx: &mut Context<Self>,
    ) {
        let Some(wall_item) = self.items.get(item_index) else {
            return;
        };
        if wall_item.id() != item_id {
            return;
        }
        self.view_menu_open = false;
        self.sort_menu_open = false;
        self.account_menu_open = false;
        self.context_menu = Some(ContextMenuState {
            item_index,
            item_id,
            x: f32::from(position.x),
            y: f32::from(position.y),
            bulk_open: false,
        });
        cx.notify();
    }

    fn toggle_selected_id(&mut self, item_id: i64, cx: &mut Context<Self>) {
        if !self.selected.remove(&item_id) {
            self.selected.insert(item_id);
        }
        cx.notify();
    }

    fn download_single_item(&mut self, item_id: i64, cx: &mut Context<Self>) {
        let Some(wall_item) = self.items.iter().find(|w| w.id() == item_id).cloned() else {
            return;
        };
        self.context_menu = None;
        let name = match &wall_item {
            WallItem::Local(m) => sanitize_filename(&m.file_name()),
            WallItem::Cloud { item, .. } => cloud_file_name(item),
        };
        let dir = self.downloads_dir();
        let client = match &wall_item {
            WallItem::Cloud { account, .. } => self.account_client(account),
            WallItem::Local(_) => None,
        };
        self.status_text = format!("Downloading {name}…").into();
        self.status_is_error = false;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result: Result<PathBuf, String> = cx
                .background_spawn(async move {
                    write_unique_file_atomic(&dir, &name, |part| {
                        let res: Result<(), String> = match wall_item {
                            WallItem::Local(m) => {
                                if m.path == part {
                                    Ok(())
                                } else {
                                    std::fs::copy(&m.path, part)
                                        .map(|_| ())
                                        .map_err(|e| format!("{e}"))
                                }
                            }
                            WallItem::Cloud { item, .. } => {
                                download_cloud_to_file(&item, part, &client)
                                    .map_err(|e| format!("{e}"))
                            }
                        };
                        res
                    })
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                match result {
                    Ok(dest) => {
                        app.status_text = format!("Downloaded to {}", dest.display()).into();
                        app.status_is_error = false;
                    }
                    Err(e) => {
                        app.status_text = format!("Download failed: {e}").into();
                        app.status_is_error = true;
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// "Open file location": reveal local files in Explorer; cloud items are
    /// saved to Downloads first and then revealed there.
    fn open_item_location(&mut self, item_id: i64, cx: &mut Context<Self>) {
        let Some(wall_item) = self.items.iter().find(|w| w.id() == item_id).cloned() else {
            return;
        };
        self.context_menu = None;
        match wall_item {
            WallItem::Local(m) => {
                self.set_status(format!("Showing {}", m.path.display()), false, cx);
                if let Err(e) = reveal_in_explorer(&m.path) {
                    self.set_status(format!("Could not open Explorer: {e}"), true, cx);
                }
            }
            WallItem::Cloud { account, item } => {
                let client = self.account_client(&account);
                let name = cloud_file_name(&item);
                let dir = self.downloads_dir();
                self.set_status(format!("Preparing file location for {name}…"), false, cx);
                cx.spawn(async move |this, cx| {
                    let result: Result<PathBuf, String> = cx
                        .background_spawn(async move {
                            write_unique_file_atomic(&dir, &name, |part| {
                                download_cloud_to_file(&item, part, &client)
                                    .map_err(|e| format!("{e}"))
                            })
                        })
                        .await;
                    let _ = this.update(cx, |app, cx| {
                        match result {
                            Ok(path) => match reveal_in_explorer(&path) {
                                Ok(()) => {
                                    app.set_status(format!("Showing {}", path.display()), false, cx)
                                }
                                Err(e) => app.set_status(
                                    format!(
                                        "Saved to {} (could not open Explorer: {e})",
                                        path.display()
                                    ),
                                    true,
                                    cx,
                                ),
                            },
                            Err(e) => app.set_status(
                                format!("Could not prepare file location: {e}"),
                                true,
                                cx,
                            ),
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
        }
        cx.notify();
    }

    /// Ask for a destination folder, then download either the selected items
    /// or every item in the current view.
    fn begin_bulk_download(&mut self, selected_only: bool, cx: &mut Context<Self>) {
        self.context_menu = None;
        let ids = self.selected.clone();
        let targets: Vec<WallItem> = if selected_only {
            self.items
                .iter()
                .filter(|w| ids.contains(&w.id()))
                .cloned()
                .collect()
        } else {
            self.items.to_vec()
        };
        if targets.is_empty() {
            self.set_status("No items selected", false, cx);
            return;
        }
        let n = targets.len();
        self.set_status(format!("Choose a folder for {n} item(s)…"), false, cx);
        cx.spawn(async move |this, cx| {
            let picked = cx.background_spawn(async { pick_folder() }).await;
            let _ = this.update(cx, |app, cx| match picked {
                Some(dir) => {
                    app.start_bulk_download(targets, dir, cx);
                    cx.notify();
                }
                None => {
                    app.set_status("Bulk download cancelled", false, cx);
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn start_bulk_download(
        &mut self,
        targets: Vec<WallItem>,
        dir: PathBuf,
        cx: &mut Context<Self>,
    ) {
        let total = targets.len();
        let jobs: Vec<BulkWJob> = targets
            .into_iter()
            .map(|w| match w {
                WallItem::Local(m) => BulkWJob::Local {
                    name: sanitize_filename(&m.file_name()),
                    path: m.path,
                },
                WallItem::Cloud { account, item } => BulkWJob::Cloud {
                    name: cloud_file_name(&item),
                    client: self.account_client(&account),
                    item,
                },
            })
            .collect();
        if let Err(e) = std::fs::create_dir_all(&dir) {
            self.set_status(format!("Could not create {}: {e}", dir.display()), true, cx);
            return;
        }
        let (tx, rx) = async_channel::unbounded::<BulkEvent>();
        let dir_bg = dir.clone();
        std::thread::spawn(move || {
            let mut ok = 0usize;
            let mut failed = 0usize;
            for (i, job) in jobs.into_iter().enumerate() {
                let name = job.file_name().to_string();
                let _ = tx.send_blocking(BulkEvent::Progress(format!(
                    "Bulk download {}/{total}: {name}",
                    i + 1
                )));
                let dest = write_unique_file_atomic(&dir_bg, &name, |part| match &job {
                    BulkWJob::Local { path, .. } => {
                        if *path == part {
                            Ok(())
                        } else {
                            std::fs::copy(path, part)
                                .map(|_| ())
                                .map_err(|e| e.to_string())
                        }
                    }
                    BulkWJob::Cloud { item, client, .. } => {
                        download_cloud_to_file(item, part, client).map_err(|e| e.to_string())
                    }
                });
                match dest {
                    Ok(_) => ok += 1,
                    Err(_) => failed += 1,
                }
            }
            let msg = if failed == 0 {
                format!(
                    "Bulk download finished: {ok} item(s) saved to {}",
                    dir_bg.display()
                )
            } else {
                format!(
                    "Bulk download finished: {ok}/{total} saved, {failed} failed ({})",
                    dir_bg.display()
                )
            };
            let _ = tx.send_blocking(BulkEvent::Done(msg, failed > 0));
        });
        cx.spawn(async move |this, cx| {
            while let Ok(ev) = rx.recv().await {
                let _ = this.update(cx, |app, cx| {
                    match ev {
                        BulkEvent::Progress(msg) => {
                            app.status_text = msg.into();
                            app.status_is_error = false;
                        }
                        BulkEvent::Done(msg, is_err) => {
                            app.status_text = msg.into();
                            app.status_is_error = is_err;
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Right-click menu: open file location, play, download, select checkbox
    /// and a bulk-download dropdown.
    fn render_context_menu(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let menu = self.context_menu.as_ref()?;
        let item = self
            .items
            .iter()
            .find(|w| w.id() == menu.item_id)
            .cloned()
            .or_else(|| self.items.get(menu.item_index).cloned())?;
        let item_id = item.id();
        let is_video = item.is_video();
        let selected_now = self.selected.contains(&item_id);
        let selected_count = self
            .items
            .iter()
            .filter(|w| self.selected.contains(&w.id()))
            .count();
        let in_view_count = self.items.len();
        let title = item.name();
        let subtitle = match &item {
            WallItem::Local(_) => "On this device".to_string(),
            WallItem::Cloud { account, .. } => format!("☁ {account}"),
        };
        let win = window.viewport_size();
        let vw = f32::from(win.width);
        let vh = f32::from(win.height);
        let menu_w = 258.0f32;
        let menu_h = if menu.bulk_open { 286.0 } else { 232.0 };
        let x = menu.x.min((vw - menu_w - 8.0).max(8.0)).max(8.0);
        let y = menu.y.min((vh - menu_h - 8.0).max(8.0)).max(8.0);
        let item_index = self
            .items
            .iter()
            .position(|w| w.id() == item_id)
            .unwrap_or(menu.item_index);
        let bulk_open = menu.bulk_open;
        let row_style = |id: &'static str, label: String, dim: bool| {
            div()
                .id(id)
                .px_2p5()
                .py_1p5()
                .rounded_md()
                .flex()
                .items_center()
                .gap_2()
                .cursor_pointer()
                .text_xs()
                .text_color(paint(if dim { pal().muted } else { pal().text }))
                .hover(|s| s.bg(paint(pal().surface_3)))
                .child(label)
        };

        let mut menu_el = div()
            .id("context-menu")
            .occlude()
            .absolute()
            .left(px(x))
            .top(px(y))
            .w(px(menu_w))
            .p_1p5()
            .rounded_lg()
            .shadow_lg()
            .bg(paint(pal().surface_2))
            .border_1()
            .border_color(paint(pal().border))
            .flex()
            .flex_col()
            .gap_1()
            // Header with the item name.
            .child(
                div()
                    .px_2p5()
                    .py_1()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(paint(pal().text))
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .child(title),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(paint(pal().muted))
                            .child(subtitle),
                    ),
            )
            .child(div().h(px(1.0)).bg(paint(pal().border)))
            // Open file location (Explorer select for local files; Downloads for cloud).
            .child(
                row_style("ctx-open-location", "▸  Open file location".into(), false).on_click(
                    cx.listener(move |app, _, _, cx| app.open_item_location(item_id, cx)),
                ),
            )
            // Play / open in the viewer.
            .child(
                row_style(
                    "ctx-play",
                    if is_video {
                        "▶  Play".to_string()
                    } else {
                        "▣  Open".to_string()
                    },
                    false,
                )
                .on_click(cx.listener(move |app, _, window, cx| {
                    app.context_menu = None;
                    app.open_viewer(item_index, cx);
                    app.focus_handle.focus(window, cx);
                })),
            )
            // Download a single copy to Downloads.
            .child(
                row_style("ctx-download", "⬇  Download".into(), false).on_click(
                    cx.listener(move |app, _, _, cx| app.download_single_item(item_id, cx)),
                ),
            )
            // Select checkbox (multi-select for bulk actions).
            .child(
                row_style(
                    "ctx-select",
                    format!(
                        "{}  Select{}",
                        if selected_now { "☑" } else { "☐" },
                        if selected_count > 0 {
                            format!(" ({selected_count})")
                        } else {
                            String::new()
                        }
                    ),
                    false,
                )
                .on_click(cx.listener(move |app, _, _, cx| app.toggle_selected_id(item_id, cx))),
            )
            // Bulk download dropdown.
            .child(
                row_style(
                    "ctx-bulk",
                    format!("⇩  Bulk download  {}", if bulk_open { "▾" } else { "▸" }),
                    false,
                )
                .on_click(cx.listener(|app, _, _, cx| {
                    if let Some(m) = app.context_menu.as_mut() {
                        m.bulk_open = !m.bulk_open;
                    }
                    cx.notify();
                })),
            );

        if bulk_open {
            let sel_dim = selected_count == 0;
            menu_el = menu_el
                .child(
                    div()
                        .id("ctx-bulk-selected")
                        .ml_3()
                        .px_2p5()
                        .py_1p5()
                        .rounded_md()
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_xs()
                        .text_color(paint(if sel_dim {
                            pal().muted
                        } else {
                            pal().accent_text
                        }))
                        .bg(paint(pal().transparent))
                        .when(!sel_dim, |el| {
                            el.cursor_pointer().hover(|s| s.bg(paint(pal().surface_3)))
                        })
                        .child(format!("Download selected ({selected_count})"))
                        .on_click(cx.listener(move |app, _, _, cx| {
                            if selected_count > 0 {
                                app.begin_bulk_download(true, cx);
                            }
                        })),
                )
                .child(
                    div()
                        .id("ctx-bulk-all")
                        .ml_3()
                        .px_2p5()
                        .py_1p5()
                        .rounded_md()
                        .flex()
                        .items_center()
                        .gap_2()
                        .cursor_pointer()
                        .text_xs()
                        .text_color(paint(pal().text))
                        .hover(|s| s.bg(paint(pal().surface_3)))
                        .child(format!("Download all in view ({in_view_count})"))
                        .on_click(cx.listener(|app, _, _, cx| {
                            app.begin_bulk_download(false, cx);
                        })),
                );
        }

        Some(menu_el.into_any_element())
    }

    // -----------------------------------------------------------------------
    // Keyboard (root)
    // -----------------------------------------------------------------------

    fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();

        // Settings popup takes precedence.
        if self.settings_open {
            if key == "escape" {
                self.close_settings(cx);
            }
            return;
        }

        // Add-account modal takes precedence.
        if self.add_account.is_some() {
            if key == "escape" {
                self.close_add_account(window, cx);
            }
            return;
        }

        // Caption / tag / category editors consume keys via their own listener.
        if self
            .viewer
            .as_ref()
            .is_some_and(|v| v.caption_edit.is_some() || v.label_edit.is_some())
        {
            return;
        }

        let search_focused = self.search_focus.is_focused(window);

        if self.viewer.is_some() {
            // Modifier-aware VLC-style shortcuts.
            let ctrl = event.keystroke.modifiers.control;
            let shift = event.keystroke.modifiers.shift;
            let alt = event.keystroke.modifiers.alt;
            let is_video = self.viewer_wall().is_some_and(|w| w.is_video());
            match key {
                "escape" => {
                    if self.viewer_fullscreen {
                        window.toggle_fullscreen();
                        self.viewer_fullscreen = false;
                        cx.notify();
                    } else {
                        self.close_viewer(cx);
                        self.focus_handle.focus(window, cx);
                    }
                }
                "space" | "k" => self.toggle_play_pause(cx),
                "s" => self.stop_playback(cx),
                "home" => self.seek_video_to(0, cx),
                "end" => self.seek_video_to(u64::MAX, cx),
                "left" => {
                    let step = if ctrl {
                        60_000
                    } else if shift {
                        3_000
                    } else {
                        10_000
                    };
                    self.seek_video_by(-step, cx);
                }
                "right" => {
                    let step = if ctrl {
                        60_000
                    } else if shift {
                        3_000
                    } else {
                        10_000
                    };
                    self.seek_video_by(step, cx);
                }
                "up" => self.adjust_volume(0.05, cx),
                "down" => self.adjust_volume(-0.05, cx),
                "m" => self.toggle_mute(cx),
                "n" | "pagedown" => self.navigate_viewer(1, cx),
                "p" | "pageup" => self.navigate_viewer(-1, cx),
                "i" => self.toggle_info(cx),
                "t" => {
                    if let Some(v) = self.viewer.as_mut() {
                        v.show_info = true;
                    }
                    self.start_edit_labels(LabelKind::Tags, window, cx);
                }
                "c" => self.pick_subtitles(cx),
                "b" => self.toggle_subtitles(cx),
                "v" => self.open_current_in_vlc(cx),
                "f11" | "enter" if key == "f11" || alt => self.toggle_fullscreen(window, cx),
                "f" => {
                    if is_video {
                        self.toggle_fullscreen(window, cx);
                    } else {
                        self.toggle_favorite(cx);
                    }
                }
                "=" | "+" => {
                    if is_video {
                        self.adjust_volume(0.05, cx);
                    } else if let Some(v) = self.viewer.as_mut() {
                        v.zoom = (v.zoom * 1.25).min(5.0);
                        cx.notify();
                    }
                }
                "-" => {
                    if is_video {
                        self.adjust_volume(-0.05, cx);
                    } else if let Some(v) = self.viewer.as_mut() {
                        v.zoom = (v.zoom / 1.25).max(0.5);
                        cx.notify();
                    }
                }
                "0" => {
                    if let Some(v) = self.viewer.as_mut() {
                        v.zoom = 1.0;
                        cx.notify();
                    }
                }
                _ => {}
            }
            return;
        }

        if search_focused {
            return;
        }

        if key == "/" || (key == "f" && event.keystroke.modifiers.control) {
            self.search_focus.focus(window, cx);
            cx.notify();
            return;
        }
        if key == "," && event.keystroke.modifiers.control {
            self.open_settings(cx);
        }
    }

    // -----------------------------------------------------------------------
    // Rendering: top bar
    // -----------------------------------------------------------------------

    fn toggle_chip(
        id: &'static str,
        label: impl Into<SharedString>,
        active: bool,
        cx: &mut Context<Self>,
        on_click: fn(&mut Self, &mut Context<Self>),
    ) -> impl IntoElement {
        let label: SharedString = label.into();
        div()
            .id(id)
            .px_2p5()
            .py_1()
            .rounded_full()
            .border_1()
            .border_color(paint(if active { pal().accent } else { pal().border }))
            .bg(paint(if active {
                pal().accent_dim
            } else {
                pal().surface_2
            }))
            .hover(|s| {
                s.bg(paint(if active {
                    pal().accent_soft
                } else {
                    pal().surface_3
                }))
            })
            .text_xs()
            .text_color(paint(if active {
                pal().accent_text_strong
            } else {
                pal().text
            }))
            .cursor_pointer()
            .child(label)
            .on_click(cx.listener(move |app, _, _, cx| on_click(app, cx)))
    }

    fn render_topbar(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let search_focused = self.search_focus.is_focused(window);
        let query = self.filter.query.clone();
        let has_accounts = !self.settings.google_accounts.is_empty();
        let active_email = self.settings.active_google_account.clone();
        let active_loading = self
            .account_index(&active_email)
            .map(|i| self.accounts[i].loading)
            .unwrap_or(false);
        let menu_open = self.account_menu_open;

        div()
            .h(px(TOPBAR_HEIGHT))
            .flex_shrink_0()
            .w_full()
            .px_3()
            .flex()
            .items_center()
            .gap_3()
            .bg(paint(pal().surface))
            .border_b_1()
            .border_color(paint(pal().border))
            // Brand
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .flex_shrink_0()
                    .child(
                        div()
                            .w(px(24.0))
                            .h(px(24.0))
                            .rounded_md()
                            .bg(paint(pal().accent))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_xs()
                            .font_weight(FontWeight::BOLD)
                            .text_color(paint(0xffffff))
                            .child("G"),
                    )
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(paint(pal().text))
                            .whitespace_nowrap()
                            .child("Google Photos Desktop Client"),
                    ),
            )
            // Search box
            .child(
                div()
                    .id("search-box")
                    .flex_1()
                    .min_w(px(180.0))
                    .max_w(px(560.0))
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .rounded_lg()
                    .bg(paint(pal().surface_2))
                    .border_1()
                    .border_color(paint(if search_focused {
                        pal().accent
                    } else {
                        pal().border
                    }))
                    .cursor_pointer()
                    .track_focus(&self.search_focus)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|app, _, window, cx| {
                            app.search_focus.focus(window, cx);
                            cx.notify();
                        }),
                    )
                    .on_key_down(cx.listener(Self::handle_search_key))
                    .child(div().text_sm().text_color(paint(pal().muted)).child("⌕"))
                    .when(query.is_empty(), |el| {
                        el.child(
                            div()
                                .flex_1()
                                .text_sm()
                                .text_color(paint(pal().muted))
                                .child(if search_focused {
                                    "Type to search names, places, captions…"
                                } else {
                                    "Search  ( / )"
                                }),
                        )
                    })
                    .when(!query.is_empty(), |el| {
                        el.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_sm()
                                .text_color(paint(pal().text))
                                .whitespace_nowrap()
                                .overflow_hidden()
                                .child(format!("{query}{}", if search_focused { "▏" } else { "" })),
                        )
                        .child(
                            div()
                                .id("search-clear")
                                .px_1p5()
                                .rounded_sm()
                                .bg(paint(pal().surface_3))
                                .hover(|s| s.bg(paint(pal().border)))
                                .text_xs()
                                .text_color(paint(pal().muted))
                                .cursor_pointer()
                                .child("✕")
                                .on_click(cx.listener(|app, _, window, cx| {
                                    let q = app.filter.query.clone();
                                    app.record_search_history(&q);
                                    app.filter.query.clear();
                                    app.search_focus.focus(window, cx);
                                    app.after_filter_change(cx);
                                })),
                        )
                    }),
            )
            .child(div().flex_1())
            // Settings + account (kept minimal; everything else lives in Settings)
            .child(
                div()
                    .id("btn-settings")
                    .px_2p5()
                    .py_1p5()
                    .rounded_md()
                    .bg(paint(pal().surface_2))
                    .border_1()
                    .border_color(paint(pal().border))
                    .hover(|s| s.bg(paint(pal().surface_3)))
                    .flex()
                    .items_center()
                    .gap_2()
                    .cursor_pointer()
                    .child(div().text_sm().text_color(paint(pal().muted)).child("⚙"))
                    .child(
                        div()
                            .text_xs()
                            .text_color(paint(pal().text))
                            .child("Settings"),
                    )
                    .on_click(cx.listener(|app, _, _, cx| app.open_settings(cx))),
            )
            .when(!has_accounts, |el| {
                el.child(
                    div()
                        .id("btn-connect-google")
                        .px_3()
                        .py_1p5()
                        .rounded_md()
                        .bg(paint(pal().accent))
                        .hover(|s| s.bg(paint(pal().accent_hover)))
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(paint(0xffffff))
                        .cursor_pointer()
                        .child("＋ Google Photos")
                        .on_click(
                            cx.listener(|app, _, window, cx| app.open_add_account(window, cx)),
                        ),
                )
            })
            .when(has_accounts, |el| {
                el.child(
                    div()
                        .id("btn-account-chip")
                        .px_2p5()
                        .py_1p5()
                        .rounded_md()
                        .bg(paint(if menu_open {
                            pal().surface_3
                        } else {
                            pal().surface_2
                        }))
                        .border_1()
                        .border_color(paint(if menu_open {
                            pal().accent
                        } else {
                            pal().border
                        }))
                        .hover(|s| s.bg(paint(pal().surface_3)))
                        .flex()
                        .items_center()
                        .gap_2()
                        .cursor_pointer()
                        .child(div().text_xs().text_color(paint(pal().accent)).child("☁"))
                        .child(
                            div()
                                .max_w(px(190.0))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_xs()
                                .text_color(paint(pal().text))
                                .child(if active_loading {
                                    format!("{active_email} · syncing…")
                                } else {
                                    active_email.clone()
                                }),
                        )
                        .child(div().text_xs().text_color(paint(pal().muted)).child("▾"))
                        .on_click(cx.listener(|app, _, _, cx| {
                            app.account_menu_open = !app.account_menu_open;
                            app.sort_menu_open = false;
                            app.view_menu_open = false;
                            cx.notify();
                        })),
                )
            })
    }

    // -----------------------------------------------------------------------
    // Rendering: toolbar
    // -----------------------------------------------------------------------

    fn render_toolbar(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let f = &self.filter;
        let extra = f.extra_filter_count();
        let count = self.items.len();
        let sort_label = f.sort.label();
        let sort_open = self.sort_menu_open;
        let view_open = self.view_menu_open;
        let view_glyph = self.view_mode.glyph();
        let view_label = self.view_mode.label();

        if self.search_focus.is_focused(window)
            && self.filter.query.trim().is_empty()
            && !self.settings.search_history.is_empty()
        {
            let history = self.settings.search_history.clone();
            let mut row = div()
                .h(px(TOOLBAR_HEIGHT))
                .flex_shrink_0()
                .w_full()
                .px_3()
                .flex()
                .items_center()
                .gap_2()
                .bg(paint(pal().surface))
                .border_b_1()
                .border_color(paint(pal().border))
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(paint(pal().muted))
                        .child("RECENT SEARCHES"),
                );
            for (idx, term) in history.iter().take(7).enumerate() {
                let term_click = term.clone();
                row = row.child(
                    div()
                        .id(("search-history-item", idx))
                        .px_2p5()
                        .py_1()
                        .rounded_md()
                        .bg(paint(pal().surface_2))
                        .border_1()
                        .border_color(paint(pal().border))
                        .hover(|s| s.bg(paint(pal().surface_3)))
                        .text_xs()
                        .text_color(paint(pal().text))
                        .cursor_pointer()
                        .child(term.clone())
                        .on_click(cx.listener(move |app, _, window, cx| {
                            app.filter.query = term_click.clone();
                            app.record_search_history(&term_click);
                            app.search_focus.focus(window, cx);
                            app.after_filter_change(cx);
                        })),
                );
            }
            row = row.child(div().flex_1()).child(
                div()
                    .id("search-history-clear")
                    .px_2p5()
                    .py_1()
                    .rounded_md()
                    .hover(|s| s.bg(paint(pal().surface_3)))
                    .text_xs()
                    .text_color(paint(pal().muted))
                    .cursor_pointer()
                    .child("Clear history")
                    .on_click(cx.listener(|app, _, _, cx| app.clear_search_history(cx))),
            );
            return row;
        }

        div()
            .h(px(TOOLBAR_HEIGHT))
            .flex_shrink_0()
            .w_full()
            .px_3()
            .flex()
            .items_center()
            .gap_2()
            .bg(paint(pal().surface))
            .border_b_1()
            .border_color(paint(pal().border))
            .child(Self::toggle_chip(
                "chip-fav",
                "★ Favorites",
                f.favorites_only,
                cx,
                Self::toggle_favorites,
            ))
            .child(Self::toggle_chip(
                "chip-videos",
                "▶ Videos",
                f.kind == MediaFilter::Videos,
                cx,
                Self::toggle_videos,
            ))
            .child(Self::toggle_chip(
                "chip-photos",
                "Photos",
                f.kind == MediaFilter::Photos,
                cx,
                Self::toggle_photos,
            ))
            .child(Self::toggle_chip(
                "chip-archived",
                "Archived",
                f.archived_only,
                cx,
                Self::toggle_archived,
            ))
            .child(Self::toggle_chip(
                "chip-shared",
                "Shared with you",
                f.shared_only,
                cx,
                Self::toggle_shared,
            ))
            .child(Self::toggle_chip(
                "chip-location",
                "Has place",
                f.has_location,
                cx,
                Self::toggle_location,
            ))
            .child(Self::toggle_chip(
                "chip-caption",
                "Has caption",
                f.has_caption,
                cx,
                Self::toggle_caption,
            ))
            .when_some(f.tag_filter.clone(), |el, tag| {
                el.child(
                    div()
                        .id("chip-tag-filter")
                        .px_2p5()
                        .py_1()
                        .rounded_full()
                        .bg(paint(pal().accent_dim))
                        .border_1()
                        .border_color(paint(pal().accent))
                        .hover(|s| s.bg(paint(pal().accent_soft)))
                        .text_xs()
                        .text_color(paint(pal().accent_text))
                        .cursor_pointer()
                        .whitespace_nowrap()
                        .child(format!("#{tag}  ✕"))
                        .on_click(cx.listener(|app, _, _, cx| {
                            app.filter.tag_filter = None;
                            app.after_filter_change(cx);
                        })),
                )
            })
            .when_some(f.category_filter.clone(), |el, cat| {
                el.child(
                    div()
                        .id("chip-category-filter")
                        .px_2p5()
                        .py_1()
                        .rounded_full()
                        .bg(paint(pal().accent_dim))
                        .border_1()
                        .border_color(paint(pal().accent))
                        .hover(|s| s.bg(paint(pal().accent_soft)))
                        .text_xs()
                        .text_color(paint(pal().accent_text))
                        .cursor_pointer()
                        .whitespace_nowrap()
                        .child(format!("▸ {cat}  ✕"))
                        .on_click(cx.listener(|app, _, _, cx| {
                            app.filter.category_filter = None;
                            app.after_filter_change(cx);
                        })),
                )
            })
            .when_some(
                match &f.scope {
                    ViewScope::Album { title, .. } => Some(title.clone()),
                    _ => None,
                },
                |el, title| {
                    el.child(
                        div()
                            .px_2p5()
                            .py_1()
                            .rounded_full()
                            .bg(paint(pal().accent_dim))
                            .border_1()
                            .border_color(paint(pal().accent))
                            .text_xs()
                            .text_color(paint(pal().accent_text))
                            .whitespace_nowrap()
                            .child(format!("▦ Album · {title}")),
                    )
                },
            )
            .when(extra > 0, |el| {
                el.child(
                    div()
                        .id("clear-filters")
                        .px_2p5()
                        .py_1()
                        .rounded_full()
                        .hover(|s| s.bg(paint(pal().surface_3)))
                        .text_xs()
                        .text_color(paint(pal().accent))
                        .cursor_pointer()
                        .child(format!(
                            "Clear {extra} filter{}",
                            if extra == 1 { "" } else { "s" }
                        ))
                        .on_click(cx.listener(|app, _, _, cx| app.reset_filters(cx))),
                )
            })
            .child(div().flex_1())
            .child(
                div()
                    .text_xs()
                    .text_color(paint(pal().muted))
                    .child(format!("{count} item{}", if count == 1 { "" } else { "s" })),
            )
            .child(
                div()
                    .id("view-btn")
                    .px_2p5()
                    .py_1p5()
                    .rounded_md()
                    .bg(paint(if view_open {
                        pal().surface_3
                    } else {
                        pal().surface_2
                    }))
                    .border_1()
                    .border_color(paint(if view_open {
                        pal().accent
                    } else {
                        pal().border
                    }))
                    .hover(|s| s.bg(paint(pal().surface_3)))
                    .flex()
                    .items_center()
                    .gap_2()
                    .cursor_pointer()
                    .child(
                        div()
                            .text_xs()
                            .text_color(paint(pal().accent))
                            .child(view_glyph),
                    )
                    .child(div().text_xs().text_color(paint(pal().muted)).child("View"))
                    .child(
                        div()
                            .text_xs()
                            .text_color(paint(pal().text))
                            .child(view_label),
                    )
                    .child(div().text_xs().text_color(paint(pal().muted)).child("▾"))
                    .on_click(cx.listener(|app, _, _, cx| {
                        app.view_menu_open = !app.view_menu_open;
                        app.sort_menu_open = false;
                        app.account_menu_open = false;
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .id("sort-btn")
                    .px_2p5()
                    .py_1p5()
                    .rounded_md()
                    .bg(paint(if sort_open {
                        pal().surface_3
                    } else {
                        pal().surface_2
                    }))
                    .border_1()
                    .border_color(paint(if sort_open {
                        pal().accent
                    } else {
                        pal().border
                    }))
                    .hover(|s| s.bg(paint(pal().surface_3)))
                    .flex()
                    .items_center()
                    .gap_2()
                    .cursor_pointer()
                    .child(div().text_xs().text_color(paint(pal().muted)).child("Sort"))
                    .child(
                        div()
                            .text_xs()
                            .text_color(paint(pal().text))
                            .child(sort_label),
                    )
                    .child(div().text_xs().text_color(paint(pal().muted)).child("▾"))
                    .on_click(cx.listener(|app, _, _, cx| {
                        app.sort_menu_open = !app.sort_menu_open;
                        app.account_menu_open = false;
                        app.view_menu_open = false;
                        cx.notify();
                    })),
            )
    }

    // -----------------------------------------------------------------------
    // Rendering: sidebar
    // -----------------------------------------------------------------------

    /// Clickable header for a collapsible sidebar section with a chevron and
    /// entry count.
    fn sidebar_section_header(
        &self,
        id: &'static str,
        title: &'static str,
        count: usize,
        collapsed: bool,
        cx: &mut Context<Self>,
        toggle: fn(&mut Self, &mut Context<Self>),
    ) -> impl IntoElement + use<> {
        div()
            .id(id)
            .flex_shrink_0()
            .px_2()
            .py_1p5()
            .rounded_md()
            .flex()
            .items_center()
            .justify_between()
            .cursor_pointer()
            .hover(|s| s.bg(paint(pal().surface_2)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(paint(pal().muted))
                    .child(format!("{} {title}", if collapsed { "▸" } else { "▾" })),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(paint(pal().muted))
                    .child(count.to_string()),
            )
            .on_click(cx.listener(move |app, _, _, cx| toggle(app, cx)))
    }

    fn toggle_albums_section(&mut self, cx: &mut Context<Self>) {
        self.albums_collapsed = !self.albums_collapsed;
        cx.notify();
    }

    fn toggle_tags_section(&mut self, cx: &mut Context<Self>) {
        self.tags_collapsed = !self.tags_collapsed;
        cx.notify();
    }

    fn toggle_categories_section(&mut self, cx: &mut Context<Self>) {
        self.categories_collapsed = !self.categories_collapsed;
        cx.notify();
    }

    fn sidebar_entry(
        &self,
        id: &'static str,
        label: &'static str,
        count: usize,
        active: bool,
        preset: SidebarPreset,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        div()
            .id(id)
            .flex_shrink_0()
            .px_2p5()
            .py_2()
            .rounded_md()
            .flex()
            .items_center()
            .justify_between()
            .cursor_pointer()
            .bg(paint(if active {
                pal().accent_dim
            } else {
                pal().transparent
            }))
            .hover(|s| {
                s.bg(paint(if active {
                    pal().accent_soft
                } else {
                    pal().surface_2
                }))
            })
            .text_sm()
            .text_color(paint(if active {
                pal().accent_text
            } else {
                pal().text_2
            }))
            .child(label)
            .child(
                div()
                    .text_xs()
                    .text_color(paint(pal().muted))
                    .child(count.to_string()),
            )
            .on_click(cx.listener(move |app, _, _, cx| app.apply_preset(preset.clone(), cx)))
    }

    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let f = &self.filter;
        let scope_default = f.kind == MediaFilter::All
            && !f.favorites_only
            && !f.archived_only
            && !f.shared_only
            && !f.has_location
            && !f.has_caption
            && f.tag_filter.is_none()
            && f.category_filter.is_none();
        let (tag_facets, cat_facets) = self.label_facets();

        let local_n = self.local_items.len();
        let mut all_n = local_n;
        let mut videos = self
            .local_items
            .iter()
            .filter(|m| m.kind == MediaKind::Video)
            .count();
        let mut photos = local_n.saturating_sub(videos);
        let mut favs = 0usize;
        let mut archived = 0usize;
        for acc in &self.accounts {
            for g in acc.items.iter().filter(|g| g.is_canonical) {
                all_n += 1;
                if g.is_video {
                    videos += 1;
                } else {
                    photos += 1;
                }
                if g.is_favorite {
                    favs += 1;
                }
                if g.is_archived {
                    archived += 1;
                }
            }
        }
        let months = if self.date_sorted() && self.view_mode.is_grid() {
            self.layout.months.clone()
        } else {
            Vec::new()
        };

        let accounts_snapshot: Vec<(String, usize, bool, bool, Option<String>)> = self
            .accounts
            .iter()
            .map(|a| {
                (
                    a.email.clone(),
                    a.items.iter().filter(|i| i.is_canonical).count(),
                    a.loading,
                    a.loaded,
                    a.error.clone(),
                )
            })
            .collect();

        // Albums are shown for the account in scope (or the active account).
        let album_account: Option<String> = match &f.scope {
            ViewScope::Account(e) => Some(e.clone()),
            ViewScope::Album { account, .. } => Some(account.clone()),
            _ => {
                let active = self.settings.active_google_account.clone();
                if self
                    .accounts
                    .iter()
                    .any(|a| a.email.eq_ignore_ascii_case(&active))
                {
                    Some(active)
                } else {
                    self.accounts.first().map(|a| a.email.clone())
                }
            }
        };
        let albums_snapshot: Vec<(String, String, u32)> = album_account
            .as_deref()
            .and_then(|email| self.account_index(email))
            .map(|i| {
                self.accounts[i]
                    .albums
                    .iter()
                    .map(|a| (a.media_key.clone(), a.title.clone(), a.item_count))
                    .collect()
            })
            .unwrap_or_default();
        let albums_loading = album_account
            .as_deref()
            .and_then(|email| self.account_index(email))
            .is_some_and(|i| self.accounts[i].loading);

        div()
            .id("sidebar")
            .w(px(SIDEBAR_WIDTH))
            .flex_shrink_0()
            .h_full()
            .bg(paint(pal().surface))
            .border_r_1()
            .border_color(paint(pal().border))
            .overflow_y_scroll()
            .p_3()
            .flex()
            .flex_col()
            .gap_1()
            // ---- Library ----
            .child(
                div()
                    .px_2()
                    .pb_1()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(paint(pal().muted))
                    .child("LIBRARY"),
            )
            .child(self.sidebar_entry(
                "sb-all",
                "All media",
                all_n,
                scope_default && f.scope == ViewScope::All,
                SidebarPreset::All,
                cx,
            ))
            .child(self.sidebar_entry(
                "sb-local",
                "On this device",
                local_n,
                scope_default && f.scope == ViewScope::Local,
                SidebarPreset::Local,
                cx,
            ))
            .child(self.sidebar_entry(
                "sb-videos",
                "Videos",
                videos,
                f.kind == MediaFilter::Videos && !f.favorites_only && !f.archived_only,
                SidebarPreset::Videos,
                cx,
            ))
            .child(self.sidebar_entry(
                "sb-photos",
                "Photos",
                photos,
                f.kind == MediaFilter::Photos && !f.favorites_only && !f.archived_only,
                SidebarPreset::Photos,
                cx,
            ))
            .child(self.sidebar_entry(
                "sb-favorites",
                "Favorites",
                favs,
                f.favorites_only,
                SidebarPreset::Favorites,
                cx,
            ))
            .child(self.sidebar_entry(
                "sb-archived",
                "Archived",
                archived,
                f.archived_only,
                SidebarPreset::Archived,
                cx,
            ))
            .when(!cat_facets.is_empty(), |el| {
                let collapsed = self.categories_collapsed;
                el.child(div().h(px(4.0)))
                    .child(self.sidebar_section_header(
                        "sb-categories-toggle",
                        "CATEGORIES",
                        cat_facets.len(),
                        collapsed,
                        cx,
                        Self::toggle_categories_section,
                    ))
                    .when(!collapsed, |el2| {
                        el2.child(
                            div()
                                .id("sb-categories-scroll")
                                .flex_shrink_0()
                                .max_h(px(SIDEBAR_CATEGORIES_MAX_H))
                                .overflow_y_scroll()
                                .flex()
                                .flex_col()
                                .gap_0p5()
                                .children(cat_facets.iter().enumerate().map(
                                    |(idx, (name, count))| {
                                        let active = f
                                            .category_filter
                                            .as_deref()
                                            .is_some_and(|c| c.eq_ignore_ascii_case(name));
                                        let name_click = name.clone();
                                        div()
                                            .id(("sb-category", idx))
                                            .px_2()
                                            .py_1p5()
                                            .rounded_md()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .cursor_pointer()
                                            .bg(paint(if active {
                                                pal().accent_dim
                                            } else {
                                                pal().transparent
                                            }))
                                            .hover(|s| {
                                                s.bg(paint(if active {
                                                    pal().accent_soft
                                                } else {
                                                    pal().surface_2
                                                }))
                                            })
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(paint(if active {
                                                        pal().accent_text
                                                    } else {
                                                        pal().text_2
                                                    }))
                                                    .whitespace_nowrap()
                                                    .overflow_hidden()
                                                    .child(format!("▸ {name}")),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(paint(pal().muted))
                                                    .child(count.to_string()),
                                            )
                                            .on_click(cx.listener(move |app, _, _, cx| {
                                                let next = if app
                                                    .filter
                                                    .category_filter
                                                    .as_deref()
                                                    .is_some_and(|c| {
                                                        c.eq_ignore_ascii_case(&name_click)
                                                    }) {
                                                    None
                                                } else {
                                                    Some(name_click.clone())
                                                };
                                                app.filter.category_filter = next;
                                                app.after_filter_change(cx);
                                            }))
                                    },
                                )),
                        )
                    })
            })
            .when(!tag_facets.is_empty(), |el| {
                let collapsed = self.tags_collapsed;
                el.child(div().h(px(4.0)))
                    .child(self.sidebar_section_header(
                        "sb-tags-toggle",
                        "TAGS",
                        tag_facets.len(),
                        collapsed,
                        cx,
                        Self::toggle_tags_section,
                    ))
                    .when(!collapsed, |el2| {
                        el2.child(
                            div()
                                .id("sb-tags-scroll")
                                .flex_shrink_0()
                                .max_h(px(SIDEBAR_TAGS_MAX_H))
                                .overflow_y_scroll()
                                .flex()
                                .flex_col()
                                .gap_0p5()
                                .children(tag_facets.iter().enumerate().map(
                                    |(idx, (name, count))| {
                                        let active = f
                                            .tag_filter
                                            .as_deref()
                                            .is_some_and(|t| t.eq_ignore_ascii_case(name));
                                        let name_click = name.clone();
                                        div()
                                            .id(("sb-tag", idx))
                                            .px_2()
                                            .py_1p5()
                                            .rounded_md()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .cursor_pointer()
                                            .bg(paint(if active {
                                                pal().accent_dim
                                            } else {
                                                pal().transparent
                                            }))
                                            .hover(|s| {
                                                s.bg(paint(if active {
                                                    pal().accent_soft
                                                } else {
                                                    pal().surface_2
                                                }))
                                            })
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(paint(if active {
                                                        pal().accent_text
                                                    } else {
                                                        pal().text_2
                                                    }))
                                                    .whitespace_nowrap()
                                                    .overflow_hidden()
                                                    .child(format!("#{name}")),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(paint(pal().muted))
                                                    .child(count.to_string()),
                                            )
                                            .on_click(cx.listener(move |app, _, _, cx| {
                                                let next = if app
                                                    .filter
                                                    .tag_filter
                                                    .as_deref()
                                                    .is_some_and(|t| {
                                                        t.eq_ignore_ascii_case(&name_click)
                                                    }) {
                                                    None
                                                } else {
                                                    Some(name_click.clone())
                                                };
                                                app.filter.tag_filter = next;
                                                app.after_filter_change(cx);
                                            }))
                                    },
                                )),
                        )
                    })
            })
            .child(div().h(px(10.0)))
            // ---- Google Photos accounts ----
            .child(
                div()
                    .px_2()
                    .pb_1()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(paint(pal().muted))
                            .child("GOOGLE PHOTOS"),
                    ),
            )
            .children(accounts_snapshot.into_iter().enumerate().map(
                |(idx, (email, count, loading, loaded, error))| {
                    let in_scope =
                        matches!(&f.scope, ViewScope::Account(e) if e.eq_ignore_ascii_case(&email));
                    let display_name = account_display_name(&email).to_string();
                    let initial: String = display_name
                        .chars()
                        .next()
                        .map(|c| c.to_uppercase().collect())
                        .unwrap_or_else(|| "G".to_string());
                    let status_line = if loading {
                        "Syncing…".to_string()
                    } else if let Some(ref err) = error {
                        if err.contains("decrypt") {
                            "Re-add credentials in Settings".to_string()
                        } else {
                            "Error · click to retry".to_string()
                        }
                    } else if loaded {
                        format!("{count} items")
                    } else {
                        "Not loaded".to_string()
                    };
                    let email_for_click = email.clone();
                    div()
                        .id(("sb-account", idx))
                        .flex_shrink_0()
                        .px_2()
                        .py_2()
                        .rounded_md()
                        .flex()
                        .items_center()
                        .gap_2()
                        .cursor_pointer()
                        .bg(paint(if in_scope {
                            pal().accent_dim
                        } else {
                            pal().transparent
                        }))
                        .hover(|s| {
                            s.bg(paint(if in_scope {
                                pal().accent_soft
                            } else {
                                pal().surface_2
                            }))
                        })
                        .child(
                            div()
                                .w(px(26.0))
                                .h(px(26.0))
                                .flex_shrink_0()
                                .rounded_full()
                                .bg(paint(pal().accent))
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_xs()
                                .font_weight(FontWeight::BOLD)
                                .text_color(paint(0xffffff))
                                .child(initial),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(paint(if in_scope {
                                            pal().accent_text
                                        } else {
                                            pal().text
                                        }))
                                        .whitespace_nowrap()
                                        .overflow_hidden()
                                        .child(display_name),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(paint(if error.is_some() {
                                            pal().danger
                                        } else {
                                            pal().muted
                                        }))
                                        .child(status_line),
                                ),
                        )
                        .on_click(cx.listener(move |app, _, _, cx| {
                            app.switch_account(&email_for_click, cx)
                        }))
                },
            ))
            .child(
                div()
                    .id("sb-add-account")
                    .flex_shrink_0()
                    .px_2p5()
                    .py_2()
                    .rounded_md()
                    .border_1()
                    .border_color(paint(pal().border))
                    .border_dashed()
                    .hover(|s| s.bg(paint(pal().surface_2)))
                    .text_xs()
                    .text_color(paint(pal().accent))
                    .cursor_pointer()
                    .child("＋ Add Google Account")
                    .on_click(cx.listener(|app, _, window, cx| app.open_add_account(window, cx))),
            )
            .when_some(album_account, |el, acc_email| {
                el.child(div().h(px(10.0)))
                    .child(self.sidebar_section_header(
                        "sb-albums-toggle",
                        "ALBUMS",
                        albums_snapshot.len(),
                        self.albums_collapsed,
                        cx,
                        Self::toggle_albums_section,
                    ))
                    .when(albums_snapshot.is_empty(), |el| {
                        el.child(
                            div()
                                .px_2p5()
                                .py_1()
                                .text_xs()
                                .text_color(paint(pal().muted))
                                .child(if albums_loading {
                                    "Loading albums…"
                                } else {
                                    "No albums"
                                }),
                        )
                    })
                    .when(!self.albums_collapsed, |el| {
                        el.child(
                            div()
                                .id("sb-albums-scroll")
                                .flex_shrink_0()
                                .max_h(px(SIDEBAR_ALBUMS_MAX_H))
                                .overflow_y_scroll()
                                .flex()
                                .flex_col()
                                .gap_0p5()
                                .children(albums_snapshot.into_iter().enumerate().map(
                                    |(idx, (key, title, count))| {
                            let in_album = matches!(
                                &f.scope,
                                ViewScope::Album { account, key: k, .. }
                                    if account.eq_ignore_ascii_case(&acc_email) && k == &key
                            );
                            let account_click = acc_email.clone();
                            let key_click = key.clone();
                            let title_click = title.clone();
                            div()
                                .id(("sb-album", idx))
                                .flex_shrink_0()
                                .px_2()
                                .py_1p5()
                                .rounded_md()
                                .flex()
                                .items_center()
                                .gap_2()
                                .cursor_pointer()
                                .bg(paint(if in_album {
                                    pal().accent_dim
                                } else {
                                    pal().transparent
                                }))
                                .hover(|s| {
                                    s.bg(paint(if in_album {
                                        pal().accent_soft
                                    } else {
                                        pal().surface_2
                                    }))
                                })
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(paint(if in_album {
                                            pal().accent
                                        } else {
                                            pal().muted
                                        }))
                                        .child("▦"),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_xs()
                                        .text_color(paint(if in_album {
                                            pal().accent_text
                                        } else {
                                            pal().text
                                        }))
                                        .whitespace_nowrap()
                                        .overflow_hidden()
                                        .child(title),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(paint(pal().muted))
                                        .child(format!("{count}")),
                                )
                                .on_click(cx.listener(move |app, _, _, cx| {
                                    app.open_album(
                                        account_click.clone(),
                                        key_click.clone(),
                                        title_click.clone(),
                                        cx,
                                    )
                                }))
                                    },
                                )),
                        )
                    })
            })
            .child(div().h(px(10.0)))
            // ---- Timeline ----
            .when(!months.is_empty(), |el| {
                el.child(
                    div()
                        .px_2()
                        .pb_1()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(paint(pal().muted))
                        .child("TIMELINE"),
                )
                .children(months.iter().enumerate().map(|(idx, anchor)| {
                    let target_y = anchor.y;
                    let label = anchor.label.clone();
                    let count = anchor.count;
                    div()
                        .id(("month-anchor", idx))
                        .px_2p5()
                        .py_1()
                        .rounded_md()
                        .flex()
                        .items_center()
                        .justify_between()
                        .hover(|s| s.bg(paint(pal().surface_2)))
                        .cursor_pointer()
                        .text_xs()
                        .text_color(paint(pal().text_2))
                        .child(label)
                        .child(
                            div()
                                .text_color(paint(pal().muted))
                                .child(format!("{count}")),
                        )
                        .on_click(cx.listener(move |app, _, _, cx| {
                            app.scroll_handle.set_offset(point(px(0.0), px(-target_y)));
                            app.last_scroll_y = target_y;
                            app.schedule_visible_thumbs(cx);
                            cx.notify();
                        }))
                }))
            })
    }

    // -----------------------------------------------------------------------
    // Rendering: wall
    // -----------------------------------------------------------------------

    fn render_empty_wall(&self) -> AnyElement {
        let scope_account = match &self.filter.scope {
            ViewScope::Account(email) => Some(email.clone()),
            ViewScope::Album { account, .. } => Some(account.clone()),
            _ => None,
        };
        let loading_msg = scope_account
            .as_deref()
            .and_then(|email| {
                self.account_index(email)
                    .map(|i| (self.accounts[i].loading, self.accounts[i].error.clone()))
            })
            .or_else(|| {
                if self.filter.scope == ViewScope::All && self.accounts.iter().any(|a| a.loading) {
                    Some((true, None))
                } else {
                    None
                }
            });

        let empty_msg = if let Some((true, _)) = loading_msg {
            "Loading Google Photos library…".to_string()
        } else if let Some((false, Some(err))) = loading_msg {
            format!("Could not load this account: {err}")
        } else if let ViewScope::Album { title, .. } = &self.filter.scope {
            if self.filter.query.trim().is_empty() {
                format!("No items in “{title}”.")
            } else {
                format!(
                    "No items in “{title}” match “{}”.",
                    self.filter.query.trim()
                )
            }
        } else if !self.filter.query.trim().is_empty() {
            format!("No items match “{}”.", self.filter.query.trim())
        } else if self.filter.favorites_only {
            "No favorites here yet. Open a Google Photos item and press ★.".to_string()
        } else if self.filter.archived_only {
            "No archived items here.".to_string()
        } else if self.filter.shared_only {
            "No shared items in this view.".to_string()
        } else if self.filter.has_location {
            "No items with a place name in this view.".to_string()
        } else if self.filter.has_caption {
            "No items with captions in this view.".to_string()
        } else if let Some(tag) = &self.filter.tag_filter {
            format!("No items tagged #{tag} in this view.")
        } else if let Some(cat) = &self.filter.category_filter {
            format!("No items in category “{cat}” in this view.")
        } else {
            match self.filter.kind {
                MediaFilter::Videos => "No videos match the current view.".to_string(),
                MediaFilter::Photos => "No photos match the current view.".to_string(),
                MediaFilter::All => {
                    if matches!(self.filter.scope, ViewScope::Local) || self.accounts.is_empty() {
                        "No media yet. Add a folder or connect Google Photos.".to_string()
                    } else {
                        "No media in this view yet. Add a folder or refresh your account."
                            .to_string()
                    }
                }
            }
        };
        div()
            .id("wall-empty")
            .flex_1()
            .min_h_0()
            .h_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(canvas_bg())
            .text_sm()
            .text_color(paint(pal().muted))
            .child(empty_msg)
            .into_any_element()
    }

    fn render_wall(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let win_size = window.viewport_size();
        let avail_w = (f32::from(win_size.width) - SIDEBAR_WIDTH - 24.0).max(240.0);
        let avail_h =
            (f32::from(win_size.height) - TOPBAR_HEIGHT - TOOLBAR_HEIGHT - STATUSBAR_HEIGHT)
                .max(200.0);

        let old_viewport_h = self.last_viewport_h;
        let mut layout_changed = false;
        if (avail_w - self.last_wall_width).abs() > 24.0 {
            self.recompute_layout(avail_w);
            layout_changed = true;
        }
        self.last_viewport_h = avail_h;

        let scroll_offset = self.scroll_handle.offset();
        let scroll_y = (-f32::from(scroll_offset.y)).max(0.0);
        let scroll_changed = (scroll_y - self.last_scroll_y).abs() > 64.0;
        if scroll_changed {
            self.last_scroll_y = scroll_y;
        }
        if scroll_changed || layout_changed || (avail_h - old_viewport_h).abs() > 32.0 {
            self.schedule_visible_thumbs(cx);
        }

        let view = if self.items.is_empty() {
            self.render_empty_wall()
        } else {
            match self.view_mode {
                ViewMode::ExtraLarge | ViewMode::Large | ViewMode::Medium | ViewMode::Small => {
                    self.render_wall_grid(scroll_y, avail_h, cx)
                }
                ViewMode::Tiles => self.render_tiles(scroll_y, avail_h, avail_w, cx),
                ViewMode::List => self.render_list(scroll_y, avail_h, cx),
                ViewMode::Details => self.render_details(scroll_y, avail_h, cx),
                ViewMode::Content => self.render_content(scroll_y, avail_h, cx),
            }
        };

        // Wall wrapper: flat palette background, optionally with a cached
        // online background image behind a soft readability veil. The inner
        // views are transparent so the image shows through, while the sidebar,
        // top bar and toolbar stay clean opaque surfaces.
        let mut wrap = div()
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(paint(pal().bg));
        if let Some(bg) = self.background_image.as_ref() {
            wrap = wrap
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full()
                        .overflow_hidden()
                        .child(
                            img(ImageSource::Render(bg.clone()))
                                .size_full()
                                .object_fit(ObjectFit::Cover),
                        ),
                )
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full()
                        .bg(rgba((pal().bg << 8) | 0x99)),
                );
        }
        wrap.child(view).into_any_element()
    }

    /// Justified icon grid (Extra large / Large / Medium / Small icons).
    fn render_wall_grid(&self, scroll_y: f32, avail_h: f32, cx: &mut Context<Self>) -> AnyElement {
        let visible_indices = self.layout.visible_tile_indices(scroll_y, avail_h, 320.0);
        let total_h = self.layout.total_height.max(avail_h);
        let layout = self.layout.clone();

        let mut canvas = div().relative().w_full().h(px(total_h)).bg(canvas_bg());

        for (mi, anchor) in layout.months.iter().enumerate() {
            if anchor.y + 40.0 < scroll_y - 320.0 || anchor.y > scroll_y + avail_h + 320.0 {
                continue;
            }
            canvas = canvas.child(
                div()
                    .id(("hdr", mi))
                    .absolute()
                    .left(px(14.0))
                    .top(px(anchor.y + 6.0))
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(paint(pal().text))
                            .child(anchor.label.clone()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(paint(pal().muted))
                            .child(format!("{}", anchor.count)),
                    ),
            );
        }

        for tile_idx in visible_indices {
            let Some(tile) = layout.tiles.get(tile_idx) else {
                continue;
            };
            let Some(wall_item) = self.items.get(tile.item_index) else {
                continue;
            };
            let item_id = tile.item_id;
            let item_index = tile.item_index;
            let is_selected = self.selected.contains(&item_id);
            let is_video = wall_item.is_video();
            let is_cloud = matches!(wall_item, WallItem::Cloud { .. });
            let is_favorite = wall_item.is_favorite();
            let duration = wall_item.duration_ms();
            let thumb_img = match self.thumbs.get(&item_id) {
                Some(ThumbState::Ready(img)) => Some(img.clone()),
                _ => None,
            };

            let mut tile_el = div()
                .id(("tile", item_id as usize))
                .absolute()
                .left(px(tile.x + 12.0))
                .top(px(tile.y))
                .w(px(tile.width))
                .h(px(tile.height))
                .rounded_lg()
                .overflow_hidden()
                .bg(paint(pal().surface_2))
                .border_2()
                .border_color(if is_selected {
                    paint(pal().accent)
                } else {
                    paint(pal().surface_2)
                })
                .cursor_pointer()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |app, ev: &gpui::MouseDownEvent, window, cx| {
                        if ev.click_count >= 2 {
                            app.focus_handle.focus(window, cx);
                            app.open_viewer(item_index, cx);
                            return;
                        }
                        if ev.modifiers.control {
                            if !app.selected.remove(&item_id) {
                                app.selected.insert(item_id);
                            }
                        } else {
                            app.selected.clear();
                            app.selected.insert(item_id);
                        }
                        cx.notify();
                    }),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |app, ev: &gpui::MouseDownEvent, _window, cx| {
                        app.open_context_menu(item_index, item_id, ev.position, cx);
                    }),
                );

            if let Some(render_img) = thumb_img {
                tile_el = tile_el.child(
                    img(ImageSource::Render(render_img))
                        .size_full()
                        .object_fit(ObjectFit::Cover),
                );
            }

            if is_video {
                let badge = if duration > 0 {
                    format!("▶ {}", format_duration(duration))
                } else {
                    "▶".to_string()
                };
                tile_el = tile_el.child(
                    div()
                        .absolute()
                        .right(px(6.0))
                        .bottom(px(6.0))
                        .px_1p5()
                        .py_0p5()
                        .rounded_md()
                        .bg(rgba(pal().badge_bg))
                        .text_xs()
                        .text_color(paint(0xffffff))
                        .child(badge),
                );
            }

            if is_cloud {
                tile_el = tile_el.child(
                    div()
                        .absolute()
                        .left(px(6.0))
                        .top(px(6.0))
                        .w(px(20.0))
                        .h(px(20.0))
                        .rounded_full()
                        .bg(rgba(pal().cloud_badge))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_xs()
                        .text_color(paint(pal().cloud_fg))
                        .child("☁"),
                );
            }

            if is_favorite {
                tile_el = tile_el.child(
                    div()
                        .absolute()
                        .right(px(6.0))
                        .top(px(6.0))
                        .px_1p5()
                        .py_0p5()
                        .rounded_md()
                        .bg(rgba(pal().badge_bg))
                        .text_xs()
                        .text_color(paint(pal().gold))
                        .child("★"),
                );
            }

            canvas = canvas.child(tile_el);
        }

        div()
            .id("wall-scroll")
            .flex_1()
            .min_h_0()
            .h_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll_handle)
            .child(canvas)
            .into_any_element()
    }

    /// Uniform thumbnail cards with name + metadata underneath ("Tiles").
    fn render_tiles(
        &self,
        scroll_y: f32,
        avail_h: f32,
        wall_w: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let cols = Self::tile_grid_cols(wall_w);
        let n = self.items.len();
        let rows = n.div_ceil(cols);
        let row_h = TILES_H + TILES_TEXT_H + TILES_GAP;
        let total_h = (rows as f32 * row_h + 8.0).max(avail_h);
        let first_row = (scroll_y / row_h).floor() as usize;
        let last_row = (((scroll_y + avail_h) / row_h).ceil() as usize).min(rows.saturating_sub(1));
        let mut canvas = div().relative().w_full().h(px(total_h)).bg(canvas_bg());

        for row in first_row..=last_row {
            for col in 0..cols {
                let idx = row * cols + col;
                if idx >= n {
                    break;
                }
                let wall_item = &self.items[idx];
                let item_id = wall_item.id();
                let is_selected = self.selected.contains(&item_id);
                let is_video = wall_item.is_video();
                let is_cloud = matches!(wall_item, WallItem::Cloud { .. });
                let is_favorite = wall_item.is_favorite();
                let duration = wall_item.duration_ms();
                let name = wall_item.name();
                let size = format_bytes(wall_item.size_bytes());
                let sub = if is_video && duration > 0 {
                    format!("{} · {size}", format_duration(duration))
                } else if is_video {
                    format!("Video · {size}")
                } else {
                    format!("Photo · {size}")
                };
                let thumb_img = match self.thumbs.get(&item_id) {
                    Some(ThumbState::Ready(img)) => Some(img.clone()),
                    _ => None,
                };
                let x = 12.0 + col as f32 * (TILES_W + TILES_GAP);
                let y = 8.0 + row as f32 * row_h;

                let mut thumb = div()
                    .relative()
                    .w_full()
                    .h(px(TILES_H))
                    .rounded_lg()
                    .overflow_hidden()
                    .bg(paint(pal().surface_2))
                    .border_2()
                    .border_color(paint(if is_selected {
                        pal().accent
                    } else {
                        pal().surface_2
                    }));
                if let Some(img_r) = thumb_img {
                    thumb = thumb.child(
                        img(ImageSource::Render(img_r))
                            .size_full()
                            .object_fit(ObjectFit::Cover),
                    );
                }
                if is_video {
                    let badge = if duration > 0 {
                        format!("▶ {}", format_duration(duration))
                    } else {
                        "▶".to_string()
                    };
                    thumb = thumb.child(
                        div()
                            .absolute()
                            .right(px(5.0))
                            .bottom(px(5.0))
                            .px_1p5()
                            .py_0p5()
                            .rounded_md()
                            .bg(rgba(pal().badge_bg))
                            .text_xs()
                            .text_color(paint(0xffffff))
                            .child(badge),
                    );
                }
                if is_cloud {
                    thumb = thumb.child(
                        div()
                            .absolute()
                            .left(px(5.0))
                            .top(px(5.0))
                            .w(px(18.0))
                            .h(px(18.0))
                            .rounded_full()
                            .bg(rgba(pal().cloud_badge))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_xs()
                            .text_color(paint(pal().cloud_fg))
                            .child("☁"),
                    );
                }
                if is_favorite {
                    thumb = thumb.child(
                        div()
                            .absolute()
                            .right(px(5.0))
                            .top(px(5.0))
                            .px_1p5()
                            .py_0p5()
                            .rounded_md()
                            .bg(rgba(pal().badge_bg))
                            .text_xs()
                            .text_color(paint(pal().gold))
                            .child("★"),
                    );
                }

                canvas = canvas.child(
                    div()
                        .id(("tile", item_id as usize))
                        .absolute()
                        .left(px(x))
                        .top(px(y))
                        .w(px(TILES_W))
                        .flex()
                        .flex_col()
                        .gap_1()
                        .cursor_pointer()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |app, ev: &gpui::MouseDownEvent, window, cx| {
                                if ev.click_count >= 2 {
                                    app.focus_handle.focus(window, cx);
                                    app.open_viewer(idx, cx);
                                    return;
                                }
                                if ev.modifiers.control {
                                    if !app.selected.remove(&item_id) {
                                        app.selected.insert(item_id);
                                    }
                                } else {
                                    app.selected.clear();
                                    app.selected.insert(item_id);
                                }
                                cx.notify();
                            }),
                        )
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |app, ev: &gpui::MouseDownEvent, _window, cx| {
                                app.open_context_menu(idx, item_id, ev.position, cx);
                            }),
                        )
                        .child(thumb)
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .px_0p5()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(paint(pal().text))
                                        .whitespace_nowrap()
                                        .overflow_hidden()
                                        .child(name),
                                )
                                .child(div().text_xs().text_color(paint(pal().muted)).child(sub)),
                        ),
                );
            }
        }

        div()
            .id("wall-scroll")
            .flex_1()
            .min_h_0()
            .h_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll_handle)
            .child(canvas)
            .into_any_element()
    }

    /// Dense single-line rows ("List").
    fn render_list(&self, scroll_y: f32, avail_h: f32, cx: &mut Context<Self>) -> AnyElement {
        let n = self.items.len();
        let row_h = LIST_ROW_H;
        let total_h = (n as f32 * row_h + 6.0).max(avail_h);
        let first = (scroll_y / row_h).floor() as usize;
        let last = (((scroll_y + avail_h) / row_h).ceil() as usize).min(n - 1);
        let mut canvas = div().relative().w_full().h(px(total_h)).bg(canvas_bg());

        for idx in first..=last {
            let wall_item = &self.items[idx];
            let item_id = wall_item.id();
            let is_selected = self.selected.contains(&item_id);
            let is_video = wall_item.is_video();
            let is_cloud = matches!(wall_item, WallItem::Cloud { .. });
            let name = wall_item.name();
            let date = format_date_compact(wall_item.display_date());
            let size = format_bytes(wall_item.size_bytes());
            let duration = wall_item.duration_ms();
            let thumb_img = match self.thumbs.get(&item_id) {
                Some(ThumbState::Ready(img)) => Some(img.clone()),
                _ => None,
            };
            let mut thumb = div()
                .w(px(42.0))
                .h(px(26.0))
                .flex_shrink_0()
                .rounded_sm()
                .overflow_hidden()
                .bg(paint(pal().surface_2));
            if let Some(t) = thumb_img {
                thumb = thumb.child(
                    img(ImageSource::Render(t))
                        .size_full()
                        .object_fit(ObjectFit::Cover),
                );
            }

            canvas = canvas.child(
                div()
                    .id(("row", item_id as usize))
                    .absolute()
                    .left(px(8.0))
                    .right(px(8.0))
                    .top(px(idx as f32 * row_h))
                    .h(px(row_h - 2.0))
                    .px_2()
                    .rounded_md()
                    .flex()
                    .items_center()
                    .gap_2()
                    .cursor_pointer()
                    .bg(paint(if is_selected {
                        pal().accent_dim
                    } else {
                        pal().transparent
                    }))
                    .hover(|s| s.bg(paint(pal().surface_2)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |app, ev: &gpui::MouseDownEvent, window, cx| {
                            if ev.click_count >= 2 {
                                app.focus_handle.focus(window, cx);
                                app.open_viewer(idx, cx);
                                return;
                            }
                            if ev.modifiers.control {
                                if !app.selected.remove(&item_id) {
                                    app.selected.insert(item_id);
                                }
                            } else {
                                app.selected.clear();
                                app.selected.insert(item_id);
                            }
                            cx.notify();
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |app, ev: &gpui::MouseDownEvent, _window, cx| {
                            app.open_context_menu(idx, item_id, ev.position, cx);
                        }),
                    )
                    .child(thumb)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(paint(pal().text))
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .child(name),
                    )
                    .when(is_video && duration > 0, |el| {
                        el.child(
                            div()
                                .text_xs()
                                .text_color(paint(pal().muted))
                                .child(format_duration(duration)),
                        )
                    })
                    .when(is_cloud, |el| {
                        el.child(div().text_xs().text_color(paint(pal().cloud_fg)).child("☁"))
                    })
                    .child(
                        div()
                            .w(px(118.0))
                            .text_xs()
                            .text_color(paint(pal().muted))
                            .child(date),
                    )
                    .child(
                        div()
                            .w(px(80.0))
                            .flex()
                            .justify_end()
                            .text_xs()
                            .text_color(paint(pal().muted))
                            .child(size),
                    ),
            );
        }

        div()
            .id("wall-scroll")
            .flex_1()
            .min_h_0()
            .h_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll_handle)
            .child(canvas)
            .into_any_element()
    }

    /// Details table with a sticky, sortable header (Name / Date / Type / Size / Account).
    fn render_details(&self, scroll_y: f32, avail_h: f32, cx: &mut Context<Self>) -> AnyElement {
        let n = self.items.len();
        let row_h = DETAILS_ROW_H;
        let total_h = (n as f32 * row_h + 6.0).max((avail_h - 34.0).max(80.0));
        let rows_view_h = (avail_h - 34.0).max(80.0);
        let first = (scroll_y / row_h).floor() as usize;
        let last = (((scroll_y + rows_view_h) / row_h).ceil() as usize).min(n - 1);

        let name_arrow = match self.filter.sort {
            SortMode::NameAsc => "▲",
            SortMode::NameDesc => "▼",
            _ => "",
        };
        let date_arrow = match self.filter.sort {
            SortMode::Newest => "▼",
            SortMode::Oldest => "▲",
            _ => "",
        };
        let size_arrow = match self.filter.sort {
            SortMode::Largest => "▼",
            SortMode::Smallest => "▲",
            _ => "",
        };
        let res_arrow = match self.filter.sort {
            SortMode::ResolutionDesc => "▼",
            SortMode::ResolutionAsc => "▲",
            _ => "",
        };

        let header = div()
            .h(px(34.0))
            .flex_shrink_0()
            .px_3()
            .flex()
            .items_center()
            .gap_2()
            .bg(paint(pal().surface))
            .border_b_1()
            .border_color(paint(pal().border))
            .text_xs()
            .text_color(paint(pal().muted))
            .child(div().w(px(46.0)))
            .child(
                div()
                    .id("dth-name")
                    .flex_1()
                    .min_w_0()
                    .px_1p5()
                    .py_1()
                    .rounded_sm()
                    .cursor_pointer()
                    .hover(|s| s.bg(paint(pal().surface_2)))
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(format!("Name {name_arrow}"))
                    .on_click(cx.listener(|app, _, _, cx| {
                        let next = if app.filter.sort == SortMode::NameAsc {
                            SortMode::NameDesc
                        } else {
                            SortMode::NameAsc
                        };
                        app.set_sort(next, cx);
                    })),
            )
            .child(
                div()
                    .id("dth-date")
                    .w(px(128.0))
                    .px_1p5()
                    .py_1()
                    .rounded_sm()
                    .cursor_pointer()
                    .hover(|s| s.bg(paint(pal().surface_2)))
                    .child(format!("Date {date_arrow}"))
                    .on_click(cx.listener(|app, _, _, cx| {
                        let next = if app.filter.sort == SortMode::Newest {
                            SortMode::Oldest
                        } else {
                            SortMode::Newest
                        };
                        app.set_sort(next, cx);
                    })),
            )
            .child(div().w(px(108.0)).px_1p5().child("Type"))
            .child(
                div()
                    .id("dth-res")
                    .w(px(102.0))
                    .px_1p5()
                    .py_1()
                    .rounded_sm()
                    .cursor_pointer()
                    .hover(|s| s.bg(paint(pal().surface_2)))
                    .child(format!("Resolution {res_arrow}"))
                    .on_click(cx.listener(|app, _, _, cx| {
                        let next = match app.filter.sort {
                            SortMode::ResolutionDesc => SortMode::ResolutionAsc,
                            SortMode::ResolutionAsc => SortMode::ResolutionDesc,
                            _ => SortMode::ResolutionDesc,
                        };
                        app.set_sort(next, cx);
                    })),
            )
            .child(
                div()
                    .id("dth-size")
                    .w(px(84.0))
                    .px_1p5()
                    .py_1()
                    .rounded_sm()
                    .cursor_pointer()
                    .hover(|s| s.bg(paint(pal().surface_2)))
                    .flex()
                    .justify_end()
                    .child(format!("Size {size_arrow}"))
                    .on_click(cx.listener(|app, _, _, cx| {
                        let next = if app.filter.sort == SortMode::Largest {
                            SortMode::Smallest
                        } else {
                            SortMode::Largest
                        };
                        app.set_sort(next, cx);
                    })),
            )
            .child(div().w(px(170.0)).px_1p5().child("Account"));

        let mut canvas = div().relative().w_full().h(px(total_h)).bg(canvas_bg());

        for idx in first..=last {
            let wall_item = &self.items[idx];
            let item_id = wall_item.id();
            let is_selected = self.selected.contains(&item_id);
            let is_video = wall_item.is_video();
            let cloud = wall_item.as_cloud();
            let name = wall_item.name();
            let date = format_date_compact(wall_item.display_date());
            let size = format_bytes(wall_item.size_bytes());
            let resolution_label = {
                let (w, h) = wall_item.width_height();
                if w > 0 && h > 0 {
                    format!("{w}×{h}")
                } else {
                    "—".to_string()
                }
            };
            let type_label = if is_video {
                match cloud.and_then(|g| g.extension()) {
                    Some(ext) => format!("Video · {}", ext.to_uppercase()),
                    None => "Video".to_string(),
                }
            } else {
                match cloud.and_then(|g| g.extension()) {
                    Some(ext) => format!("Photo · {}", ext.to_uppercase()),
                    None => "Photo".to_string(),
                }
            };
            let account_label = wall_item
                .cloud_account()
                .map(str::to_string)
                .unwrap_or_else(|| "This device".to_string());
            let thumb_img = match self.thumbs.get(&item_id) {
                Some(ThumbState::Ready(img)) => Some(img.clone()),
                _ => None,
            };
            let mut thumb = div()
                .w(px(44.0))
                .h(px(28.0))
                .flex_shrink_0()
                .rounded_sm()
                .overflow_hidden()
                .bg(paint(pal().surface_2));
            if let Some(t) = thumb_img {
                thumb = thumb.child(
                    img(ImageSource::Render(t))
                        .size_full()
                        .object_fit(ObjectFit::Cover),
                );
            }

            canvas = canvas.child(
                div()
                    .id(("row", item_id as usize))
                    .absolute()
                    .left(px(8.0))
                    .right(px(8.0))
                    .top(px(idx as f32 * row_h))
                    .h(px(row_h - 2.0))
                    .px_2()
                    .rounded_md()
                    .flex()
                    .items_center()
                    .gap_2()
                    .cursor_pointer()
                    .bg(paint(if is_selected {
                        pal().accent_dim
                    } else {
                        pal().transparent
                    }))
                    .hover(|s| s.bg(paint(pal().surface_2)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |app, ev: &gpui::MouseDownEvent, window, cx| {
                            if ev.click_count >= 2 {
                                app.focus_handle.focus(window, cx);
                                app.open_viewer(idx, cx);
                                return;
                            }
                            if ev.modifiers.control {
                                if !app.selected.remove(&item_id) {
                                    app.selected.insert(item_id);
                                }
                            } else {
                                app.selected.clear();
                                app.selected.insert(item_id);
                            }
                            cx.notify();
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |app, ev: &gpui::MouseDownEvent, _window, cx| {
                            app.open_context_menu(idx, item_id, ev.position, cx);
                        }),
                    )
                    .child(thumb)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(paint(pal().text))
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(name),
                    )
                    .child(
                        div()
                            .w(px(128.0))
                            .text_xs()
                            .text_color(paint(pal().muted))
                            .whitespace_nowrap()
                            .child(date),
                    )
                    .child(
                        div()
                            .w(px(108.0))
                            .text_xs()
                            .text_color(paint(pal().muted))
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .child(type_label),
                    )
                    .child(
                        div()
                            .w(px(102.0))
                            .text_xs()
                            .text_color(paint(pal().muted))
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .child(resolution_label),
                    )
                    .child(
                        div()
                            .w(px(84.0))
                            .flex()
                            .justify_end()
                            .text_xs()
                            .text_color(paint(pal().muted))
                            .child(size),
                    )
                    .child(
                        div()
                            .w(px(170.0))
                            .text_xs()
                            .text_color(paint(pal().muted))
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .child(account_label),
                    ),
            );
        }

        div()
            .flex_1()
            .min_h_0()
            .h_full()
            .flex()
            .flex_col()
            .bg(canvas_bg())
            .child(header)
            .child(
                div()
                    .id("wall-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll_handle)
                    .child(canvas),
            )
            .into_any_element()
    }

    /// Large rows with thumbnail, name, caption/place and metadata ("Content").
    fn render_content(
        &mut self,
        scroll_y: f32,
        avail_h: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let n = self.items.len();
        let row_h = CONTENT_ROW_H + CONTENT_GAP;
        let total_h = (n as f32 * row_h + 8.0).max(avail_h);
        let first = (scroll_y / row_h).floor() as usize;
        let last = (((scroll_y + avail_h) / row_h).ceil() as usize).min(n - 1);

        let mut canvas = div().relative().w_full().h(px(total_h)).bg(canvas_bg());

        for idx in first..=last {
            let wall_item = &self.items[idx];
            let item_id = wall_item.id();
            let is_selected = self.selected.contains(&item_id);
            let is_video = wall_item.is_video();
            let is_favorite = wall_item.is_favorite();
            let is_cloud = matches!(wall_item, WallItem::Cloud { .. });
            let name = wall_item.name();
            let caption = wall_item.caption().map(str::to_string);
            let place = wall_item.location_name().map(str::to_string);
            let date = format_date_short(wall_item.display_date());
            let size = format_bytes(wall_item.size_bytes());
            let duration = wall_item.duration_ms();
            let kind = if is_video { "Video" } else { "Photo" };
            let account = wall_item.cloud_account().map(str::to_string);
            let mut meta = format!("{kind} · {date} · {size}");
            if is_video && duration > 0 {
                meta = format!("{kind} {} · {date} · {size}", format_duration(duration));
            }
            if let Some(acc) = &account {
                meta = format!("{meta} · ☁ {acc}");
            }
            let thumb_img = match self.thumbs.get(&item_id) {
                Some(ThumbState::Ready(img)) => Some(img.clone()),
                _ => None,
            };

            let mut thumb = div()
                .relative()
                .w(px(104.0))
                .h(px(62.0))
                .flex_shrink_0()
                .rounded_md()
                .overflow_hidden()
                .bg(paint(pal().surface_2));
            if let Some(t) = thumb_img {
                thumb = thumb.child(
                    img(ImageSource::Render(t))
                        .size_full()
                        .object_fit(ObjectFit::Cover),
                );
            }
            if is_video {
                let badge = if duration > 0 {
                    format!("▶ {}", format_duration(duration))
                } else {
                    "▶".to_string()
                };
                thumb = thumb.child(
                    div()
                        .absolute()
                        .right(px(4.0))
                        .bottom(px(4.0))
                        .px_1p5()
                        .py_0p5()
                        .rounded_sm()
                        .bg(rgba(pal().badge_bg))
                        .text_xs()
                        .text_color(paint(0xffffff))
                        .child(badge),
                );
            }

            canvas = canvas.child(
                div()
                    .id(("row", item_id as usize))
                    .absolute()
                    .left(px(12.0))
                    .right(px(12.0))
                    .top(px(8.0 + idx as f32 * row_h))
                    .h(px(CONTENT_ROW_H))
                    .px_2()
                    .rounded_lg()
                    .flex()
                    .items_center()
                    .gap_3()
                    .cursor_pointer()
                    .bg(paint(if is_selected {
                        pal().accent_dim
                    } else {
                        pal().surface
                    }))
                    .hover(|s| s.bg(paint(pal().surface_2)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |app, ev: &gpui::MouseDownEvent, window, cx| {
                            if ev.click_count >= 2 {
                                app.focus_handle.focus(window, cx);
                                app.open_viewer(idx, cx);
                                return;
                            }
                            if ev.modifiers.control {
                                if !app.selected.remove(&item_id) {
                                    app.selected.insert(item_id);
                                }
                            } else {
                                app.selected.clear();
                                app.selected.insert(item_id);
                            }
                            cx.notify();
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |app, ev: &gpui::MouseDownEvent, _window, cx| {
                            app.open_context_menu(idx, item_id, ev.position, cx);
                        }),
                    )
                    .child(thumb)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(paint(pal().text))
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .child(name),
                            )
                            .when_some(caption, |el, cap| {
                                el.child(
                                    div()
                                        .text_xs()
                                        .text_color(paint(pal().text_2))
                                        .whitespace_nowrap()
                                        .overflow_hidden()
                                        .text_ellipsis()
                                        .child(cap),
                                )
                            })
                            .when_some(place, |el, loc| {
                                el.child(
                                    div()
                                        .text_xs()
                                        .text_color(paint(pal().muted))
                                        .whitespace_nowrap()
                                        .overflow_hidden()
                                        .text_ellipsis()
                                        .child(format!("Place · {loc}")),
                                )
                            })
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(paint(pal().muted))
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .child(meta),
                            ),
                    )
                    .when(is_favorite, |el| {
                        el.child(
                            div()
                                .px_2()
                                .text_sm()
                                .text_color(paint(pal().gold))
                                .child("★"),
                        )
                    })
                    .when(is_cloud && !is_favorite, |el| {
                        el.child(
                            div()
                                .px_2()
                                .text_sm()
                                .text_color(paint(pal().cloud_fg))
                                .child("☁"),
                        )
                    }),
            );
        }
        div()
            .id("wall-scroll")
            .flex_1()
            .min_h_0()
            .h_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll_handle)
            .child(canvas)
            .into_any_element()
    }

    // -----------------------------------------------------------------------
    // Rendering: status bar
    // -----------------------------------------------------------------------

    fn render_status_bar(&self, _cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let cloud_n: usize = self
            .accounts
            .iter()
            .map(|a| a.items.iter().filter(|i| i.is_canonical).count())
            .sum();
        let active_loading = self
            .account_index(&self.settings.active_google_account)
            .map(|i| self.accounts[i].loading)
            .unwrap_or(false);
        div()
            .h(px(STATUSBAR_HEIGHT))
            .flex_shrink_0()
            .w_full()
            .px_3()
            .flex()
            .items_center()
            .justify_between()
            .bg(paint(pal().surface))
            .border_t_1()
            .border_color(paint(pal().border))
            .child(
                div()
                    .text_xs()
                    .text_color(paint(if self.status_is_error {
                        pal().danger
                    } else {
                        pal().muted
                    }))
                    .child(self.status_text.clone()),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(paint(pal().muted))
                    .child(format!(
                        "{} local · {cloud_n} cloud{}",
                        self.local_items.len(),
                        if active_loading { " · syncing…" } else { "" }
                    )),
            )
    }

    // -----------------------------------------------------------------------
    // Rendering: popup menus
    // -----------------------------------------------------------------------

    /// Transparent full-window layer behind popup menus so clicking anywhere
    /// else closes them (including the button that opened the menu).
    fn render_menu_backdrop(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        if self.add_account.is_some()
            || (!self.sort_menu_open
                && !self.account_menu_open
                && !self.view_menu_open
                && self.context_menu.is_none())
        {
            return None;
        }
        Some(
            div()
                .id("menu-backdrop")
                .occlude()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|app, _, _, cx| {
                        app.sort_menu_open = false;
                        app.account_menu_open = false;
                        app.view_menu_open = false;
                        app.context_menu = None;
                        cx.notify();
                    }),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|app, _, _, cx| {
                        app.context_menu = None;
                        cx.notify();
                    }),
                ),
        )
    }

    /// Windows-Explorer-style "View" flyout.
    fn render_view_menu(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        if !self.view_menu_open || self.add_account.is_some() {
            return None;
        }
        let current = self.view_mode;
        Some(
            div()
                .id("view-menu")
                .occlude()
                .absolute()
                .top(px(TOPBAR_HEIGHT + TOOLBAR_HEIGHT + 4.0))
                .right(px(232.0))
                .w(px(240.0))
                .p_1p5()
                .rounded_lg()
                .shadow_lg()
                .bg(paint(pal().surface_2))
                .border_1()
                .border_color(paint(pal().border))
                .flex()
                .flex_col()
                .gap_1()
                .children(ViewMode::ALL.iter().enumerate().map(|(idx, &mode)| {
                    let selected = mode == current;
                    div()
                        .id(("view-option", idx))
                        .px_2p5()
                        .py_2()
                        .rounded_md()
                        .flex()
                        .items_center()
                        .gap_3()
                        .cursor_pointer()
                        .bg(paint(if selected {
                            pal().accent_dim
                        } else {
                            pal().transparent
                        }))
                        .hover(|s| s.bg(paint(pal().surface_3)))
                        .text_xs()
                        .text_color(paint(if selected {
                            pal().accent_text
                        } else {
                            pal().text
                        }))
                        .child(
                            div()
                                .w(px(16.0))
                                .text_color(paint(if selected {
                                    pal().accent
                                } else {
                                    pal().muted
                                }))
                                .child(if selected { "●" } else { "" }),
                        )
                        .child(
                            div()
                                .w(px(16.0))
                                .text_sm()
                                .text_color(paint(pal().muted))
                                .child(mode.glyph()),
                        )
                        .child(mode.label())
                        .on_click(cx.listener(move |app, _, _, cx| app.set_view_mode(mode, cx)))
                })),
        )
    }

    fn render_sort_menu(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        if !self.sort_menu_open || self.add_account.is_some() {
            return None;
        }
        let current = self.filter.sort;
        Some(
            div()
                .id("sort-menu")
                .occlude()
                .absolute()
                .top(px(TOPBAR_HEIGHT + TOOLBAR_HEIGHT + 4.0))
                .right(px(12.0))
                .w(px(210.0))
                .p_1p5()
                .rounded_lg()
                .shadow_lg()
                .bg(paint(pal().surface_2))
                .border_1()
                .border_color(paint(pal().border))
                .flex()
                .flex_col()
                .gap_1()
                .children(SortMode::ALL.iter().enumerate().map(|(idx, &mode)| {
                    let selected = mode == current;
                    div()
                        .id(("sort-option", idx))
                        .px_2p5()
                        .py_1p5()
                        .rounded_md()
                        .flex()
                        .items_center()
                        .justify_between()
                        .cursor_pointer()
                        .bg(paint(if selected {
                            pal().accent_dim
                        } else {
                            pal().transparent
                        }))
                        .hover(|s| s.bg(paint(pal().surface_3)))
                        .text_xs()
                        .text_color(paint(if selected {
                            pal().accent_text
                        } else {
                            pal().text
                        }))
                        .child(mode.label())
                        .when(selected, |el| {
                            el.child(div().text_color(paint(pal().accent)).child("✓"))
                        })
                        .on_click(cx.listener(move |app, _, _, cx| app.set_sort(mode, cx)))
                })),
        )
    }

    fn render_account_menu(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        if !self.account_menu_open || self.add_account.is_some() {
            return None;
        }
        let active = self.settings.active_google_account.clone();
        let accounts: Vec<(String, usize, bool, Option<String>)> = self
            .accounts
            .iter()
            .map(|a| {
                (
                    a.email.clone(),
                    a.items.iter().filter(|i| i.is_canonical).count(),
                    a.loading,
                    a.error.clone(),
                )
            })
            .collect();
        Some(
            div()
                .id("account-menu")
                .occlude()
                .absolute()
                .top(px(TOPBAR_HEIGHT + 4.0))
                .right(px(12.0))
                .w(px(320.0))
                .p_2()
                .rounded_lg()
                .shadow_lg()
                .bg(paint(pal().surface_2))
                .border_1()
                .border_color(paint(pal().border))
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .px_2()
                        .py_1()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(paint(pal().muted))
                        .child("GOOGLE ACCOUNTS"),
                )
                .children(accounts.into_iter().enumerate().map(
                    |(idx, (email, count, loading, error))| {
                        let is_active = email.eq_ignore_ascii_case(&active);
                        let email_for_click = email.clone();
                        let display_name = account_display_name(&email).to_string();
                        let sub = if loading {
                            "Syncing…".to_string()
                        } else if let Some(ref err) = error {
                            if err.contains("decrypt") {
                                "Re-add credentials in Settings".to_string()
                            } else {
                                "Error · click to retry".to_string()
                            }
                        } else {
                            format!("{count} items")
                        };
                        div()
                            .id(("account-menu-item", idx))
                            .px_2()
                            .py_2()
                            .rounded_md()
                            .flex()
                            .items_center()
                            .gap_2()
                            .cursor_pointer()
                            .bg(paint(if is_active {
                                pal().accent_dim
                            } else {
                                pal().transparent
                            }))
                            .hover(|s| s.bg(paint(pal().surface_3)))
                            .child(div().w(px(8.0)).h(px(8.0)).rounded_full().bg(paint(
                                if is_active {
                                    pal().accent
                                } else {
                                    pal().border
                                },
                            )))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .text_sm()
                                            .text_color(paint(pal().text))
                                            .whitespace_nowrap()
                                            .overflow_hidden()
                                            .child(display_name),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(paint(if error.is_some() {
                                                pal().danger
                                            } else {
                                                pal().muted
                                            }))
                                            .child(sub),
                                    ),
                            )
                            .when(is_active, |el| {
                                el.child(div().text_xs().text_color(paint(pal().accent)).child("✓"))
                            })
                            .on_click(cx.listener(move |app, _, _, cx| {
                                app.switch_account(&email_for_click, cx)
                            }))
                    },
                ))
                .child(div().h(px(1.0)).my_1().bg(paint(pal().border)))
                .child(
                    div()
                        .id("account-menu-add")
                        .px_2p5()
                        .py_2()
                        .rounded_md()
                        .hover(|s| s.bg(paint(pal().surface_3)))
                        .text_xs()
                        .text_color(paint(pal().accent))
                        .cursor_pointer()
                        .child("＋ Add Google Account…")
                        .on_click(
                            cx.listener(|app, _, window, cx| app.open_add_account(window, cx)),
                        ),
                )
                .child(
                    div()
                        .id("account-menu-refresh")
                        .px_2p5()
                        .py_2()
                        .rounded_md()
                        .hover(|s| s.bg(paint(pal().surface_3)))
                        .text_xs()
                        .text_color(paint(pal().text))
                        .cursor_pointer()
                        .child("↻ Refresh current account")
                        .on_click(cx.listener(|app, _, _, cx| app.refresh_active_account(cx))),
                ),
        )
    }

    // -----------------------------------------------------------------------
    // Rendering: add-account modal
    // -----------------------------------------------------------------------

    fn settings_heading(title: &'static str, subtitle: &'static str) -> impl IntoElement + use<> {
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .text_base()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(paint(pal().text))
                    .child(title),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(paint(pal().muted))
                    .child(subtitle),
            )
    }

    fn settings_section_label(label: &'static str) -> impl IntoElement + use<> {
        div()
            .text_xs()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(paint(pal().muted))
            .child(label)
    }

    fn render_settings_appearance(&self, cx: &mut Context<Self>) -> AnyElement {
        let mode = self.theme_mode();
        let family = self.theme_family();
        let dark_now = self.effective_dark();

        let mut mode_buttons = div().flex().gap_2();
        for m in ThemeMode::ALL {
            let active = m == mode;
            let desc = match m {
                ThemeMode::System => {
                    if self.system_dark {
                        "Following system · currently Dark"
                    } else {
                        "Following system · currently Light"
                    }
                }
                ThemeMode::Light => "Always use the light palette",
                ThemeMode::Dark => "Always use the dark palette",
            };
            let card = div()
                .id(("theme-mode", m as usize))
                .flex_1()
                .px_4()
                .py_3()
                .rounded_lg()
                .border_1()
                .border_color(paint(if active { pal().accent } else { pal().border }))
                .bg(paint(if active {
                    pal().accent_dim
                } else {
                    pal().surface_2
                }))
                .hover(|s| {
                    s.bg(paint(if active {
                        pal().accent_dim
                    } else {
                        pal().surface_3
                    }))
                })
                .cursor_pointer()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(paint(if active {
                                    pal().accent_text
                                } else {
                                    pal().text
                                }))
                                .child(m.label()),
                        )
                        .when(active, |el| {
                            el.child(div().text_xs().text_color(paint(pal().accent)).child("●"))
                        }),
                )
                .child(div().text_xs().text_color(paint(pal().muted)).child(desc))
                .on_click(cx.listener(move |app, _, _, cx| app.set_theme_mode(m, cx)));
            mode_buttons = mode_buttons.child(card);
        }

        let mut family_cards = div().flex().flex_wrap().gap_3();
        for f in ThemeFamily::ALL {
            let active = f == family;
            let (bg, surface, accent) = f.swatches(dark_now);
            let preview = div()
                .h(px(68.0))
                .w_full()
                .rounded_md()
                .bg(paint(bg))
                .border_1()
                .border_color(paint(pal().border))
                .p_2()
                .flex()
                .gap_2()
                .child(div().w(px(38.0)).h_full().rounded_sm().bg(paint(surface)))
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .justify_center()
                        .gap_2()
                        .child(
                            div()
                                .h(px(8.0))
                                .w(px(72.0))
                                .rounded_full()
                                .bg(paint(accent)),
                        )
                        .child(
                            div()
                                .h(px(6.0))
                                .w(px(104.0))
                                .rounded_full()
                                .bg(paint(accent))
                                .opacity(0.45),
                        )
                        .child(
                            div()
                                .h(px(6.0))
                                .w(px(52.0))
                                .rounded_full()
                                .bg(paint(surface)),
                        ),
                )
                .child(
                    div()
                        .w(px(18.0))
                        .h(px(18.0))
                        .rounded_full()
                        .bg(paint(accent)),
                );
            let card = div()
                .id(("theme-family", f as usize))
                .w(px(286.0))
                .p_3()
                .rounded_lg()
                .border_1()
                .border_color(paint(if active { pal().accent } else { pal().border }))
                .bg(paint(if active {
                    pal().accent_dim
                } else {
                    pal().surface_2
                }))
                .hover(|s| {
                    s.bg(paint(if active {
                        pal().accent_dim
                    } else {
                        pal().surface_3
                    }))
                })
                .cursor_pointer()
                .flex()
                .flex_col()
                .gap_2()
                .child(preview)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(paint(if active {
                                    pal().accent_text
                                } else {
                                    pal().text
                                }))
                                .child(f.label()),
                        )
                        .when(active, |el| {
                            el.child(
                                div()
                                    .text_xs()
                                    .text_color(paint(pal().accent))
                                    .child("Selected"),
                            )
                        }),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(paint(pal().muted))
                        .child(f.description()),
                )
                .on_click(cx.listener(move |app, _, _, cx| app.set_theme_family(f, cx)));
            family_cards = family_cards.child(card);
        }

        div()
            .flex()
            .flex_col()
            .gap_5()
            .child(Self::settings_heading(
                "Appearance",
                "System follows your OS light/dark setting automatically. Every theme includes both light and dark palettes.",
            ))
            .child(Self::settings_section_label("APPEARANCE MODE"))
            .child(mode_buttons)
            .child(Self::settings_section_label("THEME"))
            .child(family_cards)
            .child(Self::settings_section_label("BACKGROUND IMAGE"))
            .child(self.render_settings_background(cx))
            .into_any_element()
    }

    /// Settings → Appearance → Background image: Bing's daily photo or a
    /// custom image URL, fetched on demand and cached in the app data folder.
    fn render_settings_background(&self, cx: &mut Context<Self>) -> AnyElement {
        let source = self.settings.background_url.trim().to_string();
        let source_label = if source.is_empty() {
            "Solid theme background".to_string()
        } else if source.eq_ignore_ascii_case("bing-daily") {
            "Bing Daily Photo (1920×1080)".to_string()
        } else {
            source.clone()
        };
        let status_line = if self.background_loading {
            ("Fetching background image…".to_string(), pal().muted)
        } else if let Some(err) = &self.background_error {
            (format!("Could not load background: {err}"), pal().danger)
        } else if self.background_image.is_some() {
            (
                "Background active — cached locally".to_string(),
                pal().muted,
            )
        } else if source.is_empty() {
            (
                "No image — the library uses the flat theme colour".to_string(),
                pal().muted,
            )
        } else {
            ("Not loaded yet".to_string(), pal().muted)
        };
        let draft = self.background_url_draft.clone();

        div()
            .px_4()
            .py_3()
            .rounded_lg()
            .bg(paint(pal().surface_2))
            .border_1()
            .border_color(paint(pal().border))
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .text_xs()
                    .text_color(paint(pal().muted))
                    .child("Optional photo behind the library wall. The rest of the interface stays flat and minimal. Images are downloaded only on request (or if the local cache is missing), capped at 16 MB and cached in the app data folder."),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(paint(pal().text))
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(source_label),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(paint(status_line.1))
                            .child(status_line.0),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .id("settings-bg-bing")
                            .px_3()
                            .py_1p5()
                            .rounded_md()
                            .bg(paint(pal().accent))
                            .hover(|s| s.bg(paint(pal().accent_hover)))
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(paint(0xffffff))
                            .cursor_pointer()
                            .child("Bing Daily Photo")
                            .on_click(cx.listener(|app, _, _, cx| app.set_bing_background(cx))),
                    )
                    .child(
                        div()
                            .id("settings-bg-clear")
                            .px_3()
                            .py_1p5()
                            .rounded_md()
                            .bg(paint(pal().surface))
                            .border_1()
                            .border_color(paint(pal().border))
                            .hover(|s| s.bg(paint(pal().surface_3)))
                            .text_xs()
                            .text_color(paint(pal().text))
                            .cursor_pointer()
                            .child("Clear")
                            .on_click(cx.listener(|app, _, _, cx| app.clear_background(cx))),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .id("background-url-input")
                            .flex_1()
                            .min_w_0()
                            .track_focus(&self.background_focus)
                            .px_3()
                            .py_2()
                            .rounded_md()
                            .bg(paint(pal().surface))
                            .border_1()
                            .border_color(paint(pal().border))
                            .text_xs()
                            .text_color(paint(pal().text))
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|app, _, window, cx| {
                                    app.background_focus.focus(window, cx);
                                    cx.notify();
                                }),
                            )
                            .on_key_down(cx.listener(Self::handle_background_url_key))
                            .when(draft.is_empty(), |el| {
                                el.child(
                                    div()
                                        .text_color(paint(pal().muted))
                                        .child("or paste an image URL (https://…)"),
                                )
                            })
                            .when(!draft.is_empty(), |el| el.child(format!("{draft}▏"))),
                    )
                    .child(
                        div()
                            .id("settings-bg-apply")
                            .px_3()
                            .py_1p5()
                            .rounded_md()
                            .bg(paint(pal().surface))
                            .border_1()
                            .border_color(paint(pal().border))
                            .hover(|s| s.bg(paint(pal().surface_3)))
                            .text_xs()
                            .text_color(paint(pal().text))
                            .cursor_pointer()
                            .child("Fetch URL")
                            .on_click(cx.listener(|app, _, _, cx| {
                                app.apply_background_url_draft(cx)
                            })),
                    ),
            )
            .into_any_element()
    }

    fn render_settings_playback(&self, cx: &mut Context<Self>) -> AnyElement {
        let current_q = self.settings.video_quality.trim().to_ascii_lowercase();
        let current_q = if current_q.is_empty() {
            "auto".to_string()
        } else {
            current_q
        };
        let options: [(&'static str, &'static str, &'static str); 7] = [
            (
                "auto",
                "Auto",
                "Best stream quality for the viewer size (up to 1080p)",
            ),
            (
                "original",
                "Original",
                "Download and play the full-resolution original (up to 8K)",
            ),
            ("1080", "1080p", "Full HD - highest detail (stream)"),
            ("720", "720p", "HD - balanced quality and data use (stream)"),
            ("480", "480p", "SD - saves data (stream)"),
            ("360", "360p", "Low bandwidth (stream)"),
            ("240", "240p", "Lowest bandwidth (stream)"),
        ];
        let mut list = div().flex().flex_col().gap_2();
        for (idx, (value, label, desc)) in options.into_iter().enumerate() {
            let selected = current_q == value;
            let row = div()
                .id(("quality-pref", idx))
                .px_4()
                .py_3()
                .rounded_lg()
                .border_1()
                .border_color(paint(if selected { pal().accent } else { pal().border }))
                .bg(paint(if selected {
                    pal().accent_dim
                } else {
                    pal().surface_2
                }))
                .hover(|s| {
                    s.bg(paint(if selected {
                        pal().accent_dim
                    } else {
                        pal().surface_3
                    }))
                })
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(paint(if selected {
                                    pal().accent_text
                                } else {
                                    pal().text
                                }))
                                .child(label),
                        )
                        .child(div().text_xs().text_color(paint(pal().muted)).child(desc)),
                )
                .when(selected, |el| {
                    el.child(
                        div()
                            .text_sm()
                            .text_color(paint(pal().accent))
                            .child("Selected"),
                    )
                })
                .on_click(cx.listener(move |app, _, _, cx| app.set_video_quality_pref(value, cx)));
            list = list.child(row);
        }

        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(Self::settings_heading(
                "Playback",
                "Default quality for Google Photos videos. Streams use on-demand DASH; Original downloads and plays the full-resolution file (temporary files are cleaned up automatically). You can also switch quality any time from the player controls.",
            ))
            .child(Self::settings_section_label("VIDEO ACCELERATION"))
            .child({
                let gpu_on = self.settings.video_gpu_acceleration;
                let ffmpeg_found = self.ffmpeg_path.is_some();
                let desc = if ffmpeg_found {
                    "On uses FFmpeg hardware decode and GPU scaling (CUDA/NVDEC) when available, with Media Foundation GPU processing as fallback. Applies to videos opened next."
                } else {
                    "On uses Media Foundation GPU video processing and hardware decode when available. Install FFmpeg for CUDA/NVDEC decoding. Applies to videos opened next."
                };
                div()
                    .id("gpu-accel-toggle")
                    .px_4()
                    .py_3()
                    .rounded_lg()
                    .border_1()
                    .border_color(paint(if gpu_on {
                        pal().accent
                    } else {
                        pal().border
                    }))
                    .bg(paint(if gpu_on {
                        pal().accent_dim
                    } else {
                        pal().surface_2
                    }))
                    .hover(|s| {
                        s.bg(paint(if gpu_on {
                            pal().accent_dim
                        } else {
                            pal().surface_3
                        }))
                    })
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(paint(if gpu_on {
                                        pal().accent_text
                                    } else {
                                        pal().text
                                    }))
                                    .child("GPU video acceleration"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(paint(pal().muted))
                                    .child(desc),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .px_3()
                            .py_1p5()
                            .rounded_md()
                            .bg(paint(if gpu_on {
                                pal().accent
                            } else {
                                pal().surface_3
                            }))
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(paint(if gpu_on { 0xffffff } else { pal().text }))
                            .child(if gpu_on { "On" } else { "Off" }),
                    )
                    .on_click(cx.listener(|app, _, _, cx| {
                        let next = !app.settings.video_gpu_acceleration;
                        app.set_gpu_video_pref(next, cx);
                    }))
            })
            .child(Self::settings_section_label("FFMPEG GPU BACKEND (OPTIONAL)"))
            .child({
                let downloading = self.ffmpeg_downloading;
                let found = self.ffmpeg_path.is_some();
                let managed_path = managed_ffmpeg_path(&self.data_dir);
                let is_managed = self.ffmpeg_path.as_deref() == Some(managed_path.as_path());
                let error = self.ffmpeg_download_error.clone();
                let (done, total) = self.ffmpeg_download_progress;
                let pct = if total > 0 {
                    Some(((done as f64 / total as f64) * 100.0).clamp(0.0, 100.0) as u32)
                } else {
                    None
                };
                let desc = if downloading {
                    match pct {
                        Some(p) => format!(
                            "Downloading FFmpeg… {p}% ({} / {})",
                            format_bytes(done),
                            format_bytes(total)
                        ),
                        None => "Downloading FFmpeg…".to_string(),
                    }
                } else if found {
                    if is_managed {
                        "Downloaded FFmpeg is installed in the app data folder and used for CUDA/NVDEC hardware decoding and GPU scaling.".to_string()
                    } else {
                        "Using the FFmpeg already installed on this PC for CUDA/NVDEC hardware decoding and GPU scaling.".to_string()
                    }
                } else {
                    "FFmpeg is not bundled with the app. Install it separately or download it here to enable CUDA/NVDEC hardware decoding and GPU scaling. Without it the app uses Media Foundation.".to_string()
                };
                let progress_pct = if downloading {
                    pct.unwrap_or(0) as f32 / 100.0
                } else {
                    0.0
                };
                div()
                    .px_4()
                    .py_3()
                    .rounded_lg()
                    .bg(paint(pal().surface_2))
                    .border_1()
                    .border_color(paint(pal().border))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(paint(pal().text))
                                            .child("FFmpeg dependency"),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(paint(pal().muted))
                                            .child(desc),
                                    )
                                    .when_some(error, |el, err| {
                                        el.child(
                                            div()
                                                .text_xs()
                                                .text_color(paint(pal().danger))
                                                .child(err),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .flex_shrink_0()
                                    .when(!downloading, |el| {
                                        el.child(
                                            div()
                                                .id("settings-ffmpeg-check")
                                                .px_2p5()
                                                .py_1p5()
                                                .rounded_md()
                                                .bg(paint(pal().surface_3))
                                                .hover(|s| s.bg(paint(pal().border)))
                                                .text_xs()
                                                .text_color(paint(pal().text))
                                                .cursor_pointer()
                                                .child("Check again")
                                                .on_click(cx.listener(|app, _, _, cx| {
                                                    app.refresh_ffmpeg(cx)
                                                })),
                                        )
                                    })
                                    .when(!downloading && !found, |el| {
                                        el.child(
                                            div()
                                                .id("settings-ffmpeg-download")
                                                .px_3()
                                                .py_1p5()
                                                .rounded_md()
                                                .bg(paint(pal().accent))
                                                .hover(|s| s.bg(paint(pal().accent_hover)))
                                                .text_xs()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(paint(0xffffff))
                                                .cursor_pointer()
                                                .child("Download FFmpeg")
                                                .on_click(cx.listener(|app, _, _, cx| {
                                                    app.download_ffmpeg(cx)
                                                })),
                                        )
                                    })
                                    .when(!downloading && found && is_managed, |el| {
                                        el.child(
                                            div()
                                                .id("settings-ffmpeg-remove")
                                                .px_2p5()
                                                .py_1p5()
                                                .rounded_md()
                                                .bg(paint(pal().danger_dim))
                                                .hover(|s| s.bg(paint(pal().danger_hover)))
                                                .text_xs()
                                                .text_color(paint(pal().danger))
                                                .cursor_pointer()
                                                .child("Remove downloaded")
                                                .on_click(cx.listener(|app, _, _, cx| {
                                                    app.remove_downloaded_ffmpeg(cx)
                                                })),
                                        )
                                    }),
                            ),
                    )
                    .when(downloading, |el| {
                        el.child(
                            div()
                                .h(px(4.0))
                                .w_full()
                                .rounded_full()
                                .bg(paint(pal().surface_3))
                                .child(
                                    div()
                                        .h_full()
                                        .w(relative(progress_pct.clamp(0.0, 1.0)))
                                        .rounded_full()
                                        .bg(paint(pal().accent)),
                                ),
                        )
                    })
                    .child(
                        div()
                            .text_xs()
                            .text_color(paint(pal().hint))
                            .child("Downloads the LGPL FFmpeg build from github.com/FFmpeg-Builds/FFmpeg-Builds and verifies its SHA-256. FFmpeg is a separate project: https://ffmpeg.org/"),
                    )
            })
            .child(Self::settings_section_label("DEFAULT VIDEO QUALITY"))
            .child(list)
            .child(
                div()
                    .px_4()
                    .py_3()
                    .rounded_lg()
                    .bg(paint(pal().alert_bg))
                    .border_1()
                    .border_color(paint(pal().border))
                    .text_xs()
                    .text_color(paint(pal().muted))
                    .child("While a video is playing, open the quality menu in the player controls to switch between Auto / Original and every available stream resolution (for example 1080p / 720p / 480p / 360p / 240p) without losing your place."),
            )
            .into_any_element()
    }

    /// Settings → Storage: choose custom folders for temporary files (stream
    /// buffers + originals) and for saved downloads, and clean stale temp files.
    fn render_settings_storage(&self, cx: &mut Context<Self>) -> AnyElement {
        let temp_now = &self.cached_temp_dir;
        let temp_custom = !self.settings.temp_dir.trim().is_empty();
        let downloads_now = &self.cached_downloads_dir;
        let downloads_custom = !self.settings.downloads_dir.trim().is_empty();

        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(Self::settings_heading(
                "Storage",
                "Choose where Google Photos Desktop Client puts temporary playback files and where saved downloads go. Temporary files are deleted when you finish watching or close the app, and stale files from a crashed run are cleaned on startup.",
            ))
            .child(Self::settings_section_label("TEMPORARY FILES FOLDER"))
            .child(
                div()
                    .px_4()
                    .py_3()
                    .rounded_lg()
                    .bg(paint(pal().surface_2))
                    .border_1()
                    .border_color(paint(pal().border))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .text_color(paint(pal().muted))
                            .child("Streaming buffers and original downloads are stored here, then removed automatically. Leave empty to use the system temp folder."),
                    )
                    .child(
                        div()
                            .px_3()
                            .py_2()
                            .rounded_md()
                            .bg(paint(pal().surface))
                            .border_1()
                            .border_color(paint(pal().border))
                            .text_xs()
                            .text_color(paint(pal().text))
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(format!(
                                "{}{}",
                                temp_now.display(),
                                if temp_custom { "  (custom)" } else { "  (system default)" }
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .id("settings-temp-pick")
                                    .px_3()
                                    .py_1p5()
                                    .rounded_md()
                                    .bg(paint(pal().accent))
                                    .hover(|s| s.bg(paint(pal().accent_hover)))
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(paint(0xffffff))
                                    .cursor_pointer()
                                    .child("Change Folder…")
                                    .on_click(cx.listener(|app, _, _, cx| app.pick_temp_dir(cx))),
                            )
                            .child(
                                div()
                                    .id("settings-temp-reset")
                                    .px_3()
                                    .py_1p5()
                                    .rounded_md()
                                    .bg(paint(pal().surface))
                                    .border_1()
                                    .border_color(paint(pal().border))
                                    .hover(|s| s.bg(paint(pal().surface_3)))
                                    .text_xs()
                                    .text_color(paint(if temp_custom { pal().text } else { pal().muted }))
                                    .cursor_pointer()
                                    .child("Use System Default")
                                    .on_click(cx.listener(|app, _, _, cx| {
                                        app.set_temp_dir(None, cx)
                                    })),
                            )
                            .child(
                                div()
                                    .id("settings-temp-clean")
                                    .px_3()
                                    .py_1p5()
                                    .rounded_md()
                                    .bg(paint(pal().surface))
                                    .border_1()
                                    .border_color(paint(pal().border))
                                    .hover(|s| s.bg(paint(pal().surface_3)))
                                    .text_xs()
                                    .text_color(paint(pal().text))
                                    .cursor_pointer()
                                    .child("Clean Leftovers Now")
                                    .on_click(cx.listener(|app, _, _, cx| app.clean_temp_now(cx))),
                            ),
                    ),
            )
            .child(Self::settings_section_label("DOWNLOADS FOLDER"))
            .child(
                div()
                    .px_4()
                    .py_3()
                    .rounded_lg()
                    .bg(paint(pal().surface_2))
                    .border_1()
                    .border_color(paint(pal().border))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .text_color(paint(pal().muted))
                            .child("Used by “Save to Downloads” and “Save selected”. Leave empty to use your system Downloads folder."),
                    )
                    .child(
                        div()
                            .px_3()
                            .py_2()
                            .rounded_md()
                            .bg(paint(pal().surface))
                            .border_1()
                            .border_color(paint(pal().border))
                            .text_xs()
                            .text_color(paint(pal().text))
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(format!(
                                "{}{}",
                                downloads_now.display(),
                                if downloads_custom { "  (custom)" } else { "  (default)" }
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .id("settings-downloads-pick")
                                    .px_3()
                                    .py_1p5()
                                    .rounded_md()
                                    .bg(paint(pal().accent))
                                    .hover(|s| s.bg(paint(pal().accent_hover)))
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(paint(0xffffff))
                                    .cursor_pointer()
                                    .child("Change Folder…")
                                    .on_click(cx.listener(|app, _, _, cx| {
                                        app.pick_downloads_dir(cx)
                                    })),
                            )
                            .child(
                                div()
                                    .id("settings-downloads-reset")
                                    .px_3()
                                    .py_1p5()
                                    .rounded_md()
                                    .bg(paint(pal().surface))
                                    .border_1()
                                    .border_color(paint(pal().border))
                                    .hover(|s| s.bg(paint(pal().surface_3)))
                                    .text_xs()
                                    .text_color(paint(if downloads_custom { pal().text } else { pal().muted }))
                                    .cursor_pointer()
                                    .child("Use Default")
                                    .on_click(cx.listener(|app, _, _, cx| {
                                        app.set_downloads_dir(None, cx)
                                    })),
                            ),
                    ),
            )
            .child(
                div()
                    .px_4()
                    .py_3()
                    .rounded_lg()
                    .bg(paint(pal().alert_bg))
                    .border_1()
                    .border_color(paint(pal().border))
                    .text_xs()
                    .text_color(paint(pal().muted))
                    .child("Tip: choose a fast drive with enough free space for temporary files. Original downloads can be several GB and are removed as soon as playback ends or the app closes."),
            )
            .into_any_element()
    }

    fn render_settings_library(&self, cx: &mut Context<Self>) -> AnyElement {
        let folders = self.settings.folders.clone();
        let mut folder_list = div().flex().flex_col().gap_2();
        for (idx, folder) in folders.iter().enumerate() {
            let row = div()
                .id(("settings-folder", idx))
                .px_3()
                .py_2()
                .rounded_md()
                .bg(paint(pal().surface_2))
                .border_1()
                .border_color(paint(pal().border))
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .text_sm()
                        .text_color(paint(pal().accent_light))
                        .child("▤"),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_xs()
                        .text_color(paint(pal().text))
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .child(folder.display().to_string()),
                )
                .child(
                    div()
                        .id(("settings-folder-remove", idx))
                        .px_2()
                        .py_1()
                        .rounded_sm()
                        .hover(|s| s.bg(paint(pal().danger_dim)))
                        .text_xs()
                        .text_color(paint(pal().danger))
                        .cursor_pointer()
                        .child("Remove")
                        .on_click(cx.listener(move |app, _, _, cx| app.remove_folder(idx, cx))),
                );
            folder_list = folder_list.child(row);
        }

        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(Self::settings_heading(
                "Library",
                "Local folders indexed on this device, plus the search index. Cloud libraries are managed under Accounts.",
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(Self::settings_section_label("FOLDERS"))
                    .child(
                        div()
                            .id("settings-add-folder")
                            .px_3()
                            .py_1p5()
                            .rounded_md()
                            .bg(paint(pal().accent))
                            .hover(|s| s.bg(paint(pal().accent_hover)))
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(paint(0xffffff))
                            .cursor_pointer()
                            .child("＋ Add Folder")
                            .on_click(cx.listener(|app, _, _, cx| app.add_folder(cx))),
                    ),
            )
            .when(folders.is_empty(), |el| {
                el.child(
                    div()
                        .px_4()
                        .py_5()
                        .rounded_lg()
                        .border_1()
                        .border_color(paint(pal().border))
                        .bg(paint(pal().surface_2))
                        .text_xs()
                        .text_color(paint(pal().muted))
                        .child("No folders yet. Add a folder of photos and videos to index it."),
                )
            })
            .child(folder_list)
            .child(Self::settings_section_label("LOCAL INDEX"))
            .child(
                div()
                    .px_4()
                    .py_3()
                    .rounded_lg()
                    .bg(paint(pal().surface_2))
                    .border_1()
                    .border_color(paint(pal().border))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(paint(pal().text))
                                    .child(format!("{} local items indexed", self.local_items.len())),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(paint(pal().muted))
                                    .child("Added folders are watched automatically; use Rescan to refresh manually."),
                            ),
                    )
                    .child(
                        div()
                            .id("settings-rescan")
                            .px_3()
                            .py_2()
                            .rounded_md()
                            .bg(paint(pal().surface_3))
                            .hover(|s| s.bg(paint(pal().accent)))
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(paint(pal().text))
                            .cursor_pointer()
                            .child(if self.scanning {
                                "Scanning…".to_string()
                            } else {
                                "↻ Rescan library".to_string()
                            })
                            .on_click(cx.listener(|app, _, _, cx| app.load_library_and_rescan(cx))),
                    ),
            )
            .child(Self::settings_section_label("SEARCH HISTORY"))
            .child({
                let history_count = self.settings.search_history.len();
                div()
                    .px_4()
                    .py_3()
                    .rounded_lg()
                    .bg(paint(pal().surface_2))
                    .border_1()
                    .border_color(paint(pal().border))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(paint(pal().text))
                                    .child(if history_count == 0 {
                                        "No previous searches saved".to_string()
                                    } else {
                                        format!(
                                            "{history_count} previous search{} saved",
                                            if history_count == 1 { "" } else { "es" }
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(paint(pal().muted))
                                    .child("Recent searches appear below the search box when it is focused and empty."),
                            ),
                    )
                    .child(
                        div()
                            .id("settings-clear-search-history")
                            .flex_shrink_0()
                            .px_3()
                            .py_2()
                            .rounded_md()
                            .bg(paint(pal().surface_3))
                            .hover(|s| s.bg(paint(pal().danger_dim)))
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(paint(if history_count == 0 {
                                pal().muted
                            } else {
                                pal().text
                            }))
                            .cursor_pointer()
                            .child("Clear search history")
                            .on_click(cx.listener(|app, _, _, cx| app.clear_search_history(cx))),
                    )
            })
            .into_any_element()
    }

    fn render_settings_accounts(&self, cx: &mut Context<Self>) -> AnyElement {
        let active_email = self.settings.active_google_account.clone();
        let accounts: Vec<(String, usize, bool, bool, Option<String>)> = self
            .accounts
            .iter()
            .map(|a| {
                (
                    a.email.clone(),
                    a.items.iter().filter(|i| i.is_canonical).count(),
                    a.loading,
                    a.loaded,
                    a.error.clone(),
                )
            })
            .collect();
        let accounts_empty = accounts.is_empty();
        let mut account_rows = div().flex().flex_col().gap_2();
        for (idx, (email, count, loading, loaded, error)) in accounts.into_iter().enumerate() {
            let is_active = email.eq_ignore_ascii_case(&active_email);
            let display_name = account_display_name(&email).to_string();
            let initial: String = display_name
                .chars()
                .next()
                .map(|c| c.to_uppercase().collect())
                .unwrap_or_else(|| "G".to_string());
            let status_line = if loading {
                "Syncing…".to_string()
            } else if let Some(ref err) = error {
                if err.contains("decrypt") {
                    "Credentials unavailable — remove and re-add this account".to_string()
                } else {
                    "Error loading · refresh to retry".to_string()
                }
            } else if loaded {
                format!("{count} items")
            } else {
                "Not loaded yet".to_string()
            };
            let e_switch = email.clone();
            let e_refresh = email.clone();
            let e_remove = email.clone();
            let row = div()
                .id(("settings-account", idx))
                .px_3()
                .py_3()
                .rounded_lg()
                .bg(paint(pal().surface_2))
                .border_1()
                .border_color(paint(if is_active {
                    pal().accent
                } else {
                    pal().border
                }))
                .flex()
                .items_center()
                .gap_3()
                .child(
                    div()
                        .w(px(32.0))
                        .h(px(32.0))
                        .flex_shrink_0()
                        .rounded_full()
                        .bg(paint(pal().accent))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_sm()
                        .font_weight(FontWeight::BOLD)
                        .text_color(paint(0xffffff))
                        .child(initial),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .text_sm()
                                        .text_color(paint(pal().text))
                                        .whitespace_nowrap()
                                        .overflow_hidden()
                                        .child(display_name),
                                )
                                .when(is_active, |el| {
                                    el.child(
                                        div()
                                            .px_1p5()
                                            .py_0p5()
                                            .rounded_sm()
                                            .bg(paint(pal().accent_dim))
                                            .text_xs()
                                            .text_color(paint(pal().accent_text))
                                            .child("Active"),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(paint(if error.is_some() {
                                    pal().danger
                                } else {
                                    pal().muted
                                }))
                                .child(status_line),
                        ),
                )
                .when(!is_active, |el| {
                    el.child(
                        div()
                            .id(("settings-account-use", idx))
                            .px_2p5()
                            .py_1p5()
                            .rounded_md()
                            .bg(paint(pal().accent))
                            .hover(|s| s.bg(paint(pal().accent_hover)))
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(paint(0xffffff))
                            .cursor_pointer()
                            .child("Switch")
                            .on_click(
                                cx.listener(move |app, _, _, cx| app.switch_account(&e_switch, cx)),
                            ),
                    )
                })
                .child(
                    div()
                        .id(("settings-account-refresh", idx))
                        .px_2p5()
                        .py_1p5()
                        .rounded_md()
                        .bg(paint(pal().surface_3))
                        .hover(|s| s.bg(paint(pal().border)))
                        .text_xs()
                        .text_color(paint(pal().text))
                        .cursor_pointer()
                        .child("↻ Refresh")
                        .on_click(cx.listener(move |app, _, _, cx| {
                            app.refresh_account_by_email(&e_refresh, cx)
                        })),
                )
                .child(
                    div()
                        .id(("settings-account-remove", idx))
                        .px_2p5()
                        .py_1p5()
                        .rounded_md()
                        .bg(paint(pal().danger_dim))
                        .hover(|s| s.bg(paint(pal().danger_hover)))
                        .text_xs()
                        .text_color(paint(pal().danger))
                        .cursor_pointer()
                        .child("Remove")
                        .on_click(
                            cx.listener(move |app, _, _, cx| app.remove_account(&e_remove, cx)),
                        ),
                );
            account_rows = account_rows.child(row);
        }

        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(Self::settings_heading(
                "Google Accounts",
                "Manage connected Google Photos accounts. Add accounts with the gotohp Embedded Setup sign-in flow; each library is cached separately and can be switched from the sidebar or the account menu.",
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(Self::settings_section_label("ACCOUNTS"))
                    .child(
                        div()
                            .id("settings-add-account")
                            .px_3()
                            .py_1p5()
                            .rounded_md()
                            .bg(paint(pal().accent))
                            .hover(|s| s.bg(paint(pal().accent_hover)))
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(paint(0xffffff))
                            .cursor_pointer()
                            .child("＋ Add Google Account")
                            .on_click(cx.listener(|app, _, window, cx| {
                                app.close_settings(cx);
                                app.open_add_account(window, cx);
                            })),
                    ),
            )
            .when(accounts_empty, |el| {
                el.child(
                    div()
                        .px_4()
                        .py_5()
                        .rounded_lg()
                        .border_1()
                        .border_color(paint(pal().border))
                        .bg(paint(pal().surface_2))
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .text_sm()
                                .text_color(paint(pal().text))
                                .child("No Google account connected yet."),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(paint(pal().muted))
                                .child("Use “Add Google Account” above to sign in with the gotohp Embedded Setup flow."),
                        ),
                )
            })
            .child(account_rows)
            .child(
                div()
                    .px_4()
                    .py_3()
                    .rounded_lg()
                    .bg(paint(pal().alert_bg))
                    .border_1()
                    .border_color(paint(pal().border))
                    .text_xs()
                    .text_color(paint(pal().muted))
                    .child("Credentials stay on this device only. Adding an account opens Google sign-in in your browser and asks for the single-use oauth_token cookie value."),
            )
            .into_any_element()
    }

    fn render_settings_modal(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        if !self.settings_open {
            return None;
        }
        let tab = self.settings_tab;

        let mut rail = div()
            .w(px(216.0))
            .flex_shrink_0()
            .h_full()
            .bg(paint(pal().surface_2))
            .border_r_1()
            .border_color(paint(pal().border))
            .p_4()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .px_2()
                    .pb_3()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_lg()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(paint(pal().text))
                            .child("Settings"),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(paint(pal().muted))
                                    .child("Google Photos Desktop Client"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(paint(pal().muted))
                                    .child("MITNC-1.0 License"),
                            ),
                    ),
            );
        for t in SettingsTab::ALL {
            let active = t == tab;
            rail = rail.child(
                div()
                    .id(("settings-tab", t as usize))
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .flex()
                    .items_center()
                    .gap_2()
                    .cursor_pointer()
                    .bg(paint(if active {
                        pal().accent_dim
                    } else {
                        pal().transparent
                    }))
                    .hover(|s| {
                        s.bg(paint(if active {
                            pal().accent_dim
                        } else {
                            pal().surface_3
                        }))
                    })
                    .text_sm()
                    .text_color(paint(if active {
                        pal().accent_text
                    } else {
                        pal().text_2
                    }))
                    .child(
                        div()
                            .w(px(18.0))
                            .text_sm()
                            .text_color(paint(if active { pal().accent } else { pal().muted }))
                            .child(t.glyph()),
                    )
                    .child(t.label())
                    .on_click(cx.listener(move |app, _, _, cx| {
                        app.settings_tab = t;
                        cx.notify();
                    })),
            );
        }
        let content = match tab {
            SettingsTab::Appearance => self.render_settings_appearance(cx),
            SettingsTab::Playback => self.render_settings_playback(cx),
            SettingsTab::Library => self.render_settings_library(cx),
            SettingsTab::Storage => self.render_settings_storage(cx),
            SettingsTab::Accounts => self.render_settings_accounts(cx),
        };

        Some(
            div()
                .id("settings-overlay")
                .occlude()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .bg(rgba(pal().scrim))
                .flex()
                .items_center()
                .justify_center()
                .on_mouse_down_out(cx.listener(|app, _, _, cx| app.close_settings(cx)))
                .child(
                    div()
                        .id("settings-card")
                        .occlude()
                        .w(px(920.0))
                        .h(px(640.0))
                        .rounded_xl()
                        .shadow_lg()
                        .bg(paint(pal().surface))
                        .border_1()
                        .border_color(paint(pal().border))
                        .overflow_hidden()
                        .flex()
                        .flex_row()
                        .child(rail)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .h_full()
                                .flex()
                                .flex_col()
                                .bg(paint(pal().surface))
                                .child(
                                    div()
                                        .h(px(48.0))
                                        .flex_shrink_0()
                                        .px_6()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .border_b_1()
                                        .border_color(paint(pal().border))
                                        .child(
                                            div()
                                                .text_sm()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(paint(pal().muted))
                                                .child(tab.label()),
                                        )
                                        .child(
                                            div()
                                                .id("settings-close")
                                                .px_2p5()
                                                .py_1()
                                                .rounded_md()
                                                .hover(|s| s.bg(paint(pal().surface_3)))
                                                .text_xs()
                                                .text_color(paint(pal().text))
                                                .cursor_pointer()
                                                .child("Close (Esc)")
                                                .on_click(cx.listener(|app, _, _, cx| {
                                                    app.close_settings(cx)
                                                })),
                                        ),
                                )
                                .child(
                                    div()
                                        .id("settings-content")
                                        .flex_1()
                                        .min_h_0()
                                        .overflow_y_scroll()
                                        .p_6()
                                        .child(content),
                                ),
                        ),
                ),
        )
    }

    fn step_badge(step: &'static str) -> impl IntoElement + use<> {
        div()
            .w(px(26.0))
            .h(px(26.0))
            .flex_shrink_0()
            .rounded_full()
            .bg(paint(pal().accent_dim))
            .border_1()
            .border_color(paint(pal().accent_border))
            .flex()
            .items_center()
            .justify_center()
            .text_xs()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(paint(pal().accent_light))
            .child(step)
    }

    fn step_card(
        step: &'static str,
        title: &'static str,
        content: AnyElement,
    ) -> impl IntoElement + use<> {
        div()
            .p_4()
            .rounded_lg()
            .bg(paint(pal().modal_step_bg))
            .border_1()
            .border_color(paint(pal().border))
            .flex()
            .items_start()
            .gap_3()
            .child(Self::step_badge(step))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(paint(pal().text))
                            .child(title),
                    )
                    .child(content),
            )
    }

    fn render_add_account_modal(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let modal = self.add_account.as_ref()?;
        let busy = modal.busy;
        let error = modal.error.clone();
        let token_len = modal.token.chars().count();
        let masked: String = "•".repeat(token_len.min(48));
        let token_empty = token_len == 0;
        let can_submit = !busy && !token_empty;

        // ---- Step 1 content ----
        let step1_content = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .text_xs()
                    .text_color(paint(pal().muted))
                    .child("Opens accounts.google.com/EmbeddedSetup in your browser. Sign in with the account you want to add, then come back to this window."),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .id("add-account-open-setup")
                            .px_3p5()
                            .py_2()
                            .rounded_md()
                            .bg(paint(pal().accent))
                            .hover(|s| s.bg(paint(pal().accent_hover)))
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(paint(0xffffff))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child("Open Google sign-in page")
                            .child("↗")
                            .on_click(cx.listener(|_, _, _, _| {
                                Self::open_embedded_setup();
                            })),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(paint(pal().hint))
                            .child("No password is ever typed into Google Photos Desktop Client."),
                    ),
            )
            .into_any_element();

        // ---- Step 2 content ----
        let crumbs = [
            "Application",
            "Cookies",
            "accounts.google.com",
            "oauth_token",
        ];
        let mut crumb_row = div().flex().flex_wrap().items_center().gap_1();
        for (i, c) in crumbs.iter().enumerate() {
            if i > 0 {
                crumb_row =
                    crumb_row.child(div().text_xs().text_color(paint(pal().subtle)).child("›"));
            }
            let is_last = i == crumbs.len() - 1;
            crumb_row = crumb_row.child(
                div()
                    .px_2()
                    .py_0p5()
                    .rounded_md()
                    .bg(paint(if is_last {
                        pal().accent_dim
                    } else {
                        pal().surface_2
                    }))
                    .border_1()
                    .border_color(paint(if is_last {
                        pal().accent_border
                    } else {
                        pal().border
                    }))
                    .text_xs()
                    .text_color(paint(if is_last {
                        pal().accent_light
                    } else {
                        pal().text
                    }))
                    .child(*c),
            );
        }
        let step2_content = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .text_xs()
                    .text_color(paint(pal().muted))
                    .child("In the sign-in tab press F12 to open DevTools, then navigate to:"),
            )
            .child(crumb_row)
            .child(
                div()
                    .text_xs()
                    .text_color(paint(pal().hint))
                    .child("Copy the Value of oauth_token. It is single-use: Google Photos Desktop Client exchanges it immediately and never displays it again."),
            )
            .into_any_element();

        // ---- Step 3 content ----
        let token_input = div()
            .id("token-input")
            .flex_1()
            .min_w_0()
            .track_focus(&self.token_focus)
            .px_3()
            .py_2p5()
            .rounded_md()
            .bg(paint(pal().surface_2))
            .border_1()
            .border_color(paint(if busy { pal().border } else { pal().accent }))
            .min_h(px(44.0))
            .flex()
            .items_center()
            .gap_2()
            .when(!busy, |el| el.cursor_pointer())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|app, _, window, cx| {
                    app.token_focus.focus(window, cx);
                    cx.notify();
                }),
            )
            .on_key_down(cx.listener(Self::handle_token_key))
            .when(token_empty, |el| {
                el.child(
                    div()
                        .text_sm()
                        .text_color(paint(pal().muted))
                        .child(if busy {
                            "Exchanging token with Google…"
                        } else {
                            "Click here, then Ctrl+V — or use the Paste button"
                        }),
                )
            })
            .when(!token_empty, |el| {
                el.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_sm()
                        .text_color(paint(pal().text))
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .child(masked.clone()),
                )
                .child(
                    div()
                        .px_1p5()
                        .py_0p5()
                        .rounded_sm()
                        .bg(paint(pal().surface_3))
                        .text_xs()
                        .text_color(paint(pal().muted))
                        .child(format!("{token_len} chars")),
                )
            });

        let step3_content = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(token_input)
                    .when(!busy, |el| {
                        el.child(
                            div()
                                .id("add-account-paste")
                                .px_3p5()
                                .py_2p5()
                                .rounded_md()
                                .bg(paint(pal().surface_2))
                                .border_1()
                                .border_color(paint(pal().border))
                                .hover(|s| s.bg(paint(pal().surface_3)))
                                .flex()
                                .items_center()
                                .flex_shrink_0()
                                .cursor_pointer()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(paint(pal().text))
                                .child("Paste")
                                .on_click(
                                    cx.listener(|app, _, _, cx| app.paste_token_from_clipboard(cx)),
                                ),
                        )
                    })
                    .when(!token_empty && !busy, |el| {
                        el.child(
                            div()
                                .id("add-account-clear")
                                .px_2p5()
                                .py_2p5()
                                .rounded_md()
                                .hover(|s| s.bg(paint(pal().surface_3)))
                                .flex()
                                .items_center()
                                .flex_shrink_0()
                                .cursor_pointer()
                                .text_xs()
                                .text_color(paint(pal().muted))
                                .child("Clear")
                                .on_click(cx.listener(|app, _, _, cx| {
                                    if let Some(m) = app.add_account.as_mut() {
                                        m.token.clear();
                                        m.error = None;
                                    }
                                    cx.notify();
                                })),
                        )
                    }),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(paint(pal().hint))
                    .child("Press Enter to add · Esc to cancel"),
            )
            .into_any_element();

        // ---- Busy / error banner ----
        let alert: Option<AnyElement> = if busy {
            Some(
                div()
                    .px_3p5()
                    .py_3()
                    .rounded_md()
                    .bg(paint(pal().alert_bg))
                    .border_1()
                    .border_color(paint(pal().accent_border))
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(div().text_lg().text_color(paint(pal().accent)).child("◌"))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(paint(pal().accent_text))
                                    .child("Signing in with Google…"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(paint(pal().muted))
                                    .child("Exchanging the token and validating Google Photos access. This can take a few seconds."),
                            ),
                    )
                    .into_any_element(),
            )
        } else {
            error.clone().map(|err| {
                div()
                    .px_3p5()
                    .py_3()
                    .rounded_md()
                    .bg(paint(pal().danger_dim))
                    .border_1()
                    .border_color(paint(pal().danger_border))
                    .flex()
                    .items_start()
                    .gap_3()
                    .child(div().text_sm().text_color(paint(pal().danger)).child("⚠"))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(paint(pal().danger_fg))
                                    .child("Could not add this account"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(paint(pal().danger_fg2))
                                    .child(err),
                            ),
                    )
                    .into_any_element()
            })
        };

        Some(
            div()
                .id("add-account-overlay")
                .occlude()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .bg(rgba(pal().scrim))
                .flex()
                .items_center()
                .justify_center()
                .on_mouse_down_out(cx.listener(|app, _, window, cx| {
                    if !app.add_account.as_ref().is_some_and(|m| m.busy) {
                        app.close_add_account(window, cx);
                    }
                }))
                .child(
                    div()
                        .id("add-account-card")
                        .occlude()
                        .w(px(660.0))
                        .rounded_xl()
                        .shadow_lg()
                        .bg(paint(pal().surface))
                        .border_1()
                        .border_color(paint(pal().border))
                        .overflow_hidden()
                        .flex()
                        .flex_col()
                        // ---- Header ----
                        .child(
                            div()
                                .px_6()
                                .py_5()
                                .flex()
                                .items_center()
                                .gap_3()
                                .bg(paint(pal().surface_2))
                                .border_b_1()
                                .border_color(paint(pal().border))
                                .child(
                                    div()
                                        .w(px(40.0))
                                        .h(px(40.0))
                                        .flex_shrink_0()
                                        .rounded_full()
                                        .bg(paint(pal().accent_dim))
                                        .border_1()
                                        .border_color(paint(pal().accent))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_lg()
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(paint(pal().accent_light))
                                        .child("G"),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .flex_col()
                                        .gap_1()
                                        .child(
                                            div()
                                                .text_lg()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(paint(pal().text))
                                                .child("Add a Google Account"),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(paint(pal().muted))
                                                .child("Sign in once with Google Embedded Setup. Each account is stored separately, so you can switch between libraries instantly."),
                                        ),
                                )
                                .child(
                                    div()
                                        .id("add-account-close")
                                        .px_2()
                                        .py_1()
                                        .rounded_md()
                                        .bg(paint(pal().surface))
                                        .hover(|s| s.bg(paint(pal().surface_3)))
                                        .text_xs()
                                        .text_color(paint(pal().muted))
                                        .cursor_pointer()
                                        .child("✕")
                                        .on_click(cx.listener(|app, _, window, cx| {
                                            if !app.add_account.as_ref().is_some_and(|m| m.busy) {
                                                app.close_add_account(window, cx);
                                            }
                                        })),
                                ),
                        )
                        // ---- Steps ----
                        .child(
                            div()
                                .px_6()
                                .py_5()
                                .flex()
                                .flex_col()
                                .gap_3()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(paint(pal().muted))
                                        .child("THREE QUICK STEPS"),
                                )
                                .child(Self::step_card(
                                    "1",
                                    "Open the Google sign-in page",
                                    step1_content,
                                ))
                                .child(Self::step_card(
                                    "2",
                                    "Copy the oauth_token cookie",
                                    step2_content,
                                ))
                                .child(Self::step_card(
                                    "3",
                                    "Paste the token below",
                                    step3_content,
                                ))
                                .when_some(alert, |el, a| el.child(a)),
                        )
                        // ---- Footer ----
                        .child(
                            div()
                                .px_6()
                                .py_4()
                                .flex()
                                .items_center()
                                .justify_between()
                                .bg(paint(pal().footer_bg))
                                .border_t_1()
                                .border_color(paint(pal().border))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .min_w_0()
                                        .child(div().text_xs().text_color(paint(pal().muted)).child("🔒"))
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(paint(pal().hint))
                                                .child("The token stays on this device and is discarded after the exchange."),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .flex_shrink_0()
                                        .child(
                                            div()
                                                .id("add-account-cancel")
                                                .px_3p5()
                                                .py_2()
                                                .rounded_md()
                                                .bg(paint(pal().surface_2))
                                                .hover(|s| s.bg(paint(pal().surface_3)))
                                                .text_xs()
                                                .text_color(paint(if busy { pal().muted } else { pal().text }))
                                                .cursor_pointer()
                                                .child("Cancel")
                                                .on_click(cx.listener(|app, _, window, cx| {
                                                    if !app.add_account.as_ref().is_some_and(|m| m.busy) {
                                                        app.close_add_account(window, cx);
                                                    }
                                                })),
                                        )
                                        .child(
                                            div()
                                                .id("add-account-submit")
                                                .px_4()
                                                .py_2()
                                                .rounded_md()
                                                .bg(paint(if can_submit {
                                                    pal().accent
                                                } else {
                                                    pal().surface_3
                                                }))
                                                .hover(|s| {
                                                    s.bg(paint(if can_submit {
                                                        pal().accent_hover
                                                    } else {
                                                        pal().surface_3
                                                    }))
                                                })
                                                .text_xs()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(paint(if busy {
                                                    pal().muted
                                                } else {
                                                    0xffffff
                                                }))
                                                .cursor_pointer()
                                                .child(if busy {
                                                    "Signing in…"
                                                } else {
                                                    "Add Account"
                                                })
                                                .on_click(cx.listener(|app, _, _, cx| {
                                                    app.submit_add_account(cx)
                                                })),
                                        ),
                                ),
                        ),
                ),
        )
    }

    // -----------------------------------------------------------------------
    // Rendering: viewer
    // -----------------------------------------------------------------------

    fn panel_button(
        id: &'static str,
        label: impl Into<SharedString>,
        bg: u32,
        hover_bg: u32,
        fg: u32,
        cx: &mut Context<Self>,
        on_click: fn(&mut Self, &mut Context<Self>),
    ) -> impl IntoElement {
        let label: SharedString = label.into();
        div()
            .id(id)
            .px_3()
            .py_2()
            .rounded_md()
            .bg(paint(bg))
            .hover(|s| s.bg(paint(hover_bg)))
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .text_color(paint(fg))
            .cursor_pointer()
            .child(label)
            .on_click(cx.listener(move |app, _, _, cx| on_click(app, cx)))
    }

    /// Tags & category section shown inside the viewer info card (local and
    /// cloud items). Categories can be picked from presets or typed as custom
    /// text; tags are comma-separated and editable inline.
    fn render_labels_section(
        &self,
        key: &str,
        v: &ViewerState,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tags: Vec<String> = self.item_tags.get(key).cloned().unwrap_or_default();
        // Auto tags already covered by a custom tag aren't repeated.
        let auto_tags: Vec<String> = self
            .auto_tags
            .get(key)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(|t| !tags.iter().any(|u| u.eq_ignore_ascii_case(t)))
            .collect();
        let category: Option<String> = self.item_categories.get(key).cloned();
        let editing_tags = v
            .label_edit
            .as_ref()
            .is_some_and(|e| e.kind == LabelKind::Tags);
        let editing_cat = v
            .label_edit
            .as_ref()
            .is_some_and(|e| e.kind == LabelKind::Category);
        let draft = v
            .label_edit
            .as_ref()
            .map(|e| e.draft.clone())
            .unwrap_or_default();

        let category_block = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_xs()
                            .text_color(paint(pal().muted))
                            .child("CATEGORY"),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .when_some(category.clone(), |el2, _| {
                                let key_clear = key.to_string();
                                el2.child(
                                    div()
                                        .id("label-cat-clear")
                                        .px_2()
                                        .py_0p5()
                                        .rounded_sm()
                                        .hover(|s| s.bg(paint(pal().surface_3)))
                                        .text_xs()
                                        .text_color(paint(pal().muted))
                                        .cursor_pointer()
                                        .child("Clear")
                                        .on_click(cx.listener(move |app, _, _, cx| {
                                            app.set_item_category(&key_clear, None, cx)
                                        })),
                                )
                            })
                            .child(
                                div()
                                    .id("label-cat-edit")
                                    .px_2()
                                    .py_0p5()
                                    .rounded_sm()
                                    .hover(|s| s.bg(paint(pal().surface_3)))
                                    .text_xs()
                                    .text_color(paint(pal().accent))
                                    .cursor_pointer()
                                    .child("✎ Edit")
                                    .on_click(cx.listener(|app, _, window, cx| {
                                        app.start_edit_labels(LabelKind::Category, window, cx)
                                    })),
                            ),
                    ),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(paint(if category.is_some() {
                        pal().text
                    } else {
                        pal().muted
                    }))
                    .child(
                        category
                            .clone()
                            .unwrap_or_else(|| "No category".to_string()),
                    ),
            )
            .child(div().flex().flex_wrap().gap_1().children(
                CATEGORY_PRESETS.iter().enumerate().map(|(i, preset)| {
                    let active = category
                        .as_deref()
                        .is_some_and(|c| c.eq_ignore_ascii_case(preset));
                    let key_click = key.to_string();
                    let preset_click = preset.to_string();
                    let preset_label = preset.to_string();
                    div()
                        .id(("cat-preset", i))
                        .px_2()
                        .py_0p5()
                        .rounded_md()
                        .border_1()
                        .border_color(paint(if active { pal().accent } else { pal().border }))
                        .bg(paint(if active {
                            pal().accent_dim
                        } else {
                            pal().surface_2
                        }))
                        .hover(|s| {
                            s.bg(paint(if active {
                                pal().accent_soft
                            } else {
                                pal().surface_3
                            }))
                        })
                        .text_xs()
                        .text_color(paint(if active {
                            pal().accent_text
                        } else {
                            pal().text_2
                        }))
                        .cursor_pointer()
                        .child(preset_label)
                        .on_click(cx.listener(move |app, _, _, cx| {
                            app.set_item_category(&key_click, Some(preset_click.clone()), cx);
                        }))
                }),
            ))
            .when(editing_cat, |el| {
                el.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .id("label-category-input")
                                .track_focus(&self.label_focus)
                                .px_3()
                                .py_2()
                                .rounded_md()
                                .bg(paint(pal().surface_2))
                                .border_1()
                                .border_color(paint(pal().accent))
                                .min_h(px(34.0))
                                .text_sm()
                                .text_color(paint(pal().text))
                                .cursor_pointer()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|app, _, window, cx| {
                                        app.label_focus.focus(window, cx);
                                        cx.notify();
                                    }),
                                )
                                .on_key_down(cx.listener(Self::handle_label_key))
                                .when(draft.is_empty(), |el2| {
                                    el2.child(
                                        div()
                                            .text_color(paint(pal().muted))
                                            .child("Type a category, then press Enter"),
                                    )
                                })
                                .when(!draft.is_empty(), |el2| el2.child(format!("{draft}▏"))),
                        )
                        .child(
                            div()
                                .flex()
                                .gap_2()
                                .child(
                                    div()
                                        .id("label-category-save")
                                        .px_3()
                                        .py_1p5()
                                        .rounded_md()
                                        .bg(paint(pal().accent))
                                        .hover(|s| s.bg(paint(pal().accent_hover)))
                                        .text_xs()
                                        .text_color(paint(0xffffff))
                                        .cursor_pointer()
                                        .child("Save category")
                                        .on_click(cx.listener(|app, _, window, cx| {
                                            app.save_label_edit(window, cx)
                                        })),
                                )
                                .child(
                                    div()
                                        .id("label-category-cancel")
                                        .px_3()
                                        .py_1p5()
                                        .rounded_md()
                                        .bg(paint(pal().surface_2))
                                        .hover(|s| s.bg(paint(pal().surface_3)))
                                        .text_xs()
                                        .text_color(paint(pal().text))
                                        .cursor_pointer()
                                        .child("Cancel")
                                        .on_click(cx.listener(|app, _, window, cx| {
                                            app.cancel_edit_labels(window, cx)
                                        })),
                                ),
                        ),
                )
            });

        let tags_block =
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_xs()
                                .text_color(paint(pal().muted))
                                .child("YOUR TAGS"),
                        )
                        .child(
                            div()
                                .id("label-tags-edit")
                                .px_2()
                                .py_0p5()
                                .rounded_sm()
                                .hover(|s| s.bg(paint(pal().surface_3)))
                                .text_xs()
                                .text_color(paint(pal().accent))
                                .cursor_pointer()
                                .child("✎ Edit")
                                .on_click(cx.listener(|app, _, window, cx| {
                                    app.start_edit_labels(LabelKind::Tags, window, cx)
                                })),
                        ),
                )
                .when(tags.is_empty() && !editing_tags, |el| {
                    el.child(
                        div()
                            .text_xs()
                            .text_color(paint(pal().muted))
                            .child("No custom tags yet"),
                    )
                })
                .when(!tags.is_empty(), |el| {
                    let all_tags = tags.clone();
                    el.child(div().flex().flex_wrap().gap_1().children(
                        tags.iter().enumerate().map(|(i, tag)| {
                            let key_click = key.to_string();
                            let tag_remove = tag.clone();
                            let all_tags = all_tags.clone();
                            div()
                                .id(("tag-chip", i))
                                .px_2()
                                .py_0p5()
                                .rounded_md()
                                .bg(paint(pal().surface_2))
                                .border_1()
                                .border_color(paint(pal().border))
                                .hover(|s| s.bg(paint(pal().surface_3)))
                                .text_xs()
                                .text_color(paint(pal().text))
                                .cursor_pointer()
                                .child(format!("#{tag} ×"))
                                .on_click(cx.listener(move |app, _, _, cx| {
                                    let remaining: Vec<String> = all_tags
                                        .iter()
                                        .filter(|t| !t.eq_ignore_ascii_case(&tag_remove))
                                        .cloned()
                                        .collect();
                                    app.set_item_tags(&key_click, remaining, cx);
                                }))
                        }),
                    ))
                })
                .when(editing_tags, |el| {
                    el.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .id("label-tags-input")
                                    .track_focus(&self.label_focus)
                                    .px_3()
                                    .py_2()
                                    .rounded_md()
                                    .bg(paint(pal().surface_2))
                                    .border_1()
                                    .border_color(paint(pal().accent))
                                    .min_h(px(34.0))
                                    .text_sm()
                                    .text_color(paint(pal().text))
                                    .cursor_pointer()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|app, _, window, cx| {
                                            app.label_focus.focus(window, cx);
                                            cx.notify();
                                        }),
                                    )
                                    .on_key_down(cx.listener(Self::handle_label_key))
                                    .when(draft.is_empty(), |el2| {
                                        el2.child(
                                            div()
                                                .text_color(paint(pal().muted))
                                                .child("tag1, tag2, … then Enter"),
                                        )
                                    })
                                    .when(!draft.is_empty(), |el2| el2.child(format!("{draft}▏"))),
                            )
                            .child(
                                div()
                                    .flex()
                                    .gap_2()
                                    .child(
                                        div()
                                            .id("label-tags-save")
                                            .px_3()
                                            .py_1p5()
                                            .rounded_md()
                                            .bg(paint(pal().accent))
                                            .hover(|s| s.bg(paint(pal().accent_hover)))
                                            .text_xs()
                                            .text_color(paint(0xffffff))
                                            .cursor_pointer()
                                            .child("Save tags")
                                            .on_click(cx.listener(|app, _, window, cx| {
                                                app.save_label_edit(window, cx)
                                            })),
                                    )
                                    .child(
                                        div()
                                            .id("label-tags-cancel")
                                            .px_3()
                                            .py_1p5()
                                            .rounded_md()
                                            .bg(paint(pal().surface_2))
                                            .hover(|s| s.bg(paint(pal().surface_3)))
                                            .text_xs()
                                            .text_color(paint(pal().text))
                                            .cursor_pointer()
                                            .child("Cancel")
                                            .on_click(cx.listener(|app, _, window, cx| {
                                                app.cancel_edit_labels(window, cx)
                                            })),
                                    ),
                            ),
                    )
                });

        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(paint(pal().muted))
                    .child("TAGS & CATEGORY"),
            )
            .child(category_block)
            .when(!auto_tags.is_empty(), |el| {
                el.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .text_color(paint(pal().muted))
                                .child("AUTO TAGS"),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap_1()
                                .children(auto_tags.iter().map(|tag| {
                                    div()
                                        .px_2()
                                        .py_0p5()
                                        .rounded_md()
                                        .bg(paint(pal().surface_2))
                                        .border_1()
                                        .border_color(paint(pal().border))
                                        .text_xs()
                                        .text_color(paint(pal().muted))
                                        .child(format!("#{tag}"))
                                })),
                        ),
                )
            })
            .child(tags_block)
            .child(
                div().text_xs().text_color(paint(pal().hint)).child(
                    "Auto: resolution + repeated filename words · custom tags saved locally",
                ),
            )
            .into_any_element()
    }

    /// Floating "i" info card for a Google Photos item.
    fn render_cloud_info_card(
        &self,
        g: &GpItem,
        account: &str,
        v: &ViewerState,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let meta_parts: String = {
            let mut parts = Vec::new();
            parts.push(if g.is_video { "Video" } else { "Photo" }.to_string());
            if let Some(ext) = g.extension() {
                parts.push(ext.to_uppercase());
            }
            if g.width > 0 && g.height > 0 {
                parts.push(format!("{} × {}", g.width, g.height));
            }
            if g.is_video
                && let Some(dur) = g.video_duration_ms.filter(|d| *d > 0)
            {
                parts.push(format_duration(dur));
            }
            parts.join(" · ")
        };
        let mut badges: Vec<(&'static str, u32)> = Vec::new();
        if g.is_favorite {
            badges.push(("★ Favorite", pal().gold));
        }
        if g.is_archived {
            badges.push(("Archived", pal().muted));
        }
        if g.is_original_quality {
            badges.push(("Original quality", pal().success));
        }
        if g.is_locked {
            badges.push(("Locked", pal().muted));
        }
        let credentials_ready = self.account_client(account).is_some();
        let trash_armed = v.trash_armed;
        let caption_editing = v.caption_edit.is_some();
        let caption_now = v.caption_edit.clone();
        let caption_display = g.caption.clone().unwrap_or_default();

        div()
            .id("cloud-info-card")
            .absolute()
            .top(px(70.0))
            .right(px(12.0))
            .bottom(px(84.0))
            .w(px(344.0))
            .occlude()
            .rounded_lg()
            .shadow_lg()
            .bg(rgba(pal().card_bg))
            .border_1()
            .border_color(paint(pal().border))
            .overflow_y_scroll()
            .p_4()
            .flex()
            .flex_col()
            .gap_3()
            // Panel header
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(paint(pal().muted))
                            .child("INFO"),
                    )
                    .child(
                        div()
                            .id("info-close")
                            .px_2()
                            .py_0p5()
                            .rounded_sm()
                            .bg(paint(pal().surface_2))
                            .hover(|s| s.bg(paint(pal().surface_3)))
                            .text_xs()
                            .text_color(paint(pal().muted))
                            .cursor_pointer()
                            .child("✕")
                            .on_click(cx.listener(|app, _, _, cx| app.toggle_info(cx))),
                    ),
            )
            // Title
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(paint(pal().text))
                            .child(g.display_name()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(paint(pal().muted))
                            .child(format!("☁ {account}")),
                    ),
            )
            .when(!badges.is_empty(), |el| {
                el.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_1()
                        .children(badges.into_iter().map(|(label, color)| {
                            div()
                                .px_2()
                                .py_0p5()
                                .rounded_md()
                                .bg(paint(pal().surface_2))
                                .border_1()
                                .border_color(paint(pal().border))
                                .text_xs()
                                .text_color(paint(color))
                                .child(label)
                        })),
                )
            })
            // Actions
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .child(Self::panel_button(
                                        "det-fav",
                                        if g.is_favorite {
                                            "★ Unfavorite"
                                        } else {
                                            "☆ Favorite"
                                        },
                                        if g.is_favorite { pal().gold_dim } else { pal().surface_2 },
                                        if g.is_favorite { pal().gold_dim_hover } else { pal().surface_3 },
                                        if g.is_favorite { pal().gold } else { pal().text },
                                        cx,
                                        Self::toggle_favorite,
                                    )),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .child(Self::panel_button(
                                        "det-archive",
                                        if g.is_archived { "Unarchive" } else { "Archive" },
                                        pal().surface_2,
                                        pal().surface_3,
                                        pal().text,
                                        cx,
                                        Self::toggle_archive,
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .child(Self::panel_button(
                                        "det-save",
                                        "⬇ Save to Downloads",
                                        pal().surface_2,
                                        pal().surface_3,
                                        pal().text,
                                        cx,
                                        Self::save_cloud_item,
                                    )),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .child(Self::panel_button(
                                        "det-trash",
                                        if trash_armed { "Confirm trash" } else { "Move to trash" },
                                        if trash_armed { pal().danger } else { pal().danger_dim },
                                        if trash_armed { pal().danger_fg2 } else { pal().danger_hover },
                                        if trash_armed { 0xffffff } else { pal().danger },
                                        cx,
                                        Self::arm_or_trash,
                                    )),
                            ),
                    )
                    .when(!credentials_ready, |el| {
                        el.child(
                            div()
                                .text_xs()
                                .text_color(paint(pal().muted))
                                .child("Actions need the account's Google Photos session to be connected."),
                        )
                    }),
            )
            // Caption
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(paint(pal().muted))
                                    .child("CAPTION"),
                            )
                            .when(!caption_editing, |el| {
                                el.child(
                                    div()
                                        .id("det-caption-edit")
                                        .px_2()
                                        .py_0p5()
                                        .rounded_sm()
                                        .hover(|s| s.bg(paint(pal().surface_3)))
                                        .text_xs()
                                        .text_color(paint(pal().accent))
                                        .cursor_pointer()
                                        .child("✎ Edit")
                                        .on_click(cx.listener(|app, _, window, cx| {
                                            app.start_edit_caption(window, cx)
                                        })),
                                )
                            }),
                    )
                    .when(!caption_editing, |el| {
                        el.child(
                            div()
                                .text_sm()
                                .text_color(paint(if caption_display.is_empty() {
                                    pal().muted
                                } else {
                                    pal().text
                                }))
                                .child(if caption_display.is_empty() {
                                    "No caption".to_string()
                                } else {
                                    caption_display.clone()
                                }),
                        )
                    })
                    .when(caption_editing, |el| {
                        let draft = caption_now.clone().unwrap_or_default();
                        el.child(
                            div()
                                .id("caption-input")
                                .track_focus(&self.caption_focus)
                                .px_3()
                                .py_2()
                                .rounded_md()
                                .bg(paint(pal().surface_2))
                                .border_1()
                                .border_color(paint(pal().accent))
                                .min_h(px(34.0))
                                .text_sm()
                                .text_color(paint(pal().text))
                                .cursor_pointer()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|app, _, window, cx| {
                                        app.caption_focus.focus(window, cx);
                                        cx.notify();
                                    }),
                                )
                                .on_key_down(cx.listener(Self::handle_caption_key))
                                .when(draft.is_empty(), |el2| {
                                    el2.child(
                                        div()
                                            .text_color(paint(pal().muted))
                .child("Write a caption, then press Enter"),
                                    )
                                })
                                .when(!draft.is_empty(), |el2| {
                                    el2.child(format!("{draft}▏"))
                                }),
                        )
                        .child(
                            div()
                                .flex()
                                .gap_2()
                                .child(
                                    div()
                                        .id("caption-save")
                                        .px_3()
                                        .py_1p5()
                                        .rounded_md()
                                        .bg(paint(pal().accent))
                                        .hover(|s| s.bg(paint(pal().accent_hover)))
                                        .text_xs()
                                        .text_color(paint(0xffffff))
                                        .cursor_pointer()
                                        .child("Save caption")
                                        .on_click(cx.listener(|app, _, window, cx| {
                                            app.save_caption(window, cx)
                                        })),
                                )
                                .child(
                                    div()
                                        .id("caption-cancel")
                                        .px_3()
                                        .py_1p5()
                                        .rounded_md()
                                        .bg(paint(pal().surface_2))
                                        .hover(|s| s.bg(paint(pal().surface_3)))
                                        .text_xs()
                                        .text_color(paint(pal().text))
                                        .cursor_pointer()
                                        .child("Cancel")
                                        .on_click(cx.listener(|app, _, window, cx| {
                                            app.cancel_edit_caption(window, cx)
                                        })),
                                ),
                        )
                    }),
            )
            .child(self.render_labels_section(
                &cloud_item_key(account, g.effective_dedup_key()),
                v,
                cx,
            ))
            .child(div().h(px(1.0)).bg(paint(pal().border)))
            // Metadata
            .child(detail_row("DATE", format_date(g.timestamp)))
            .child(detail_row("DETAILS", meta_parts))
            .when(g.is_video, |el| {
                let stream_text = if v.quality_original {
                    format!("Original {}x{} (downloaded)", g.width, g.height)
                } else if let Some(h) = v.quality_actual {
                    format!("DASH stream ({h}p)")
                } else {
                    "Streaming".to_string()
                };
                el.child(detail_row("STREAMING", stream_text))
            })
            .child(detail_row("SIZE", format_bytes(g.size_bytes)))
            .child(detail_row("SOURCE", origin_label(&g.origin).to_string()))
            .when_some(g.location_name.clone().filter(|s| !s.is_empty()), |el, loc| {
                el.child(detail_row("PLACE", loc))
            })
            .child(div().h(px(1.0)).bg(paint(pal().border)))
            .child(
                div()
                    .text_xs()
                    .text_color(paint(if self.status_is_error { pal().danger } else { pal().muted }))
                    .child(self.status_text.clone()),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(paint(pal().hint))
                    .child("Space: play/pause  |  Left/Right: seek  |  Up/Down: volume  |  M: mute  |  N/P: prev/next  |  F11: fullscreen  |  I: info  |  T: tags  |  V: VLC"),
            )
            .into_any_element()
    }

    /// Floating "i" info card for a local item.
    fn render_local_info_card(
        &self,
        m: Option<&MediaItem>,
        file_name: &str,
        v: &ViewerState,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut card = div()
            .id("local-info-card")
            .absolute()
            .top(px(70.0))
            .right(px(12.0))
            .bottom(px(84.0))
            .w(px(344.0))
            .occlude()
            .rounded_lg()
            .shadow_lg()
            .bg(rgba(pal().card_bg))
            .border_1()
            .border_color(paint(pal().border))
            .overflow_y_scroll()
            .p_4()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(paint(pal().muted))
                            .child("INFO"),
                    )
                    .child(
                        div()
                            .id("info-close-local")
                            .px_2()
                            .py_0p5()
                            .rounded_sm()
                            .bg(paint(pal().surface_2))
                            .hover(|s| s.bg(paint(pal().surface_3)))
                            .text_xs()
                            .text_color(paint(pal().muted))
                            .cursor_pointer()
                            .child("x")
                            .on_click(cx.listener(|app, _, _, cx| app.toggle_info(cx))),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(paint(pal().text))
                            .child(file_name.to_string()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(paint(pal().muted))
                            .child("On this device"),
                    ),
            );
        if let Some(m) = m {
            card = card
                .child(div().h(px(1.0)).bg(paint(pal().border)))
                .child(detail_row("DATE", format_date(m.display_date)))
                .child(detail_row(
                    "DETAILS",
                    format!(
                        "{} · {}",
                        if m.kind == MediaKind::Video {
                            "Video"
                        } else {
                            "Photo"
                        },
                        if m.width.is_some() && m.height.is_some() {
                            format!("{} x {}", m.width.unwrap_or(0), m.height.unwrap_or(0))
                        } else {
                            "dimensions unknown".to_string()
                        }
                    ),
                ))
                .child(detail_row("SIZE", format_bytes(m.size)))
                .child(detail_row("PATH", m.path.display().to_string()))
                .child(div().h(px(1.0)).bg(paint(pal().border)))
                .child(self.render_labels_section(&local_item_key(&m.path), v, cx));
        }
        card.child(div().h(px(1.0)).bg(paint(pal().border)))
            .child(
                div()
                    .text_xs()
                    .text_color(paint(if self.status_is_error { pal().danger } else { pal().muted }))
                    .child(self.status_text.clone()),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(paint(pal().hint))
                    .child("Space: play/pause  |  Left/Right: seek  |  Up/Down: volume  |  M: mute  |  N/P: prev/next  |  F11: fullscreen  |  I: info  |  T: tags  |  V: VLC"),
            )
            .into_any_element()
    }

    fn render_viewer(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let v = self.viewer.as_ref()?;
        let wall_item = self.viewer_wall()?;

        let file_name: SharedString = wall_item.name().into();
        let item_id = v.item_id;
        let item_count = self.items.len();
        let resolved_index = self.items.iter().position(|w| w.id() == item_id);
        let path_for_open: Option<PathBuf> = wall_item.as_local().map(|m| m.path.clone());
        let is_video = wall_item.is_video();
        let zoom = v.zoom;
        let playing = v.video_playing;
        let video_ended = v.video_ended;
        let video_stopped = v.video_stopped;
        let has_video_session = v.video.is_some();
        let video_active = is_video && (has_video_session || video_ended);
        let video_duration_ms = v.video_duration_ms;
        let video_pos_ms = v.video_pos_ms;
        let (source_w, source_h) = match wall_item.as_cloud() {
            Some(g) if g.width > 0 && g.height > 0 => (g.width, g.height),
            _ => (v.video_width, v.video_height),
        };
        let seek_hover_ms = v.seek_hover_ms;
        let video_status = v.video_error.clone();
        let video_loading = video_status
            .as_deref()
            .filter(|m| video_status_is_loading(m))
            .map(str::to_string);
        let video_failure = video_status
            .as_deref()
            .filter(|m| !video_status_is_loading(m))
            .map(str::to_string);
        let has_frame = v.video_frame.is_some();
        let video_volume = v.video_volume;
        let show_info = v.show_info;
        let has_vlc = self.vlc_path.is_some();
        let toast = v.toast.clone();
        let has_subtitle_cues = !v.subtitle_cues.is_empty();
        let subtitle_on = v.subtitle_enabled && has_subtitle_cues;
        let subtitle_text: Option<String> = if subtitle_on {
            subtitle_text_at(&v.subtitle_cues, v.video_pos_ms).map(str::to_string)
        } else {
            None
        };

        // ---- Main media body ----
        let body = if is_video {
            if let Some(ref frame) = v.video_frame {
                // Keep the last good frame on screen while switching quality or
                // buffering the original; status is drawn as an overlay.
                img(ImageSource::Render(frame.clone()))
                    .size_full()
                    .object_fit(ObjectFit::Contain)
                    .into_any_element()
            } else if video_loading.is_some() || video_failure.is_some() {
                div().size_full().into_any_element()
            } else {
                div()
                    .text_sm()
                    .text_color(paint(0xb8b8c4))
                    .child("Starting video decoder...")
                    .into_any_element()
            }
        } else if let Some(ref err) = v.still_error {
            let is_loading = err.starts_with("Downloading");
            let path_clone = path_for_open.clone();
            let item_id_copy = item_id;
            let is_cloud = wall_item.as_cloud().is_some();
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap_3()
                .text_sm()
                .text_color(paint(if is_loading {
                    pal().muted
                } else {
                    pal().danger
                }))
                .child(if is_loading {
                    err.clone()
                } else {
                    format!("Could not open image: {err}")
                })
                .when(!is_loading, |el| {
                    el.child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .when_some(path_clone, |el2, p| {
                                el2.child(
                                    div()
                                        .id("open-default-img-err")
                                        .px_3()
                                        .py_1p5()
                                        .rounded_md()
                                        .bg(paint(pal().accent))
                                        .text_color(paint(0xffffff))
                                        .cursor_pointer()
                                        .child("Open in default app")
                                        .on_click(cx.listener(move |_, _, _, _| {
                                            let _ = open_in_default_app(&p);
                                        })),
                                )
                            })
                            .when(is_cloud, |el2| {
                                el2.child(
                                    div()
                                        .id("retry-cloud-image")
                                        .px_3()
                                        .py_1p5()
                                        .rounded_md()
                                        .bg(paint(pal().surface_3))
                                        .text_color(paint(pal().text))
                                        .cursor_pointer()
                                        .child("Retry")
                                        .on_click(cx.listener(move |app, _, _, cx| {
                                            if let Some(idx) = app
                                                .items
                                                .iter()
                                                .position(|w| w.id() == item_id_copy)
                                            {
                                                app.open_viewer(idx, cx);
                                            }
                                        })),
                                )
                            }),
                    )
                })
                .into_any_element()
        } else if let Some(ref image) = v.still_image {
            if (zoom - 1.0).abs() < 0.01 {
                img(ImageSource::Render(image.clone()))
                    .size_full()
                    .object_fit(ObjectFit::Contain)
                    .into_any_element()
            } else {
                div()
                    .w(px(960.0 * zoom))
                    .h(px(640.0 * zoom))
                    .child(
                        img(ImageSource::Render(image.clone()))
                            .size_full()
                            .object_fit(ObjectFit::Contain),
                    )
                    .into_any_element()
            }
        } else {
            div()
                .text_sm()
                .text_color(paint(pal().muted))
                .child("Decoding image...")
                .into_any_element()
        };

        let info_card: Option<AnyElement> = if show_info {
            if let Some(g) = wall_item.as_cloud() {
                Some(self.render_cloud_info_card(g, wall_item.cloud_account().unwrap_or(""), v, cx))
            } else {
                Some(self.render_local_info_card(wall_item.as_local(), &file_name, v, cx))
            }
        } else {
            None
        };

        // ---- Quality menu state (seek bar) ----
        let pref_auto = {
            let q = self.settings.video_quality.trim();
            q.is_empty() || q.eq_ignore_ascii_case("auto")
        };
        let pref_height: Option<u32> = if pref_auto {
            None
        } else {
            self.settings.video_quality.trim().parse().ok()
        };
        let actual_height = v.quality_actual;
        let qualities = v.qualities.clone();
        let quality_original = v.quality_original;
        let original_downloading = v.original_downloading;
        let download_done = v.download_done;
        let download_progress = v.download_progress;
        let dl_pct: Option<u32> = download_progress.and_then(|(d, t)| {
            if t > 0 {
                Some(((d as f64 / t as f64) * 100.0).clamp(0.0, 100.0) as u32)
            } else {
                None
            }
        });
        // YouTube-style buffered tail: fraction of the original already saved
        // locally while it is still downloading.
        let buffered_pct: Option<f32> = download_progress.and_then(|(d, t)| {
            if t > 0 && d < t {
                Some((d as f32 / t as f32).clamp(0.0, 1.0))
            } else {
                None
            }
        });
        // ---- Stage overlay (loading / error) ----
        let loading_pct = buffered_pct;
        let stage_overlay: Option<AnyElement> = if is_video {
            if let Some(msg) = video_loading.clone() {
                if has_frame {
                    // Switching quality/original: keep the picture visible and
                    // show a subtle status pill instead of blanking the stage.
                    Some(
                        div()
                            .absolute()
                            .top(px(14.0))
                            .left(px(16.0))
                            .child(
                                div()
                                    .px_3()
                                    .py_1p5()
                                    .rounded_full()
                                    .bg(rgba(0x0b0b10e6))
                                    .border_1()
                                    .border_color(rgba(0xffffff2e))
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(paint(0xe9eef8))
                                    .child(msg),
                            )
                            .into_any_element(),
                    )
                } else {
                    Some(
                        div()
                            .absolute()
                            .top_0()
                            .left_0()
                            .size_full()
                            .flex()
                            .flex_col()
                            .items_center()
                            .justify_center()
                            .gap_3()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(paint(0xe9eef8))
                                    .child(msg),
                            )
                            .when_some(loading_pct, |el, frac| {
                                el.child(
                                    div()
                                        .w(px(260.0))
                                        .h(px(4.0))
                                        .rounded_full()
                                        .bg(rgba(0xffffff2e))
                                        .child(
                                            div()
                                                .h_full()
                                                .w(relative(frac))
                                                .rounded_full()
                                                .bg(paint(pal().accent)),
                                        ),
                                )
                            })
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(paint(0x9a9aa8))
                                    .child("Please wait..."),
                            )
                            .into_any_element(),
                    )
                }
            } else if let Some(err) = video_failure.clone() {
                let path_clone = path_for_open.clone();
                let item_id_copy = item_id;
                Some(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full()
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap_3()
                        .bg(if has_frame {
                            rgba(0x05070bd0)
                        } else {
                            rgba(0x00000000)
                        })
                        .child(
                            div()
                                .text_base()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(paint(0xffffff))
                                .child("Could not play this video"),
                        )
                        .child(
                            div()
                                .max_w(px(620.0))
                                .px_6()
                                .text_sm()
                                .text_center()
                                .text_color(paint(pal().danger))
                                .child(err),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .id("retry-video")
                                        .px_4()
                                        .py_1p5()
                                        .rounded_md()
                                        .bg(paint(pal().accent))
                                        .hover(|s| s.bg(paint(pal().accent_hover)))
                                        .text_sm()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(paint(0xffffff))
                                        .cursor_pointer()
                                        .child("Retry")
                                        .on_click(cx.listener(move |app, _, _, cx| {
                                            if let Some(idx) = app
                                                .items
                                                .iter()
                                                .position(|w| w.id() == item_id_copy)
                                            {
                                                app.open_viewer(idx, cx);
                                            }
                                        })),
                                )
                                .when_some(path_clone, |el, p| {
                                    el.child(
                                        div()
                                            .id("open-default-vid-err")
                                            .px_4()
                                            .py_1p5()
                                            .rounded_md()
                                            .bg(rgba(0xffffff1a))
                                            .hover(|s| s.bg(rgba(0xffffff2e)))
                                            .text_sm()
                                            .text_color(paint(0xffffff))
                                            .cursor_pointer()
                                            .child("Open in default app")
                                            .on_click(cx.listener(move |_, _, _, _| {
                                                let _ = open_in_default_app(&p);
                                            })),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(paint(0x9a9aa8))
                                .child("You can also try opening the video in VLC below."),
                        )
                        .into_any_element(),
                )
            } else {
                None
            }
        } else {
            None
        };
        let cloud_extra: Option<(u32, u32, u64)> =
            wall_item.as_cloud().filter(|g| g.is_video).and_then(|g| {
                let max_variant_edge = qualities
                    .iter()
                    .map(|q| q.width.max(q.height))
                    .max()
                    .unwrap_or(0);
                if g.width > 0 && g.height > 0 && g.width.max(g.height) > max_variant_edge {
                    Some((g.width, g.height, g.size_bytes))
                } else {
                    None
                }
            });
        let quality_menu_open = v.quality_menu_open && !qualities.is_empty();
        let quality_btn: Option<AnyElement> = if is_video && !qualities.is_empty() {
            let label = if quality_original {
                "Original".to_string()
            } else if let Some(h) = actual_height {
                format!("{h}p")
            } else if original_downloading {
                match dl_pct {
                    Some(p) => format!("Original {p}%"),
                    None => "Original".to_string(),
                }
            } else if let Some(h) = pref_height {
                format!("{h}p")
            } else {
                "Auto".to_string()
            };
            Some(
                div()
                    .id("quality-btn")
                    .px_2p5()
                    .py_1()
                    .rounded_md()
                    .hover(|s| s.bg(rgba(0xffffff1a)))
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(paint(0xffffff))
                    .cursor_pointer()
                    .child(format!("{label}  ▾"))
                    .on_click(cx.listener(|app, _, _, cx| {
                        if let Some(v) = app.viewer.as_mut() {
                            v.quality_menu_open = !v.quality_menu_open;
                        }
                        cx.notify();
                    }))
                    .into_any_element(),
            )
        } else {
            None
        };
        let show_original_row = wall_item.as_cloud().is_some_and(|g| g.is_video)
            && (cloud_extra.is_some() || quality_original || original_downloading || download_done);
        let quality_menu: Option<AnyElement> = if quality_menu_open {
            let mut rows = div().flex().flex_col().gap_0p5();
            let selected = pref_auto;
            rows = rows.child(
                div()
                    .id("quality-opt-auto")
                    .px_2p5()
                    .py_1p5()
                    .rounded_md()
                    .cursor_pointer()
                    .bg(paint(if selected {
                        pal().accent_dim
                    } else {
                        pal().transparent
                    }))
                    .hover(|s| {
                        s.bg(paint(if selected {
                            pal().accent_dim
                        } else {
                            pal().surface_3
                        }))
                    })
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(if selected {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(paint(if selected {
                                pal().accent_text
                            } else {
                                pal().text
                            }))
                            .child("Auto"),
                    )
                    .when(selected, |el| {
                        el.child(
                            div()
                                .text_xs()
                                .text_color(paint(pal().accent))
                                .child("Best for this window"),
                        )
                    })
                    .on_click(cx.listener(|app, _, _, cx| app.restart_stream_at_quality(None, cx))),
            );
            for (qi, q) in qualities.iter().enumerate() {
                let selected = !pref_auto && pref_height == Some(q.height);
                let height = q.height;
                rows = rows.child(
                    div()
                        .id(("quality-opt", qi))
                        .px_2p5()
                        .py_1p5()
                        .rounded_md()
                        .cursor_pointer()
                        .bg(paint(if selected {
                            pal().accent_dim
                        } else {
                            pal().transparent
                        }))
                        .hover(|s| {
                            s.bg(paint(if selected {
                                pal().accent_dim
                            } else {
                                pal().surface_3
                            }))
                        })
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(if selected {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(paint(if selected {
                                    pal().accent_text
                                } else {
                                    pal().text
                                }))
                                .child(format!("{height}p")),
                        )
                        .when(selected, |el| {
                            el.child(
                                div()
                                    .text_xs()
                                    .text_color(paint(pal().accent))
                                    .child("Selected"),
                            )
                        })
                        .on_click(cx.listener(move |app, _, _, cx| {
                            app.restart_stream_at_quality(Some(height), cx)
                        })),
                );
            }
            if show_original_row {
                let (ow, oh, _osize) = cloud_extra.unwrap_or((0, 0, 0));
                let original_active = quality_original || original_downloading;
                let orig_label = if let Some(tag) = resolution_tag(ow, oh) {
                    format!("Original · {tag}")
                } else {
                    "Original".to_string()
                };
                let original_sub = if quality_original {
                    match download_progress {
                        Some((d, t)) if t > 0 && d < t => {
                            format!(
                                "{} × {} · buffered {}% · {} / {}",
                                ow,
                                oh,
                                dl_pct.unwrap_or(0),
                                format_bytes(d),
                                format_bytes(t)
                            )
                        }
                        _ => format!("{} × {} · playing original", ow, oh),
                    }
                } else if original_downloading {
                    match download_progress {
                        Some((d, t)) if t > 0 => format!(
                            "{} × {} · {}% · {} / {}",
                            ow,
                            oh,
                            dl_pct.unwrap_or(0),
                            format_bytes(d),
                            format_bytes(t)
                        ),
                        _ => format!("{ow} × {oh} · preparing download…"),
                    }
                } else if download_done {
                    format!("{ow} × {oh} · original downloaded")
                } else {
                    format!("{ow} × {oh} · full resolution")
                };
                let orig_progress: Option<f32> = if original_downloading {
                    download_progress
                        .and_then(|(d, t)| (t > 0).then_some((d as f32 / t as f32).clamp(0.0, 1.0)))
                } else {
                    None
                };
                rows = rows.child(div().h(px(1.0)).my_1().bg(paint(pal().border)));
                rows = rows.child(
                    div()
                        .id("quality-opt-original")
                        .px_2p5()
                        .py_1p5()
                        .rounded_md()
                        .cursor_pointer()
                        .bg(paint(if original_active {
                            pal().accent_dim
                        } else {
                            pal().transparent
                        }))
                        .hover(|s| {
                            s.bg(paint(if original_active {
                                pal().accent_dim
                            } else {
                                pal().surface_3
                            }))
                        })
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_0p5()
                                .min_w_0()
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(if original_active {
                                            FontWeight::SEMIBOLD
                                        } else {
                                            FontWeight::NORMAL
                                        })
                                        .text_color(paint(if original_active {
                                            pal().accent_text
                                        } else {
                                            pal().text
                                        }))
                                        .child(orig_label),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(paint(pal().muted))
                                        .child(original_sub),
                                )
                                .when_some(orig_progress, |el, frac| {
                                    el.child(
                                        div()
                                            .h(px(3.0))
                                            .w_full()
                                            .rounded_full()
                                            .bg(paint(pal().surface_3))
                                            .child(
                                                div()
                                                    .h_full()
                                                    .w(relative(frac))
                                                    .rounded_full()
                                                    .bg(paint(pal().accent)),
                                            ),
                                    )
                                }),
                        )
                        .on_click(cx.listener(|app, _, _, cx| app.play_original_quality(cx))),
                );
            }
            let now_label = if quality_original {
                "Playing original".to_string()
            } else if original_downloading {
                match dl_pct {
                    Some(p) => format!("Original {p}%"),
                    None => "Preparing original".to_string(),
                }
            } else if let Some(h) = actual_height {
                format!("Playing {h}p")
            } else {
                "Streaming".to_string()
            };
            Some(
                div()
                    .id("quality-menu")
                    .occlude()
                    .absolute()
                    .right(px(16.0))
                    .bottom(px(12.0))
                    .w(px(288.0))
                    .p_2()
                    .rounded_xl()
                    .shadow_lg()
                    .bg(rgba(0x141418f5))
                    .border_1()
                    .border_color(rgba(0xffffff1f))
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(
                        div()
                            .px_2p5()
                            .py_1()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(paint(0xb8b8c4))
                                    .child("Quality"),
                            )
                            .child(div().text_xs().text_color(paint(0x9a9aa8)).child(now_label)),
                    )
                    .child(rows)
                    .into_any_element(),
            )
        } else {
            None
        };
        // The seek strip spans the full window width (matches the mouse math
        // in `seek_track_bounds`).
        let window_w = f32::from(window.viewport_size().width);
        let (_, seek_track_w) = seek_track_bounds(window_w);
        let can_seek = is_video && has_video_session && video_duration_ms > 0;
        let seek_drag_ms_now = v.seek_drag_ms;
        let seek_dragging_now = v.seek_dragging;
        let display_pos_ms = seek_drag_ms_now.unwrap_or(video_pos_ms);
        let preview_ms = seek_drag_ms_now.or(seek_hover_ms);
        let fill_pct = if video_duration_ms > 0 {
            (display_pos_ms as f32 / video_duration_ms as f32).clamp(0.0, 1.0)
        } else {
            0.0
        };

        // ---- MPC-HC-style full-width seek / timeline strip (video only) ----
        let seek_strip: Option<AnyElement> = if is_video {
            let mut strip = div()
                .id("seek-bar-track")
                .w_full()
                .h(px(PLAYER_SEEK_H))
                .flex_shrink_0()
                .relative()
                .bg(paint(0x1d1d1d))
                .border_t_1()
                .border_b_1()
                .border_color(rgba(0x000000ff))
                .when(can_seek, |el| el.cursor_pointer())
                .when(!can_seek, |el| el.opacity(0.55));

            // Track line, buffered range and played progress.
            let mut track = div()
                .absolute()
                .left_0()
                .right_0()
                .top(px((PLAYER_SEEK_H - 6.0) / 2.0))
                .h(px(6.0))
                .bg(paint(0x3a3a3a));
            if let Some(bp) = buffered_pct {
                track = track.child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .h_full()
                        .w(relative(bp.max(fill_pct)))
                        .bg(rgba(0xffffff33)),
                );
            }
            track = track.child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .h_full()
                    .w(relative(fill_pct))
                    .bg(paint(pal().accent)),
            );
            strip = strip.child(track);

            // Tick marks every 10% (MPC-HC seek bar ruler).
            for i in 1..10 {
                let x = seek_track_w * (i as f32 / 10.0);
                strip = strip.child(
                    div()
                        .absolute()
                        .top(px((PLAYER_SEEK_H - 12.0) / 2.0))
                        .left(px((x - 0.5).clamp(0.0, (seek_track_w - 1.0).max(0.0))))
                        .w(px(1.0))
                        .h(px(12.0))
                        .bg(rgba(0xffffff26)),
                );
            }

            // Hover target marker: shows exactly where a click would jump.
            if let Some(hover_ms) = seek_hover_ms.filter(|_| can_seek && !seek_dragging_now) {
                let frac = (hover_ms as f32 / video_duration_ms.max(1) as f32).clamp(0.0, 1.0);
                let x = frac * seek_track_w;
                strip = strip.child(
                    div()
                        .absolute()
                        .top_0()
                        .left(px((x - 0.5).clamp(0.0, (seek_track_w - 1.0).max(0.0))))
                        .w(px(1.0))
                        .h_full()
                        .bg(rgba(0xffffff8c)),
                );
            }

            // Position marker (vertical bar, MPC-HC style).
            let thumb_w = if seek_dragging_now || seek_hover_ms.is_some() {
                4.0
            } else {
                3.0
            };
            let thumb_h = if seek_dragging_now { 20.0 } else { 18.0 };
            let thumb_x = (fill_pct * seek_track_w - thumb_w / 2.0)
                .clamp(0.0, (seek_track_w - thumb_w).max(0.0));
            strip = strip.child(
                div()
                    .absolute()
                    .top(px((PLAYER_SEEK_H - thumb_h) / 2.0))
                    .left(px(thumb_x))
                    .w(px(thumb_w))
                    .h(px(thumb_h))
                    .rounded_sm()
                    .bg(paint(0xffffff))
                    .border_1()
                    .border_color(paint(pal().accent))
                    .shadow_sm(),
            );

            // Hover / drag time preview bubble.
            if let Some(ms) = preview_ms.filter(|_| can_seek && video_duration_ms > 0) {
                let frac = (ms as f32 / video_duration_ms as f32).clamp(0.0, 1.0);
                let bubble_w = 68.0;
                let bubble_x = (frac * seek_track_w - bubble_w / 2.0)
                    .clamp(0.0, (seek_track_w - bubble_w).max(0.0));
                strip = strip.child(
                    div()
                        .absolute()
                        .top(px(-32.0))
                        .left(px(bubble_x))
                        .w(px(bubble_w))
                        .h(px(24.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_sm()
                        .bg(paint(0x151515))
                        .border_1()
                        .border_color(rgba(0xffffff47))
                        .shadow_md()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(paint(0xffffff))
                        .child(format_duration(ms)),
                );
            }

            if can_seek {
                strip = strip.on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |app, ev: &gpui::MouseDownEvent, window, cx| {
                        if let Some(v) = app.viewer.as_mut() {
                            v.seek_dragging = true;
                            v.seek_drag_sent_ms = None;
                            v.seek_hover_ms = None;
                        }
                        app.seek_bar_to_window_x(
                            f32::from(ev.position.x),
                            f32::from(window.viewport_size().width),
                            cx,
                            true,
                        );
                    }),
                );
            }

            Some(strip.into_any_element())
        } else {
            None
        };

        let path_for_open_top = path_for_open.clone();
        let header_name = file_name.clone();
        let position_label = match resolved_index {
            Some(i) => format!("{} of {}", i + 1, item_count),
            None => format!("Out of current view ({} items)", item_count),
        };

        // ---- Player layout: title strip / video stage / control panel ----
        let top_overlay = div()
            .h(px(48.0))
            .flex_shrink_0()
            .w_full()
            .px_3()
            .flex()
            .items_center()
            .gap_3()
            .bg(paint(0x0c0c11))
            .border_b_1()
            .border_color(rgba(0xffffff1a))
            .child(
                div()
                    .id("viewer-close")
                    .px_3()
                    .py_1p5()
                    .rounded_md()
                    .bg(rgba(0xffffff10))
                    .hover(|s| s.bg(rgba(0xffffff22)))
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(paint(0xffffff))
                    .cursor_pointer()
                    .child("← Back")
                    .child(div().text_xs().text_color(paint(0x8f8f9c)).child("Esc"))
                    .on_click(cx.listener(|app, _, window, cx| {
                        app.close_viewer(cx);
                        app.focus_handle.focus(window, cx);
                    })),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(paint(0xffffff))
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .child(header_name),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(paint(0x9a9aa8))
                            .whitespace_nowrap()
                            .child(position_label),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .when(!is_video, |el| {
                        el.child(
                            div()
                                .id("viewer-zoom-out")
                                .w(px(30.0))
                                .h(px(30.0))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded_md()
                                .hover(|s| s.bg(rgba(0xffffff1a)))
                                .text_sm()
                                .text_color(paint(0xffffff))
                                .cursor_pointer()
                                .child("−")
                                .on_click(cx.listener(|app, _, _, cx| {
                                    if let Some(ref mut v) = app.viewer {
                                        v.zoom = (v.zoom / 1.25).max(0.5);
                                        cx.notify();
                                    }
                                })),
                        )
                        .child(
                            div()
                                .w(px(44.0))
                                .flex()
                                .justify_center()
                                .text_xs()
                                .text_color(paint(0x9a9aa8))
                                .child(format!("{}%", (zoom * 100.0).round())),
                        )
                        .child(
                            div()
                                .id("viewer-zoom-in")
                                .w(px(30.0))
                                .h(px(30.0))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded_md()
                                .hover(|s| s.bg(rgba(0xffffff1a)))
                                .text_sm()
                                .text_color(paint(0xffffff))
                                .cursor_pointer()
                                .child("+")
                                .on_click(cx.listener(|app, _, _, cx| {
                                    if let Some(ref mut v) = app.viewer {
                                        v.zoom = (v.zoom * 1.25).min(5.0);
                                        cx.notify();
                                    }
                                })),
                        )
                        .child(div().w(px(1.0)).h(px(18.0)).mx_1().bg(rgba(0xffffff1f)))
                    })
                    .when_some(path_for_open_top, |el, p| {
                        el.child(
                            div()
                                .id("viewer-open-default")
                                .px_3()
                                .py_1p5()
                                .rounded_md()
                                .hover(|s| s.bg(rgba(0xffffff1a)))
                                .text_xs()
                                .text_color(paint(0xd4d4dc))
                                .cursor_pointer()
                                .child("Open in app")
                                .on_click(cx.listener(move |_, _, _, _| {
                                    let _ = open_in_default_app(&p);
                                })),
                        )
                    })
                    .child(
                        div()
                            .id("viewer-tags-top")
                            .px_3()
                            .py_1p5()
                            .rounded_md()
                            .hover(|s| s.bg(rgba(0xffffff1a)))
                            .text_xs()
                            .text_color(paint(0xd4d4dc))
                            .cursor_pointer()
                            .child("Tags")
                            .on_click(cx.listener(|app, _, window, cx| {
                                if let Some(v) = app.viewer.as_mut() {
                                    v.show_info = true;
                                }
                                app.start_edit_labels(LabelKind::Tags, window, cx);
                            })),
                    )
                    .child(
                        div()
                            .id("viewer-info-top")
                            .px_3()
                            .py_1p5()
                            .rounded_md()
                            .when(show_info, |s| s.bg(paint(pal().accent_dim)))
                            .hover(|s| s.bg(rgba(0xffffff1a)))
                            .text_xs()
                            .text_color(paint(if show_info {
                                pal().accent_text
                            } else {
                                0xd4d4dc
                            }))
                            .cursor_pointer()
                            .child("Info")
                            .on_click(cx.listener(|app, _, _, cx| app.toggle_info(cx))),
                    ),
            );

        // Video stage: fills all space between the title strip and control panel.
        let media_area = div()
            .flex_1()
            .min_h_0()
            .w_full()
            .relative()
            .overflow_hidden()
            .bg(paint(0x000000))
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .when(video_active, |el| {
                        el.cursor_pointer().on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|app, ev: &gpui::MouseDownEvent, window, cx| {
                                if ev.click_count >= 2 {
                                    app.toggle_fullscreen(window, cx);
                                } else {
                                    app.toggle_play_pause(cx);
                                }
                            }),
                        )
                    })
                    .child(body),
            )
            .when_some(stage_overlay, |el, overlay| el.child(overlay))
            .when_some(info_card, |el, card| el.child(card))
            .when_some(subtitle_text, |el, text| {
                el.child(
                    div()
                        .absolute()
                        .bottom(px(16.0))
                        .left(px(48.0))
                        .right(px(48.0))
                        .flex()
                        .justify_center()
                        .child(
                            div()
                                .max_w(px(980.0))
                                .px_3()
                                .py_1p5()
                                .rounded_md()
                                .bg(rgba(0x000000c0))
                                .text_color(paint(0xffffff))
                                .text_sm()
                                .text_center()
                                .child(text),
                        ),
                )
            })
            .when_some(toast, |el, t| {
                el.child(
                    div()
                        .absolute()
                        .top(px(14.0))
                        .left_0()
                        .right_0()
                        .flex()
                        .justify_center()
                        .child(
                            div()
                                .px_4()
                                .py_1p5()
                                .rounded_full()
                                .bg(paint(0x1b1b22))
                                .border_1()
                                .border_color(rgba(0xffffff1f))
                                .shadow_sm()
                                .text_xs()
                                .text_color(paint(0xffffff))
                                .child(t),
                        ),
                )
            })
            .when(quality_menu_open, |el| {
                el.child(
                    div()
                        .id("quality-menu-backdrop")
                        .occlude()
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|app, _, _, cx| {
                                if let Some(v) = app.viewer.as_mut() {
                                    v.quality_menu_open = false;
                                }
                                cx.notify();
                            }),
                        ),
                )
                .when_some(quality_menu, |el2, qm| el2.child(qm))
            });

        let has_quality_btn = quality_btn.is_some();
        let btn_enabled = has_video_session || video_ended;

        // ---- MPC-HC-style transport row ----
        let mut transport = div()
            .h(px(PLAYER_TRANSPORT_H))
            .w_full()
            .flex_shrink_0()
            .px(px(PLAYER_ROW_PAD))
            .flex()
            .items_center()
            .bg(paint(0x262626))
            .border_b_1()
            .border_color(rgba(0x000000ff));

        // Left cluster: play/pause, stop, previous, rewind, fast-forward, next.
        let mut left_cluster = div().flex().items_center().gap(px(2.0));
        if is_video {
            let play_icon = if playing && !video_ended {
                ICON_PAUSE
            } else {
                ICON_PLAY
            };
            left_cluster = left_cluster
                .child(player_icon_button(
                    "video-toggle-play",
                    play_icon,
                    btn_enabled,
                    playing && !video_ended,
                    cx,
                    |app, _, _, cx| app.toggle_play_pause(cx),
                ))
                .child(player_icon_button(
                    "video-stop",
                    ICON_STOP,
                    btn_enabled,
                    false,
                    cx,
                    |app, _, _, cx| app.stop_playback(cx),
                ));
        }
        left_cluster = left_cluster
            .child(player_icon_button(
                "viewer-prev",
                ICON_PREV,
                true,
                false,
                cx,
                |app, _, _, cx| app.navigate_viewer(-1, cx),
            ))
            .when(is_video, |el| {
                el.child(player_icon_button(
                    "video-back-10",
                    ICON_REW,
                    btn_enabled,
                    false,
                    cx,
                    |app, _, _, cx| app.seek_video_by(-10_000, cx),
                ))
                .child(player_icon_button(
                    "video-fwd-10",
                    ICON_FF,
                    btn_enabled,
                    false,
                    cx,
                    |app, _, _, cx| app.seek_video_by(10_000, cx),
                ))
            })
            .child(player_icon_button(
                "viewer-next",
                ICON_NEXT,
                true,
                false,
                cx,
                |app, _, _, cx| app.navigate_viewer(1, cx),
            ));
        transport = transport.child(left_cluster).child(div().flex_1());

        // Right cluster: quality, subtitles, volume icon + slider + percent
        // box, fullscreen and explicit VLC hand-off.
        let mut right_cluster = div().flex().items_center().gap(px(PLAYER_GAP));
        if is_video {
            right_cluster = right_cluster
                .child(
                    div()
                        .w(px(PLAYER_QUALITY_W))
                        .h(px(PLAYER_BTN_H))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .when_some(quality_btn, |slot, qb| slot.child(qb))
                        .when(!has_quality_btn, |slot| {
                            slot.child(
                                div()
                                    .text_xs()
                                    .text_color(paint(0x8f8f9c))
                                    .child("Original"),
                            )
                        }),
                )
                .child(
                    div()
                        .id("viewer-subtitles")
                        .w(px(PLAYER_CC_W))
                        .h(px(PLAYER_BTN_H))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_sm()
                        .when(subtitle_on, |s| s.bg(paint(pal().accent)))
                        .hover(|s| s.bg(rgba(0xffffff1f)))
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(paint(if subtitle_on {
                            0xffffff
                        } else if has_subtitle_cues {
                            0xdddddd
                        } else {
                            0x9a9a9a
                        }))
                        .cursor_pointer()
                        .child(if has_subtitle_cues { "CC" } else { "CC+" })
                        .on_click(cx.listener(|app, _, _, cx| app.toggle_subtitles(cx))),
                )
                .child(player_icon_button(
                    "video-vol-toggle",
                    if video_volume > 0.0 {
                        ICON_VOLUME
                    } else {
                        ICON_MUTE
                    },
                    true,
                    false,
                    cx,
                    |app, _, _, cx| app.toggle_mute(cx),
                ))
                .child(
                    div()
                        .id("video-volume-slider")
                        .w(px(PLAYER_SLIDER_W))
                        .h(px(PLAYER_BTN_H))
                        .flex_shrink_0()
                        .relative()
                        .flex()
                        .items_center()
                        .cursor_pointer()
                        .child(
                            div()
                                .w_full()
                                .h(px(4.0))
                                .rounded_full()
                                .bg(paint(0x4a4a4a))
                                .child(
                                    div()
                                        .h_full()
                                        .w(relative(video_volume.clamp(0.0, 1.0)))
                                        .rounded_full()
                                        .bg(paint(pal().accent)),
                                ),
                        )
                        .child(
                            div()
                                .absolute()
                                .top(px((PLAYER_BTN_H - 10.0) / 2.0))
                                .left(px((video_volume.clamp(0.0, 1.0) * PLAYER_SLIDER_W - 5.0)
                                    .clamp(0.0, PLAYER_SLIDER_W - 10.0)))
                                .w(px(10.0))
                                .h(px(10.0))
                                .rounded_full()
                                .bg(paint(0xffffff)),
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|app, ev: &gpui::MouseDownEvent, window, cx| {
                                if let Some(v) = app.viewer.as_mut() {
                                    v.volume_dragging = true;
                                }
                                app.volume_from_window_x(
                                    f32::from(ev.position.x),
                                    f32::from(window.viewport_size().width),
                                    cx,
                                );
                            }),
                        ),
                )
                .child(
                    // MPC-HC-style sunken percent box.
                    div()
                        .w(px(PLAYER_PCT_W))
                        .h(px(22.0))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_sm()
                        .bg(paint(0x1a1a1a))
                        .border_1()
                        .border_color(rgba(0xffffff33))
                        .text_xs()
                        .text_color(paint(0xe6e6e6))
                        .child(format!("{}%", (video_volume * 100.0).round())),
                );
        }
        right_cluster = right_cluster
            .child(player_icon_button(
                "viewer-fullscreen",
                if self.viewer_fullscreen {
                    ICON_WINDOWED
                } else {
                    ICON_FULLSCREEN
                },
                true,
                self.viewer_fullscreen,
                cx,
                |app, _, window, cx| app.toggle_fullscreen(window, cx),
            ))
            .when(is_video, |el| {
                el.child(
                    div()
                        .id("viewer-open-vlc")
                        .w(px(PLAYER_VLC_W))
                        .h(px(PLAYER_BTN_H))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_sm()
                        .hover(|s| s.bg(rgba(0xffffff1f)))
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(paint(if has_vlc { 0xdddddd } else { 0x808080 }))
                        .cursor_pointer()
                        .child("VLC")
                        .on_click(cx.listener(|app, _, _, cx| app.open_current_in_vlc(cx))),
                )
            });
        transport = transport.child(right_cluster);

        // ---- MPC-HC-style status bar (video only) ----
        let status_bar: Option<AnyElement> = if is_video {
            let (status_text, status_dot) = if video_loading.is_some() {
                ("Loading...", pal().accent)
            } else if video_failure.is_some() {
                ("Error", pal().danger)
            } else if video_ended {
                ("Finished", 0x8a8a8a)
            } else if video_stopped {
                ("Stopped", 0x8a8a8a)
            } else if playing {
                ("Playing", 0x7bd88f)
            } else if has_video_session {
                ("Paused", 0xe5c07b)
            } else {
                ("Starting...", 0xb8b8c4)
            };
            let mut info: Vec<String> = Vec::new();
            info.push(video_container_label(&file_name));
            if source_w > 0 && source_h > 0 {
                info.push(format!("{source_w}x{source_h}"));
            }
            if wall_item.as_cloud().is_some_and(|g| g.is_video) {
                if quality_original {
                    info.push("Original".to_string());
                } else if original_downloading {
                    info.push(match dl_pct {
                        Some(p) => format!("Original {p}%"),
                        None => "Original".to_string(),
                    });
                } else if let Some(h) = actual_height {
                    info.push(format!("{h}p"));
                } else if let Some(h) = pref_height {
                    info.push(format!("{h}p"));
                } else {
                    info.push("Auto".to_string());
                }
            }
            let info_label = info.join("  |  ");
            let duration_label = if video_duration_ms > 0 {
                format_duration(video_duration_ms)
            } else {
                "--:--".to_string()
            };
            Some(
                div()
                    .h(px(PLAYER_STATUS_H))
                    .w_full()
                    .flex_shrink_0()
                    .px(px(10.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .bg(paint(0x1e1e1e))
                    .border_t_1()
                    .border_color(rgba(0x000000ff))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(7.0))
                            .min_w_0()
                            .overflow_hidden()
                            .child(
                                div()
                                    .w(px(7.0))
                                    .h(px(7.0))
                                    .rounded_full()
                                    .flex_shrink_0()
                                    .bg(paint(status_dot)),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(paint(0xe6e6e6))
                                    .whitespace_nowrap()
                                    .child(status_text),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(paint(0x9a9a9a))
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .child(info_label),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(paint(0xd8d8d8))
                            .whitespace_nowrap()
                            .child(format!(
                                "{} / {}",
                                format_duration(display_pos_ms),
                                duration_label
                            )),
                    )
                    .into_any_element(),
            )
        } else {
            None
        };

        let bottom_panel = div()
            .flex_shrink_0()
            .w_full()
            .bg(paint(0x262626))
            .flex()
            .flex_col()
            .when_some(seek_strip, |el, strip| el.child(strip))
            .child(transport)
            .when_some(status_bar, |el, bar| el.child(bar));

        Some(
            div()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .bg(paint(pal().viewer_bg))
                .overflow_hidden()
                .flex()
                .flex_col()
                .on_mouse_move(
                    cx.listener(move |app, ev: &gpui::MouseMoveEvent, window, cx| {
                        let viewport = window.viewport_size();
                        let window_w = f32::from(viewport.width);
                        let window_h = f32::from(viewport.height);
                        let Some(v) = app.viewer.as_ref() else { return };
                        if v.volume_dragging {
                            if ev.pressed_button != Some(MouseButton::Left) {
                                if let Some(v) = app.viewer.as_mut() {
                                    v.volume_dragging = false;
                                }
                                return;
                            }
                            app.volume_from_window_x(f32::from(ev.position.x), window_w, cx);
                            return;
                        }
                        if !v.seek_dragging {
                            // Hover preview: track the pointer across the whole
                            // viewer and only show the bubble while it is over
                            // the seek strip. A per-strip `on_mouse_exit` never
                            // fires when moving from the strip to the stage, so
                            // the bubble would otherwise stick around.
                            let mouse_x = f32::from(ev.position.x);
                            let mouse_y = f32::from(ev.position.y);
                            let strip_top =
                                window_h - PLAYER_STATUS_H - PLAYER_TRANSPORT_H - PLAYER_SEEK_H;
                            let over_strip = mouse_y >= strip_top - 1.0
                                && mouse_y <= strip_top + PLAYER_SEEK_H + 1.0;
                            let can_seek = is_video && v.video.is_some() && v.video_duration_ms > 0;
                            let target = if over_strip && can_seek {
                                Some(Self::seek_target_at(v, mouse_x, window_w).0)
                            } else {
                                None
                            };
                            if target != v.seek_hover_ms {
                                if let Some(v) = app.viewer.as_mut() {
                                    v.seek_hover_ms = target;
                                }
                                cx.notify();
                            }
                            return;
                        }
                        // If the button was released outside the window we may
                        // only see a move with no button held: finish the drag
                        // at the current pointer position instead of sticking.
                        if ev.pressed_button != Some(MouseButton::Left) {
                            app.finish_seek_drag(f32::from(ev.position.x), window_w, cx);
                            return;
                        }
                        app.seek_bar_to_window_x(f32::from(ev.position.x), window_w, cx, false);
                    }),
                )
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(move |app, ev: &gpui::MouseUpEvent, window, cx| {
                        let window_w = f32::from(window.viewport_size().width);
                        let (was_seek, was_volume) = app
                            .viewer
                            .as_ref()
                            .map(|v| (v.seek_dragging, v.volume_dragging))
                            .unwrap_or((false, false));
                        if was_seek {
                            app.finish_seek_drag(f32::from(ev.position.x), window_w, cx);
                        }
                        if was_volume {
                            if let Some(v) = app.viewer.as_mut() {
                                v.volume_dragging = false;
                            }
                            app.volume_from_window_x(f32::from(ev.position.x), window_w, cx);
                        }
                    }),
                )
                .child(top_overlay)
                .child(media_area)
                .child(bottom_panel),
        )
    }
}
impl Render for LocalViewApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Keep the active palette in sync with the OS appearance + chosen theme.
        let dark = matches!(
            window.appearance(),
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        );
        self.system_dark = dark;
        let family = self.theme_family();
        let dark_now = self.effective_dark();
        crate::theme::set_active(palette_for(family, dark_now));
        let viewport = window.viewport_size();
        self.last_window_w = f32::from(viewport.width);
        self.last_window_h = f32::from(viewport.height);
        self.last_scale_factor = window.scale_factor().max(1.0);

        // Leave fullscreen when the viewer closes.
        if self.viewer.is_none() && self.viewer_fullscreen {
            window.toggle_fullscreen();
            self.viewer_fullscreen = false;
        }
        let topbar = self.render_topbar(window, cx);
        let toolbar = self.render_toolbar(window, cx);
        let sidebar = self.render_sidebar(cx);
        let wall = self.render_wall(window, cx);
        let status_bar = self.render_status_bar(cx);
        let backdrop = self.render_menu_backdrop(cx);
        let view_menu = self.render_view_menu(cx);
        let sort_menu = self.render_sort_menu(cx);
        let account_menu = self.render_account_menu(cx);
        let context_menu = self.render_context_menu(window, cx);
        let settings_modal = self.render_settings_modal(cx);
        let modal = self.render_add_account_modal(cx);
        let viewer = self.render_viewer(window, cx);

        div()
            .id("root")
            .track_focus(&self.focus_handle)
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(paint(pal().bg))
            .on_key_down(cx.listener(Self::handle_key_down))
            .child(topbar)
            .child(toolbar)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .overflow_hidden()
                    .child(sidebar)
                    .child(wall),
            )
            .child(status_bar)
            .when_some(backdrop, |el, b| el.child(b))
            .when_some(view_menu, |el, m| el.child(m))
            .when_some(sort_menu, |el, m| el.child(m))
            .when_some(account_menu, |el, m| el.child(m))
            .when_some(context_menu, |el, m| el.child(m))
            .when_some(settings_modal, |el, m| el.child(m))
            .when_some(modal, |el, m| el.child(m))
            .when_some(viewer, |el, v| el.child(v))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cloud_item(name: &str, video: bool) -> GpItem {
        GpItem {
            media_key: format!("key-{name}"),
            base_url: String::new(),
            width: 100,
            height: 100,
            timestamp: 1_700_000_000,
            is_video: video,
            video_duration_ms: if video { Some(60_000) } else { None },
            filename: Some(name.to_string()),
            direct_video_url: None,
            auth_thumb_url: None,
            dedup_key: format!("dedup-{name}"),
            caption: None,
            size_bytes: 1024,
            is_favorite: false,
            is_archived: false,
            is_locked: false,
            is_original_quality: false,
            location_name: None,
            origin: "self".to_string(),
            collection_key: String::new(),
            is_canonical: true,
        }
    }

    fn cloud(name: &str, video: bool) -> WallItem {
        WallItem::Cloud {
            account: "a@example.com".into(),
            item: cloud_item(name, video),
        }
    }

    #[test]
    fn auto_quality_picks_deterministically_for_viewer_size() {
        let variants = vec![
            DashVideoVariant {
                id: "1080".into(),
                width: 1920,
                height: 1080,
                bandwidth: 7_700_000,
            },
            DashVideoVariant {
                id: "720".into(),
                width: 1280,
                height: 720,
                bandwidth: 4_100_000,
            },
            DashVideoVariant {
                id: "480".into(),
                width: 854,
                height: 480,
                bandwidth: 2_050_000,
            },
        ];
        // Auto never probes or depends on network throughput: it picks the
        // highest rendition that fits the viewer, independent of bitrate.
        assert_eq!(LocalViewApp::pick_auto_height(&variants, 1080), 1080);
        assert_eq!(LocalViewApp::pick_auto_height(&variants, 900), 720);
        assert_eq!(LocalViewApp::pick_auto_height(&variants, 480), 480);
        assert_eq!(LocalViewApp::pick_auto_height(&variants, 240), 480);
        assert_eq!(LocalViewApp::pick_auto_height(&[], 720), 720);
    }

    #[test]
    fn view_filter_matches_kind_favorites_and_query() {
        let photo = cloud("Beach Day.jpg", false);
        let video = cloud("clip.mp4", true);
        let mut f = ViewFilter::default();
        assert!(f.matches(&photo, ""));
        assert!(f.matches(&video, ""));

        f.kind = MediaFilter::Videos;
        assert!(!f.matches(&photo, ""));
        assert!(f.matches(&video, ""));

        f.kind = MediaFilter::All;
        f.favorites_only = true;
        assert!(!f.matches(&photo, ""));
        if let WallItem::Cloud { item, .. } = cloud("fav.jpg", false) {
            let mut fav = item.clone();
            fav.is_favorite = true;
            let w = WallItem::Cloud {
                account: "a@example.com".into(),
                item: fav,
            };
            assert!(f.matches(&w, ""));
        }

        let mut g = cloud_item("Paris Trip.jpg", false);
        g.caption = Some("Eiffel tower at dusk".into());
        g.location_name = Some("Paris, France".into());
        let w = WallItem::Cloud {
            account: "a@example.com".into(),
            item: g,
        };
        let plain = ViewFilter::default();
        assert!(plain.matches(&w, "eiffel"));
        assert!(plain.matches(&w, "paris"));
        assert!(plain.matches(&w, "trip"));
        assert!(!plain.matches(&w, "london"));

        let loc = ViewFilter {
            has_location: true,
            ..Default::default()
        };
        assert!(loc.matches(&w, ""));
        assert!(!loc.matches(&photo, ""));

        let cap = ViewFilter {
            has_caption: true,
            ..Default::default()
        };
        assert!(cap.matches(&w, ""));
        assert!(!cap.matches(&photo, ""));

        let shared = ViewFilter {
            shared_only: true,
            ..Default::default()
        };
        assert!(!shared.matches(&w, ""));
    }

    #[test]
    fn tag_input_parsing_and_category_normalising() {
        assert_eq!(
            parse_tags_input("  #Vacation , family;; vacation,   , Road Trip  "),
            vec![
                "Vacation".to_string(),
                "family".to_string(),
                "Road Trip".to_string()
            ]
        );
        assert!(parse_tags_input("   ,, ;; ").is_empty());
        assert_eq!(parse_tags_input("multi\nline").len(), 2);
        // Tags are capped at 32 chars; at most 30 tags are kept.
        let long = "x".repeat(50);
        assert_eq!(parse_tags_input(&long)[0].len(), 32);
        let many: String = (0..40).map(|i| format!("t{i},")).collect();
        assert_eq!(parse_tags_input(&many).len(), 30);
        assert_eq!(normalize_category("  Travel "), Some("Travel".to_string()));
        assert_eq!(normalize_category("   "), None);
        assert_eq!(normalize_category(&"y".repeat(50)).unwrap().len(), 32);
    }

    #[test]
    fn view_filter_matches_tags_categories_and_search() {
        let item = GpItem {
            media_key: "mk1".into(),
            base_url: String::new(),
            width: 1920,
            height: 1080,
            timestamp: 100,
            is_video: false,
            video_duration_ms: None,
            filename: Some("beach.jpg".into()),
            direct_video_url: None,
            auth_thumb_url: None,
            dedup_key: "dd1".into(),
            caption: None,
            size_bytes: 10,
            is_favorite: false,
            is_archived: false,
            is_locked: false,
            is_original_quality: false,
            location_name: None,
            origin: "self".into(),
            collection_key: String::new(),
            is_canonical: true,
        };
        let w = WallItem::Cloud {
            account: "a@example.com".into(),
            item,
        };
        let tags = vec!["Beach".to_string(), "Family".to_string()];
        let cat = Some("Travel".to_string());

        let mut f = ViewFilter::default();
        assert!(f.matches_with_labels(&w, "", &tags, cat.as_deref()));
        f.tag_filter = Some("beach".into());
        assert!(f.matches_with_labels(&w, "", &tags, cat.as_deref()));
        assert!(!f.matches_with_labels(&w, "", &["Work".to_string()], cat.as_deref()));
        f.tag_filter = None;
        f.category_filter = Some("travel".into());
        assert!(f.matches_with_labels(&w, "", &tags, cat.as_deref()));
        assert!(!f.matches_with_labels(&w, "", &tags, Some("Work")));
        assert!(!f.matches_with_labels(&w, "", &tags, None));
        assert_eq!(f.extra_filter_count(), 1);
        // Search also matches tags and category.
        assert!(f.matches_with_labels(&w, "family", &tags, cat.as_deref()));
        assert!(f.matches_with_labels(&w, "travel", &tags, cat.as_deref()));
        assert!(!f.matches_with_labels(&w, "sunset", &tags, cat.as_deref()));
        // Item key helpers.
        assert_eq!(wall_item_key(&w), "cloud:a@example.com:dd1");
        assert_eq!(
            local_item_key(Path::new("C:\\x\\a.jpg")),
            "local:C:\\x\\a.jpg"
        );
    }

    #[test]
    fn auto_tags_from_resolution_and_recurring_filename_words() {
        assert_eq!(resolution_tag(7680, 4320), Some("8K"));
        assert_eq!(resolution_tag(3840, 2160), Some("4K"));
        assert_eq!(resolution_tag(1920, 1080), Some("1080p"));
        assert_eq!(resolution_tag(2040, 1080), Some("1080p"));
        assert_eq!(resolution_tag(1280, 720), Some("720p"));
        assert_eq!(resolution_tag(854, 480), Some("480p"));
        assert_eq!(resolution_tag(640, 360), Some("360p"));
        assert_eq!(resolution_tag(0, 0), None);
        // Extension and short/numeric tokens are dropped.
        assert_eq!(
            name_tokens("ZEBRA-1024_[4K].mkv"),
            vec!["zebra".to_string()]
        );

        let mk = |key: &str, name: &str, w: u32, h: u32| (key.to_string(), name.to_string(), w, h);
        let entries = vec![
            mk("k1", "Vacation Video One.mp4", 1920, 1080),
            mk("k2", "Vacation Video Two.mp4", 1280, 720),
            mk("k3", "Vacation Scene.mkv", 3840, 2160),
            mk("k4", "ZEBRA-1024_[4K].mkv", 0, 0),
            mk("k5", "Other Clip.mp4", 854, 480),
        ];
        let auto = compute_auto_tags(&entries);
        // Resolution first, then recurring words; stopwords ("video", "scene")
        // and one-off words ("zebra", "other") are not auto tags.
        assert_eq!(auto["k1"], vec!["1080p", "vacation"]);
        assert_eq!(auto["k2"], vec!["720p", "vacation"]);
        assert_eq!(auto["k3"], vec!["4K", "vacation"]);
        assert!(auto["k4"].is_empty());
        assert_eq!(auto["k5"], vec!["480p"]);
    }

    #[test]
    fn cleanup_removes_dead_owner_temp_files_only() {
        let dir = std::env::temp_dir().join(format!(
            "lv_app_cleanup_test_{}_{}",
            std::process::id(),
            now_micros()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let dead = 4_294_967_294u32;
        let dead_names = [
            format!("lv_stream_{dead}_0.mp4"),
            format!("localview_cloud_original_{dead}_1.mkv"),
            format!("localview_cloud_video_{dead}_2.mp4"),
            format!("localview_cloud_{dead}_3.jpg"),
            format!("localview_vlc_{dead}_4.mp4"),
            format!(".gphotos_download_{dead}_5_abcd.part"),
        ];
        for name in &dead_names {
            std::fs::write(dir.join(name), b"x").unwrap();
        }
        let live_name = format!("lv_stream_{}_0.mp4", std::process::id());
        std::fs::write(dir.join(&live_name), b"x").unwrap();
        std::fs::write(dir.join("unrelated.txt"), b"x").unwrap();

        let removed = cleanup_stale_temp_files_in(&dir);
        assert_eq!(removed, dead_names.len());
        for name in &dead_names {
            assert!(!dir.join(name).exists(), "{name} should be removed");
        }
        assert!(dir.join(&live_name).exists(), "live-owned file must stay");
        assert!(
            dir.join("unrelated.txt").exists(),
            "unrelated file must stay"
        );
        let _ = std::fs::remove_dir_all(&dir);
        assert!(temp_owner_pid("lv_stream_123_0.mp4").is_some());
        assert!(temp_owner_pid(".gphotos_download_123_0_abcd.part").is_some());
        assert!(temp_owner_pid("unrelated.txt").is_none());
    }

    #[test]
    fn atomic_download_writes_do_not_overwrite_each_other() {
        let dir = std::env::temp_dir().join(format!(
            "lv_app_atomic_test_{}_{}",
            std::process::id(),
            now_micros()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let first = write_unique_file_atomic(&dir, "same.jpg", |part| {
            std::fs::write(part, b"first").map_err(|e| e.to_string())
        })
        .unwrap();
        let second = write_unique_file_atomic(&dir, "same.jpg", |part| {
            std::fs::write(part, b"second").map_err(|e| e.to_string())
        })
        .unwrap();
        assert_ne!(first, second);
        assert_eq!(std::fs::read(&first).unwrap(), b"first");
        assert_eq!(std::fs::read(&second).unwrap(), b"second");
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".part"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "temporary .part files must be removed"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn extracts_ffmpeg_from_zip_and_rejects_bad_crc() {
        fn make_zip(name: &str, data: &[u8], bad_crc: bool) -> Vec<u8> {
            let mut crc = crc32fast::Hasher::new();
            crc.update(data);
            let crc = if bad_crc {
                crc.finalize() ^ 0xFFFF_FFFF
            } else {
                crc.finalize()
            };
            let name = name.as_bytes();
            let mut out = Vec::new();
            // Local file header (stored, no data descriptor).
            out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
            out.extend_from_slice(&20u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&crc.to_le_bytes());
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&(name.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(name);
            out.extend_from_slice(data);
            let cd_offset = out.len() as u32;
            // Central directory entry.
            out.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
            out.extend_from_slice(&20u16.to_le_bytes());
            out.extend_from_slice(&20u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&crc.to_le_bytes());
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&(name.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(name);
            let cd_size = out.len() as u32 - cd_offset;
            // End of central directory.
            out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&1u16.to_le_bytes());
            out.extend_from_slice(&1u16.to_le_bytes());
            out.extend_from_slice(&cd_size.to_le_bytes());
            out.extend_from_slice(&cd_offset.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out
        }

        let dir = std::env::temp_dir().join(format!(
            "lv_app_ffmpeg_zip_test_{}_{}",
            std::process::id(),
            now_micros()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let entry = format!(
            "ffmpeg-test/bin/{}",
            if cfg!(windows) {
                "ffmpeg.exe"
            } else {
                "ffmpeg"
            }
        );
        let zip = dir.join("ok.zip");
        std::fs::write(&zip, make_zip(&entry, b"fake-ffmpeg", false)).unwrap();
        let dest = dir.join("ffmpeg-out");
        extract_ffmpeg_from_zip(&zip, &dest).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"fake-ffmpeg");

        let bad_zip = dir.join("bad.zip");
        std::fs::write(&bad_zip, make_zip(&entry, b"fake-ffmpeg", true)).unwrap();
        let bad_dest = dir.join("ffmpeg-bad");
        assert!(extract_ffmpeg_from_zip(&bad_zip, &bad_dest).is_err());
        assert!(!bad_dest.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn view_mode_keys_round_trip() {
        for mode in ViewMode::ALL {
            assert_eq!(ViewMode::from_key(mode.key()), mode);
            assert!(!mode.label().is_empty());
            assert!(!mode.glyph().is_empty());
        }
        assert_eq!(ViewMode::from_key(""), ViewMode::Details);
        assert_eq!(ViewMode::from_key("unknown"), ViewMode::Details);
        assert_eq!(ViewMode::from_key("medium"), ViewMode::Medium);
        assert_eq!(ViewMode::default(), ViewMode::Details);
        assert_eq!(ViewMode::from_key("XL"), ViewMode::ExtraLarge);
        assert!(!ViewMode::Details.is_grid());
        assert!(ViewMode::Small.is_grid());
        assert!(ViewMode::ExtraLarge.target_row_height() > ViewMode::Small.target_row_height());
    }

    #[test]
    fn oauth_token_cleaning() {
        assert_eq!(clean_oauth_token("  abc123  "), "abc123");
        assert_eq!(clean_oauth_token("oauth_token=def456\n"), "def456");
        assert_eq!(clean_oauth_token("a b\tc\nd"), "abcd");
        assert_eq!(clean_oauth_token("   "), "");
    }

    #[test]
    fn filename_and_formatting_helpers() {
        assert_eq!(sanitize_filename("a/b:c*d?.jpg"), "a_b_c_d_.jpg");
        assert_eq!(sanitize_filename("   "), "download");
        assert_eq!(format_duration(0), "0:00");
        assert_eq!(format_duration(65_000), "1:05");
        assert_eq!(format_duration(3_725_000), "1:02:05");
        assert_eq!(format_bytes(0), "—");
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(1_500_000), "1.5 MB");
        assert_eq!(format_bytes(2_000_000_000), "2.00 GB");
        assert_eq!(origin_label("self"), "Uploaded by you");
        assert_eq!(origin_label("shared"), "Shared with you");
        assert_eq!(origin_label("partner"), "Partner library");

        // unique_path appends a counter when the target exists.
        let dir = std::env::temp_dir().join(format!("lv_app_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let first = unique_path(&dir, "photo.jpg");
        assert_eq!(first, dir.join("photo.jpg"));
        std::fs::write(&first, b"x").unwrap();
        let second = unique_path(&dir, "photo.jpg");
        assert_eq!(second, dir.join("photo (1).jpg"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn inspect_original_container_detects_playable_containers() {
        let dir =
            std::env::temp_dir().join(format!("lv_app_container_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // Faststart MP4: ftyp(32) + moov(64) -> playable progressively, moov ends at 96.
        let mut mp4 = Vec::new();
        mp4.extend_from_slice(&32u32.to_be_bytes());
        mp4.extend_from_slice(b"ftyp");
        mp4.extend_from_slice(&[0u8; 24]);
        mp4.extend_from_slice(&64u32.to_be_bytes());
        mp4.extend_from_slice(b"moov");
        mp4.extend_from_slice(&[0u8; 56]);
        let p = dir.join("fast.mp4");
        std::fs::write(&p, &mp4).unwrap();
        assert_eq!(
            inspect_original_container(&p),
            (OriginalContainer::FaststartMp4, 96)
        );

        // Moov after mdat -> not progressively streamable.
        let mut slow = Vec::new();
        slow.extend_from_slice(&32u32.to_be_bytes());
        slow.extend_from_slice(b"ftyp");
        slow.extend_from_slice(&[0u8; 24]);
        slow.extend_from_slice(&1000u32.to_be_bytes());
        slow.extend_from_slice(b"mdat");
        slow.extend_from_slice(&[0u8; 16]);
        let p = dir.join("slow.mp4");
        std::fs::write(&p, &slow).unwrap();
        assert_eq!(
            inspect_original_container(&p).0,
            OriginalContainer::Mp4Slowstart
        );

        // Matroska/WebM EBML magic.
        let p = dir.join("x.mkv");
        std::fs::write(&p, [0x1a, 0x45, 0xdf, 0xa3, 0, 0, 0, 0]).unwrap();
        assert_eq!(
            inspect_original_container(&p).0,
            OriginalContainer::Other("WebM/MKV".into())
        );
        assert!(inspect_original_container(&p).0.can_stream_with_ffmpeg());

        // MPEG-TS sync bytes at offsets 0 and 188.
        let mut ts = vec![0u8; 189];
        ts[0] = 0x47;
        ts[188] = 0x47;
        let p = dir.join("x.ts");
        std::fs::write(&p, &ts).unwrap();
        assert_eq!(
            inspect_original_container(&p).0,
            OriginalContainer::Other("MPEG-TS".into())
        );

        // Too short to decide yet.
        let p = dir.join("tiny.bin");
        std::fs::write(&p, [1, 2, 3]).unwrap();
        assert_eq!(inspect_original_container(&p).0, OriginalContainer::Pending);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn subtitle_parser_handles_srt_and_vtt() {
        let srt = "1\r\n00:00:01,000 --> 00:00:03,500\r\n<i>Hello</i> &amp; welcome\r\n\r\n2\r\n00:00:04,250 --> 00:00:06,000\r\nSecond\r\nline\r\n";
        let cues = parse_subtitle_str(srt);
        assert_eq!(cues.len(), 2);
        assert_eq!(cues[0].start_ms, 1000);
        assert_eq!(cues[0].end_ms, 3500);
        assert_eq!(cues[0].text, "Hello & welcome");
        assert_eq!(cues[1].start_ms, 4250);
        assert_eq!(cues[1].text, "Second\nline");

        // WebVTT with header, cue settings and MM:SS.mmm timestamps.
        let vtt = "WEBVTT\n\nNOTE comment\n\n00:01.000 --> 00:02.500 align:start\n<v Bob>Hi there</v>\n\n01:00:00.000 --> 01:00:02.000\nHour cue\n";
        let cues = parse_subtitle_str(vtt);
        assert_eq!(cues.len(), 2);
        assert_eq!(cues[0].start_ms, 1000);
        assert_eq!(cues[0].end_ms, 2500);
        assert_eq!(cues[0].text, "Hi there");
        assert_eq!(cues[1].start_ms, 3_600_000);
        assert_eq!(cues[1].end_ms, 3_602_000);

        assert_eq!(subtitle_text_at(&cues, 500), None);
        assert_eq!(subtitle_text_at(&cues, 1500), Some("Hi there"));
        assert_eq!(subtitle_text_at(&cues, 2500), None);
        assert_eq!(subtitle_text_at(&cues, 3_600_500), Some("Hour cue"));

        // UTF-16 LE BOM decoding.
        let mut bytes = vec![0xFF, 0xFE];
        for u in "Hi".encode_utf16() {
            bytes.extend_from_slice(&u.to_le_bytes());
        }
        assert_eq!(decode_subtitle_bytes(&bytes), "Hi");
    }

    #[test]
    fn resolution_sort_modes_and_keys() {
        assert!(SortMode::ALL.contains(&SortMode::ResolutionDesc));
        assert!(SortMode::ALL.contains(&SortMode::ResolutionAsc));
        let hd = cloud("hd", true);
        let mut uhd_item = cloud_item("uhd.mp4", true);
        uhd_item.width = 3840;
        uhd_item.height = 2160;
        let uhd = WallItem::Cloud {
            account: "a@example.com".into(),
            item: uhd_item,
        };
        assert_eq!(uhd.resolution_pixels(), 3840 * 2160);
        assert!(uhd.resolution_pixels() > hd.resolution_pixels());
        assert_eq!(hd.width_height(), (100, 100));

        let mut unknown = cloud_item("unknown.jpg", false);
        unknown.width = 0;
        unknown.height = 0;
        let unknown = WallItem::Cloud {
            account: "a@example.com".into(),
            item: unknown,
        };
        assert_eq!(unknown.resolution_pixels(), 0);
    }

    #[test]
    fn video_loading_status_is_not_treated_as_failure() {
        for msg in [
            "Preparing stream...",
            "Downloading original 42%...",
            "Starting original stream...",
            "Switching to 1080p...",
            "Streaming original in VLC",
            "Loading video",
        ] {
            assert!(video_status_is_loading(msg), "{msg}");
        }
        for msg in [
            "ffmpeg produced no video frames",
            "Could not play the original .mkv in the built-in player",
            "Original download failed: timeout",
            "Quality switch failed: network error",
            "Download failed: HTTP 500",
        ] {
            assert!(!video_status_is_loading(msg), "{msg}");
        }
    }

    #[test]
    fn seek_track_bounds_span_the_full_window() {
        let window_w = 1280.0;
        let (start, width) = seek_track_bounds(window_w);
        assert!((start - 0.0).abs() < 0.01);
        assert!((start + width - window_w).abs() < 0.01);
        // Extremely narrow windows still yield a usable track instead of NaN.
        let (_, narrow) = seek_track_bounds(0.0);
        assert!((narrow - 1.0).abs() < 0.01);
    }

    #[test]
    fn volume_slider_bounds_match_mhc_row_layout() {
        let window_w = 1280.0;
        let (start, width) = player_volume_slider_bounds(window_w);
        assert!((width - PLAYER_SLIDER_W).abs() < 0.01);
        // Digits box + fullscreen + VLC sit to the right of the slider.
        let right_of_slider =
            PLAYER_PCT_W + PLAYER_FS_W + PLAYER_VLC_W + 3.0 * PLAYER_GAP + PLAYER_ROW_PAD;
        assert!((window_w - (start + width) - right_of_slider).abs() < 0.01);
        // Very narrow windows keep a positive width clamp in mouse math.
        let (_, _) = player_volume_slider_bounds(10.0);
    }

    #[test]
    fn container_labels_for_status_bar() {
        assert_eq!(video_container_label("clip.mp4"), "MP4");
        assert_eq!(video_container_label("CLIP.M4V"), "MP4");
        assert_eq!(video_container_label("movie.mkv"), "MKV");
        assert_eq!(video_container_label("clip.webm"), "WebM");
        assert_eq!(video_container_label("transport.ts"), "MPEG-TS");
        assert_eq!(video_container_label("video"), "Video");
        assert_eq!(video_container_label("clip.xyz"), "XYZ");
    }
}
