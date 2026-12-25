//! Print the most frequent filename words across the canonical library so the
//! auto-tag stopword list can be tuned against real data.
//! Usage: name_words <auth-file> [top]

use lv_google::GphotosClient;
use std::collections::{HashMap, HashSet};

fn main() -> anyhow::Result<()> {
    let cred = std::env::args()
        .nth(1)
        .expect("usage: name_words <auth-file> [top]");
    let top: usize = std::env::args()
        .nth(2)
        .and_then(|s| s.parse().ok())
        .unwrap_or(70);
    let auth = std::fs::read_to_string(&cred)?.trim().to_string();
    let mut client = lv_google::mobile_client::MobileClient::new(&auth)?;
    let items = client.list_all()?;

    fn tokens(name: &str) -> Vec<String> {
        let stem = match name.rsplit_once('.') {
            Some((s, ext)) if ext.len() <= 5 && ext.chars().all(|c| c.is_ascii_alphanumeric()) => s,
            _ => name,
        };
        let mut out: Vec<String> = Vec::new();
        let mut cur = String::new();
        for c in stem.chars() {
            if c.is_alphanumeric() {
                cur.extend(c.to_lowercase());
            } else if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
        }
        if !cur.is_empty() {
            out.push(cur);
        }
        out.retain(|t| t.chars().count() >= 3 && !t.chars().all(|c| c.is_ascii_digit()));
        out
    }

    let mut counts: HashMap<String, usize> = HashMap::new();
    let mut total = 0usize;
    let mut seen = HashSet::new();
    for it in &items {
        // canonical only, unique dedup key (one per asset)
        if !it.is_canonical || !seen.insert(it.effective_dedup_key().to_string()) {
            continue;
        }
        total += 1;
        let toks: HashSet<String> = tokens(&it.display_name()).into_iter().collect();
        for t in toks {
            *counts.entry(t).or_default() += 1;
        }
    }
    let mut ranked: Vec<(String, usize)> = counts.into_iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    println!("unique assets: {total}");
    for (i, (w, c)) in ranked.iter().take(top).enumerate() {
        let pct = *c as f64 * 100.0 / total.max(1) as f64;
        println!("{i:>3}. {w:<24} {c:>4} ({pct:.1}%)");
    }
    println!("total distinct tokens: {}", ranked.len());

    // Filtered candidate for auto-tags (generic words / file noise removed).
    let stop: HashSet<&str> = [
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
        "gets",
        "fucked",
        "fucking",
    ]
    .into_iter()
    .collect();
    let filtered: Vec<&(String, usize)> = ranked
        .iter()
        .filter(|(w, c)| !stop.contains(w.as_str()) && *c >= 4 && w.len() >= 3)
        .collect();
    println!("\n-- filtered top 60 (count>=4) --");
    for (i, (w, c)) in filtered.iter().take(60).enumerate() {
        println!("{i:>3}. {w:<24} {c:>4}");
    }
    Ok(())
}
