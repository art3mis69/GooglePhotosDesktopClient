use lv_core::{
    BAND_HEIGHT, LibraryDb, MAX_ASPECT, MIN_ASPECT, MediaItem, MediaKind, compute_wall_layout,
    is_supported_media, media::ScannedFile, visible_band_range,
};
use std::path::PathBuf;

fn sample_item(id: i64, display_date: i64, w: u32, h: u32) -> MediaItem {
    MediaItem {
        id,
        path: PathBuf::from(format!("C:\\photos\\img_{id}.jpg")),
        folder_root: PathBuf::from("C:\\photos"),
        kind: MediaKind::Image,
        size: 1024,
        mtime: display_date,
        display_date,
        exif_date: None,
        width: Some(w),
        height: Some(h),
        metadata_checked: true,
    }
}

#[test]
fn supported_media_extensions() {
    for ext in [
        "jpg", "JPEG", "png", "gif", "webp", "heic", "heif", "bmp", "tif", "mp4", "MOV", "webm",
        "mkv", "avi", "m4v", "3gp", "ts", "MTS", "m2ts", "mpg", "mpeg", "wmv", "flv",
    ] {
        let p = PathBuf::from(format!("file.{ext}"));
        assert!(is_supported_media(&p), "expected {ext} to be supported");
    }
    assert!(!is_supported_media(&PathBuf::from("notes.txt")));
    assert!(!is_supported_media(&PathBuf::from("archive.zip")));
}

#[test]
fn db_sync_updates_only_changed_and_removes_missing() {
    let mut db = LibraryDb::open_in_memory().unwrap();
    let root = PathBuf::from("C:\\pics");
    let f1 = ScannedFile {
        path: PathBuf::from("C:\\pics\\a.jpg"),
        folder_root: root.clone(),
        kind: MediaKind::Image,
        size: 100,
        mtime: 1_700_000_000,
        mtime_ns: 1_700_000_000_100_000_000,
    };
    let f2 = ScannedFile {
        path: PathBuf::from("C:\\pics\\b.mp4"),
        folder_root: root.clone(),
        kind: MediaKind::Video,
        size: 200,
        mtime: 1_700_000_100,
        mtime_ns: 1_700_000_100_100_000_000,
    };

    let s1 = db.sync_folder(&root, &[f1.clone(), f2.clone()]).unwrap();
    assert_eq!(s1.added, 2);
    assert_eq!(s1.updated, 0);
    assert_eq!(s1.removed, 0);
    assert_eq!(db.count().unwrap(), 2);

    // Rescan with f1 unchanged, f2 size changed -> 1 unchanged, 1 updated
    let mut f2_mod = f2.clone();
    f2_mod.size = 250;
    let s2 = db.sync_folder(&root, &[f1.clone(), f2_mod]).unwrap();
    assert_eq!(s2.added, 0);
    assert_eq!(s2.updated, 1);
    assert_eq!(s2.unchanged, 1);
    assert_eq!(s2.removed, 0);

    // Same size and same whole-second mtime, but a different nanosecond
    // timestamp must still be detected as changed.
    let mut f1_mod = f1.clone();
    f1_mod.mtime_ns += 1;
    let mut f2_changed = f2.clone();
    f2_changed.size = 250;
    let s_subsec = db.sync_folder(&root, &[f1_mod, f2_changed]).unwrap();
    assert_eq!(s_subsec.updated, 1);
    assert_eq!(s_subsec.unchanged, 1);
    assert_eq!(s_subsec.added, 0);

    // Rescan with f2 deleted -> 1 removed
    let s3 = db.sync_folder(&root, &[f1]).unwrap();
    assert_eq!(s3.removed, 1);
    assert_eq!(db.count().unwrap(), 1);
}

#[test]
fn masonry_clamps_extreme_aspects_and_groups_by_month() {
    // 2024-05-01 and 2024-04-01 UTC
    let may = 1_714_521_600;
    let apr = 1_711_929_600;
    let items = vec![
        sample_item(1, may, 100, 10_000), // super tall -> clamped to MIN_ASPECT
        sample_item(2, may, 10_000, 100), // super wide -> clamped to MAX_ASPECT
        sample_item(3, apr, 4000, 3000),
    ];

    let layout = compute_wall_layout(&items, 1000.0, 220.0, 8.0);
    assert_eq!(layout.months.len(), 2);
    assert_eq!(layout.months[0].label, "May 2024");
    assert_eq!(layout.months[1].label, "Apr 2024");
    assert!(layout.months[1].y > layout.months[0].y);

    let t1 = &layout.tiles[0];
    let t2 = &layout.tiles[1];
    let ar1 = t1.width / t1.height;
    let ar2 = t2.width / t2.height;
    assert!(
        (ar1 - MIN_ASPECT).abs() < 0.01,
        "expected MIN_ASPECT, got {ar1}"
    );
    assert!(
        (ar2 - MAX_ASPECT).abs() < 0.01,
        "expected MAX_ASPECT, got {ar2}"
    );

    // Band culling should return only intersecting bands.
    let range = visible_band_range(0.0, BAND_HEIGHT, 0.0, BAND_HEIGHT, layout.bands.len());
    assert!(range.start == 0);
    assert!(range.end >= 1 && range.end <= layout.bands.len());
}

#[test]
fn db_stores_item_tags_and_categories() {
    let mut db = LibraryDb::open_in_memory().unwrap();
    let key = "cloud:test@example.com:dedup123";
    db.set_item_tags(key, &["Vacation".to_string(), "Family".to_string()])
        .unwrap();
    db.set_item_category(key, Some("Travel")).unwrap();
    db.set_item_tags("local:C:\\pics\\a.jpg", &["Sunset".to_string()])
        .unwrap();

    let tags = db.all_item_tags().unwrap();
    assert_eq!(
        tags.get(key).unwrap(),
        &vec!["Family".to_string(), "Vacation".to_string()]
    );
    assert_eq!(
        tags.get("local:C:\\pics\\a.jpg").unwrap(),
        &vec!["Sunset".to_string()]
    );
    let cats = db.all_item_categories().unwrap();
    assert_eq!(cats.get(key).map(String::as_str), Some("Travel"));

    // Replacing tags removes old ones; clearing the category deletes it.
    db.set_item_tags(key, &["Beach".to_string()]).unwrap();
    db.set_item_category(key, None).unwrap();
    let tags = db.all_item_tags().unwrap();
    assert_eq!(tags.get(key).unwrap(), &vec!["Beach".to_string()]);
    assert!(!db.all_item_categories().unwrap().contains_key(key));

    // Removing all tags drops the item's tag entry.
    db.set_item_tags(key, &[]).unwrap();
    assert!(!db.all_item_tags().unwrap().contains_key(key));
}
