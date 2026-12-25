//! Audit the mobile-API library pagination: per-page counts, tokens, duplicate
//! detection and metadata completeness.
//! Usage: library_audit <auth-file> [max-pages]

use lv_google::GphotosClient;
use lv_google::mobile_client::MobileClient;
use std::collections::{HashMap, HashSet};
use std::time::Instant;

fn main() -> anyhow::Result<()> {
    let cred = std::env::args()
        .nth(1)
        .expect("usage: library_audit <auth-file> [max-pages]");
    let max_pages: usize = std::env::args()
        .nth(2)
        .and_then(|s| s.parse().ok())
        .unwrap_or(usize::MAX);
    let auth = std::fs::read_to_string(&cred)?.trim().to_string();
    let mut client = MobileClient::new(&auth)?;

    let t0 = Instant::now();
    let mut all = Vec::new();
    let mut seen_keys: HashSet<String> = HashSet::new();
    let mut page_id: Option<String> = None;
    let mut page = 0usize;
    let mut dup_in_page_keys = 0usize;
    let mut dup_across_pages_keys = 0usize;
    let mut repeat_tokens = HashSet::new();
    loop {
        let t = Instant::now();
        let (items, next) = client.list_page(page_id.as_deref())?;
        let n = items.len();
        let mut local = HashSet::new();
        for it in &items {
            if !local.insert(it.media_key.clone()) {
                dup_in_page_keys += 1;
            }
            if !seen_keys.insert(it.media_key.clone()) {
                dup_across_pages_keys += 1;
            }
            all.push(it.clone());
        }
        println!(
            "page {page:>2}: raw={n:>3} unique_in_page={} cumulative={:>4} next={} took={:.2}s{}",
            local.len(),
            all.len(),
            next.as_deref()
                .map(|s| format!("{}ch", s.len()))
                .unwrap_or_else(|| "none".into()),
            t.elapsed().as_secs_f32(),
            items
                .first()
                .map(|i| format!(
                    " first={}",
                    i.display_name().chars().take(40).collect::<String>()
                ))
                .unwrap_or_default(),
        );
        match next {
            Some(tok) if !tok.is_empty() => {
                if !repeat_tokens.insert(tok.clone()) {
                    println!("  STOP: repeated next token (pagination loop)!");
                    break;
                }
                if page + 1 >= max_pages {
                    println!("  stop: max pages reached");
                    break;
                }
                page_id = Some(tok);
                page += 1;
            }
            _ => break,
        }
    }

    println!("\ntotal raw items: {}", all.len());
    println!("unique media_key: {}", seen_keys.len());
    println!(
        "duplicates: in-page keys={dup_in_page_keys} across-page keys={dup_across_pages_keys}"
    );
    println!("elapsed: {:.1}s", t0.elapsed().as_secs_f32());

    let videos = all.iter().filter(|i| i.is_video).count();
    let photos = all.len() - videos;
    let archived = all.iter().filter(|i| i.is_archived).count();
    let locked = all.iter().filter(|i| i.is_locked).count();
    let favs = all.iter().filter(|i| i.is_favorite).count();
    let mut origins: HashMap<String, usize> = HashMap::new();
    for i in &all {
        *origins.entry(i.origin.clone()).or_default() += 1;
    }
    println!(
        "videos={videos} photos={photos} archived={archived} locked={locked} favorites={favs} origins={origins:?}"
    );

    let mut by_dedup: HashMap<&str, usize> = HashMap::new();
    let mut by_name_size: HashMap<(String, u64), Vec<&lv_google::GpItem>> = HashMap::new();
    for i in &all {
        *by_dedup.entry(i.effective_dedup_key()).or_default() += 1;
        by_name_size
            .entry((i.display_name(), i.size_bytes))
            .or_default()
            .push(i);
    }
    let dup_dedup = by_dedup.values().filter(|&&c| c > 1).count();
    println!(
        "distinct dedup keys: {} (keys shared by >1 item: {dup_dedup})",
        by_dedup.len()
    );
    let dup_groups: Vec<_> = by_name_size.iter().filter(|(_, v)| v.len() > 1).collect();
    let dup_items: usize = dup_groups.iter().map(|(_, v)| v.len()).sum();
    println!(
        "same (filename,size) groups: {} covering {} items",
        dup_groups.len(),
        dup_items
    );
    for ((name, size), items) in dup_groups.iter().take(8) {
        println!(
            "  DUP x{} {} ({} bytes, video={}):",
            items.len(),
            name.chars().take(50).collect::<String>(),
            size,
            items[0].is_video
        );
        for it in items.iter().take(4) {
            println!(
                "      key={} dedup={} type={} dims={}x{} ts={} archived={} origin={}",
                it.media_key,
                it.effective_dedup_key(),
                if it.is_video { "vid" } else { "img" },
                it.width,
                it.height,
                it.timestamp,
                it.is_archived,
                it.origin
            );
        }
    }

    // For duplicate pairs, compare all non-secret fields and list positions.
    let mut by_dedup_list: HashMap<&str, Vec<usize>> = HashMap::new();
    for (idx, i) in all.iter().enumerate() {
        by_dedup_list
            .entry(i.effective_dedup_key())
            .or_default()
            .push(idx);
    }
    let mut adjacent = 0usize;
    let mut same_page = 0usize;
    let mut pairs_total = 0usize;
    let mut diff_fields: HashMap<&'static str, usize> = HashMap::new();
    for idxs in by_dedup_list.values().filter(|v| v.len() == 2) {
        pairs_total += 1;
        let a = &all[idxs[0]];
        let b = &all[idxs[1]];
        if idxs[1] == idxs[0] + 1 {
            adjacent += 1;
        }
        if idxs[0] < 538 && idxs[1] < 538
            || (538..1038).contains(&idxs[0]) && (538..1038).contains(&idxs[1])
            || (1038..1538).contains(&idxs[0]) && (1038..1538).contains(&idxs[1])
            || idxs[0] >= 1538 && idxs[1] >= 1538
        {
            same_page += 1;
        }
        for (name, diff) in [
            ("media_key", a.media_key != b.media_key),
            ("base_url", a.base_url != b.base_url),
            ("width", a.width != b.width),
            ("height", a.height != b.height),
            ("timestamp", a.timestamp != b.timestamp),
            ("is_video", a.is_video != b.is_video),
            ("duration", a.video_duration_ms != b.video_duration_ms),
            ("filename", a.filename != b.filename),
            ("dedup", a.dedup_key != b.dedup_key),
            ("caption", a.caption != b.caption),
            ("size", a.size_bytes != b.size_bytes),
            ("favorite", a.is_favorite != b.is_favorite),
            (
                "original_quality",
                a.is_original_quality != b.is_original_quality,
            ),
            ("location", a.location_name != b.location_name),
            ("origin", a.origin != b.origin),
            ("collection_key", a.collection_key != b.collection_key),
            (
                "direct_url",
                a.direct_video_url.is_some() != b.direct_video_url.is_some(),
            ),
        ] {
            if diff {
                *diff_fields.entry(name).or_default() += 1;
            }
        }
    }
    let canonical = all.iter().filter(|i| i.is_canonical).count();
    let non_canonical = all.len() - canonical;
    let canon_keys: HashSet<&str> = all
        .iter()
        .filter(|i| i.is_canonical)
        .map(|i| i.media_key.as_str())
        .collect();
    let noncanon_keys: HashSet<&str> = all
        .iter()
        .filter(|i| !i.is_canonical)
        .map(|i| i.media_key.as_str())
        .collect();
    println!(
        "canonical={canonical} non_canonical={non_canonical} distinct_canonical_keys={} distinct_noncanonical_keys={}",
        canon_keys.len(),
        noncanon_keys.len()
    );
    let mut pair_patterns: HashMap<(bool, bool), usize> = HashMap::new();
    for idxs in by_dedup_list.values().filter(|v| v.len() == 2) {
        *pair_patterns
            .entry((all[idxs[0]].is_canonical, all[idxs[1]].is_canonical))
            .or_default() += 1;
    }
    println!("canonicalness of pair members (a,b): {pair_patterns:?}");
    let alb_early = client.list_albums().unwrap_or_default();
    let album_keys: HashSet<String> = alb_early.iter().map(|a| a.media_key.clone()).collect();
    let coll_match = |it: &lv_google::GpItem| album_keys.contains(&it.collection_key);
    println!(
        "collection_key matches album keys: canonical={} non_canonical={} empty_coll={}",
        all.iter()
            .filter(|i| i.is_canonical && coll_match(i))
            .count(),
        all.iter()
            .filter(|i| !i.is_canonical && coll_match(i))
            .count(),
        all.iter().filter(|i| i.collection_key.is_empty()).count()
    );
    let canon_videos = all.iter().filter(|i| i.is_canonical && i.is_video).count();
    let canon_photos = all.iter().filter(|i| i.is_canonical && !i.is_video).count();
    println!("canonical breakdown: videos={canon_videos} photos={canon_photos}");
    let mut canon_coll: HashMap<&str, usize> = HashMap::new();
    for i in all.iter().filter(|i| i.is_canonical) {
        *canon_coll.entry(i.collection_key.as_str()).or_default() += 1;
    }
    println!("canonical distinct collection_keys: {}", canon_coll.len());
    let mut noncanon_per_album: HashMap<&str, usize> = HashMap::new();
    for i in all.iter().filter(|i| !i.is_canonical) {
        *noncanon_per_album
            .entry(i.collection_key.as_str())
            .or_default() += 1;
    }
    for a in alb_early.iter().take(6) {
        println!(
            "  album '{}' reported={} noncanonical_in_album={}",
            a.title.chars().take(30).collect::<String>(),
            a.item_count,
            noncanon_per_album
                .get(a.media_key.as_str())
                .copied()
                .unwrap_or(0)
        );
    }
    let mut multi_dup_keys = 0usize;
    for (k, idxs) in &by_dedup_list {
        if idxs.len() > 2 {
            multi_dup_keys += 1;
            let _ = k;
        }
    }
    println!("dedup keys with >2 items: {multi_dup_keys}");
    println!(
        "cross-page duplicate media_keys canonical: {} noncanonical: {}",
        all.iter()
            .enumerate()
            .filter(|(idx, i)| all.iter().take(*idx).any(|p| p.media_key == i.media_key))
            .filter(|(_, i)| i.is_canonical)
            .count(),
        all.iter()
            .enumerate()
            .filter(|(idx, i)| all.iter().take(*idx).any(|p| p.media_key == i.media_key))
            .filter(|(_, i)| !i.is_canonical)
            .count()
    );
    let canon_dedup: HashSet<&str> = all
        .iter()
        .filter(|i| i.is_canonical)
        .map(|i| i.effective_dedup_key())
        .collect();
    let noncanon_matched = all
        .iter()
        .filter(|i| !i.is_canonical && canon_dedup.contains(i.effective_dedup_key()))
        .count();
    println!(
        "canonical distinct dedup keys={} noncanonical entries with canonical counterpart={noncanon_matched}/{}",
        canon_dedup.len(),
        non_canonical
    );
    let mut album_mismatch = 0usize;
    for a in &alb_early {
        let actual = noncanon_per_album
            .get(a.media_key.as_str())
            .copied()
            .unwrap_or(0) as u32;
        if actual != a.item_count {
            album_mismatch += 1;
            if album_mismatch <= 5 {
                println!(
                    "  ALBUM COUNT MISMATCH '{}' reported={} actual={}",
                    a.title, a.item_count, actual
                );
            }
        }
    }
    println!(
        "album count mismatches: {album_mismatch}/{}",
        alb_early.len()
    );
    println!("dedup pairs: {pairs_total} adjacent={adjacent} within_same_page={same_page}");
    println!("fields differing within pairs: {diff_fields:?}");
    for idxs in by_dedup_list.values().filter(|v| v.len() == 2).take(2) {
        let a = &all[idxs[0]];
        let b = &all[idxs[1]];
        println!(
            "  PAIR idx={:?} coll_a={:?} coll_b={:?} base_eq={} fav={} origq={} loc={:?}",
            idxs,
            a.collection_key,
            b.collection_key,
            a.base_url == b.base_url,
            a.is_favorite,
            a.is_original_quality,
            a.location_name
        );
    }

    let zero_dims = all.iter().filter(|i| i.width == 0 || i.height == 0).count();
    let no_name = all
        .iter()
        .filter(|i| i.filename.as_deref().unwrap_or("").is_empty())
        .count();
    let no_ts = all.iter().filter(|i| i.timestamp == 0).count();
    let zero_dur_vid = all
        .iter()
        .filter(|i| i.is_video && i.video_duration_ms.is_none())
        .count();
    let zero_size = all.iter().filter(|i| i.size_bytes == 0).count();
    println!(
        "metadata gaps: zero_dims={zero_dims} no_filename={no_name} zero_timestamp={no_ts} video_no_duration={zero_dur_vid} zero_size={zero_size}"
    );
    if zero_dims > 0 {
        for it in all.iter().filter(|i| i.width == 0 || i.height == 0).take(8) {
            println!(
                "  nodim: {} key={} video={} dur={:?} size={}",
                it.display_name().chars().take(60).collect::<String>(),
                it.media_key,
                it.is_video,
                it.video_duration_ms,
                it.size_bytes
            );
        }
    }

    let albums = client.list_albums().unwrap_or_default();
    println!("albums: {}", albums.len());
    for a in albums.iter().take(6) {
        println!(
            "  album '{}' count={} key={} shared={}",
            a.title.chars().take(40).collect::<String>(),
            a.item_count,
            a.media_key,
            a.is_shared
        );
    }
    Ok(())
}
