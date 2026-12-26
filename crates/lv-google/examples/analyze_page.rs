//! Debug example: recursively parse a raw protobuf response and print its field
//! structure — the tree of the first few items plus aggregate statistics across
//! all items — to inspect the library page schema.
//!
//! Usage: cargo run -p lv-google --release --example analyze_page -- <raw-response-file>

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::fs;

#[derive(Debug, Clone)]
enum Node {
    Varint(u64),
    Fixed64(u64),
    Fixed32(u32),
    Str(String),
    Bytes(Vec<u8>),
    Msg(Vec<(u32, Node)>),
}

fn read_varint(data: &[u8], pos: usize) -> Option<(u64, usize)> {
    let mut value = 0u64;
    let mut shift = 0u32;
    let mut i = pos;
    loop {
        if i >= data.len() {
            return None;
        }
        let b = data[i] as u64;
        value |= (b & 0x7F) << shift;
        i += 1;
        if b & 0x80 == 0 {
            return Some((value, i - pos));
        }
        shift += 7;
        if shift >= 64 {
            return None;
        }
    }
}

/// Try to parse the whole slice as a protobuf message; None if any field is malformed.
fn parse_msg(data: &[u8]) -> Option<Vec<(u32, Node)>> {
    let mut fields = Vec::new();
    let mut pos = 0usize;
    while pos < data.len() {
        let (key, kl) = read_varint(data, pos)?;
        pos += kl;
        let fno = (key >> 3) as u32;
        let wt = (key & 7) as u8;
        if fno == 0 {
            return None;
        }
        let node = match wt {
            0 => {
                let (v, l) = read_varint(data, pos)?;
                pos += l;
                Node::Varint(v)
            }
            1 => {
                if pos + 8 > data.len() {
                    return None;
                }
                let v = u64::from_le_bytes(data[pos..pos + 8].try_into().ok()?);
                pos += 8;
                Node::Fixed64(v)
            }
            2 => {
                let (l, ll) = read_varint(data, pos)?;
                pos += ll;
                let end = pos.checked_add(l as usize)?;
                if end > data.len() {
                    return None;
                }
                let sub = &data[pos..end];
                pos = end;
                if let Some(subfields) = parse_msg(sub) {
                    Node::Msg(subfields)
                } else if let Ok(s) = std::str::from_utf8(sub) {
                    if s.chars().all(|c| !c.is_control()) {
                        Node::Str(s.to_string())
                    } else {
                        Node::Bytes(sub.to_vec())
                    }
                } else {
                    Node::Bytes(sub.to_vec())
                }
            }
            5 => {
                if pos + 4 > data.len() {
                    return None;
                }
                let v = u32::from_le_bytes(data[pos..pos + 4].try_into().ok()?);
                pos += 4;
                Node::Fixed32(v)
            }
            _ => return None,
        };
        fields.push((fno, node));
    }
    Some(fields)
}

fn preview(s: &str, n: usize) -> String {
    if s.len() > n {
        format!("{}…", &s[..n])
    } else {
        s.to_string()
    }
}

/// Print the field tree of one node with indentation.
fn print_tree(fields: &[(u32, Node)], depth: usize, max_depth: usize) {
    for (fno, node) in fields {
        let indent = "  ".repeat(depth);
        match node {
            Node::Msg(sub) => {
                println!("{indent}[{fno}] msg ({} fields)", sub.len());
                if depth < max_depth {
                    print_tree(sub, depth + 1, max_depth);
                } else {
                    println!("{indent}  …");
                }
            }
            Node::Str(s) => println!("{indent}[{fno}] str len={} {}", s.len(), preview(s, 60)),
            Node::Varint(v) => println!("{indent}[{fno}] varint {v}{}", annotate(*v)),
            Node::Fixed64(v) => println!("{indent}[{fno}] fixed64 {v}"),
            Node::Fixed32(v) => println!("{indent}[{fno}] fixed32 {v}"),
            Node::Bytes(b) => println!("{indent}[{fno}] bytes len={}", b.len()),
        }
    }
}

/// Annotate varints that look like timestamps, durations or dimensions.
fn annotate(v: u64) -> String {
    let mut notes: Vec<&str> = Vec::new();
    if (1_600_000_000..2_000_000_000).contains(&v) {
        notes.push("← unix-secs (2020-2033)");
    }
    if (1_600_000_000_000..2_000_000_000_000).contains(&v) {
        notes.push("← unix-millis");
    }
    if (1..=100_000).contains(&v) {
        notes.push("← small");
    }
    if notes.is_empty() {
        String::new()
    } else {
        format!(" {}", notes.join(" "))
    }
}

/// Collect aggregate stats for every field path across many items.
fn collect_stats(fields: &[(u32, Node)], prefix: &str, out: &mut BTreeMap<String, FieldStat>) {
    for (fno, node) in fields {
        let path = if prefix.is_empty() {
            format!("{fno}")
        } else {
            format!("{prefix}.{fno}")
        };
        let stat = out.entry(path.clone()).or_default();
        match node {
            Node::Varint(v) => {
                stat.count += 1;
                stat.vmin = stat.vmin.map_or(Some(*v), |m| Some(m.min(*v)));
                stat.vmax = stat.vmax.map_or(Some(*v), |m| Some(m.max(*v)));
            }
            Node::Str(s) => {
                stat.count += 1;
                stat.str_samples.push(preview(s, 40));
            }
            Node::Bytes(_) => {
                stat.count += 1;
            }
            Node::Fixed64(_) | Node::Fixed32(_) => {
                stat.count += 1;
            }
            Node::Msg(sub) => {
                stat.count += 1;
                collect_stats(sub, &path, out);
            }
        }
    }
}

#[derive(Default)]
struct FieldStat {
    count: usize,
    vmin: Option<u64>,
    vmax: Option<u64>,
    str_samples: Vec<String>,
}

fn main() -> anyhow::Result<()> {
    let path = std::env::args()
        .nth(1)
        .expect("usage: analyze_page <raw-response-file>");
    let data = fs::read(&path)?;
    println!("Loaded {} bytes", data.len());

    let top = parse_msg(&data).expect("failed to parse response as protobuf");
    println!("Top-level: {} fields\n", top.len());

    // Focused dump mode: show complete strings for key paths.
    if let Some(Node::Msg(subs)) = top.iter().find(|(f, _)| *f == 1).map(|(_, n)| n) {
        println!("Total subfields: {}", subs.len());
        // First subfield: expected continuation token.
        if let Some((fno, Node::Str(tok))) = subs.first() {
            println!(
                "[sub0 field {fno}] token? len={} value:\n{}\n",
                tok.len(),
                tok
            );
        }
        // Last 3 subfields: what are they?
        for (i, (fno, node)) in subs.iter().rev().take(3).enumerate() {
            let idx = subs.len() - 1 - i;
            println!("[sub{idx} field {fno}]: {}", brief(node));
        }
        println!();

        // First item: dump ALL strings fully.
        let items: Vec<&Node> = subs
            .iter()
            .filter(|(f, n)| *f == 2 && matches!(n, Node::Msg(_)))
            .map(|(_, n)| n)
            .collect();
        println!("Items found: {}", items.len());

        // Cross-check: do field-18 entries (key -> lh3 url) cover the items' own keys?
        let mut own_keys: std::collections::HashMap<String, bool> =
            std::collections::HashMap::new(); // key -> is_video
        for node in items.iter() {
            if let Node::Msg(item) = node {
                let key = item.iter().find_map(|(f, n)| {
                    if *f == 1
                        && let Node::Str(s) = n
                    {
                        return Some(s.clone());
                    }
                    None
                });
                let is_video = item.iter().any(|(f, n)| *f == 5 && matches!(n, Node::Msg(m)
                    if m.iter().any(|(ff, nn)| *ff == 1 && matches!(nn, Node::Varint(v) if *v == 2))));
                if let Some(k) = key {
                    own_keys.insert(k, is_video);
                }
            }
        }
        let mut f18_keys: std::collections::HashSet<String> = std::collections::HashSet::new();
        for node in items.iter() {
            if let Node::Msg(item) = node {
                for (f, n) in item {
                    if *f == 18
                        && let Node::Msg(entry) = n
                    {
                        let k = entry.iter().find_map(|(ef, en)| {
                            if *ef == 1
                                && let Node::Msg(inner) = en
                            {
                                return inner.iter().find_map(|(iff, inn)| {
                                    if *iff == 1
                                        && let Node::Str(s) = inn
                                    {
                                        return Some(s.clone());
                                    }
                                    None
                                });
                            }
                            None
                        });
                        if let Some(k) = k {
                            f18_keys.insert(k);
                        }
                    }
                }
            }
        }
        let mut own_in_18 = 0usize;
        let mut videos = 0usize;
        let mut videos_in_18 = 0usize;
        let mut photos = 0usize;
        let mut photos_in_18 = 0usize;
        for (k, is_video) in &own_keys {
            let covered = f18_keys.contains(k);
            if *is_video {
                videos += 1;
                if covered {
                    videos_in_18 += 1;
                }
            } else {
                photos += 1;
                if covered {
                    photos_in_18 += 1;
                }
            }
            if covered {
                own_in_18 += 1;
            }
        }
        println!(
            "Own keys: {} (videos {videos}, photos {photos})",
            own_keys.len()
        );
        println!("Field-18 entries: {} unique keys", f18_keys.len());
        println!(
            "Own keys covered by field-18: {own_in_18} (videos {videos_in_18}, photos {photos_in_18})"
        );

        if let Some(Node::Msg(first)) = items.first() {
            println!("--- first item full dump ---");
            print_full(first, 0);
        }
        // A photo item (5.1 == 1) for comparison.
        for node in items.iter().skip(1) {
            if let Node::Msg(item) = node {
                let is_photo = item
                    .iter()
                    .any(|(f, n)| *f == 5 && matches!(n, Node::Msg(m) if m.iter().any(|(ff, nn)| *ff == 1 && matches!(nn, Node::Varint(v) if *v == 1))));
                if is_photo {
                    println!("--- first PHOTO item full dump ---");
                    print_full(item, 0);
                    break;
                }
            }
        }
    }
    Ok(())
}

fn brief(node: &Node) -> String {
    match node {
        Node::Msg(m) => format!("msg ({} fields)", m.len()),
        Node::Str(s) => format!("str len={} {}", s.len(), preview(s, 50)),
        Node::Varint(v) => format!("varint {v}"),
        Node::Fixed64(v) => format!("fixed64 {v}"),
        Node::Fixed32(v) => format!("fixed32 {v}"),
        Node::Bytes(b) => format!("bytes len={}", b.len()),
    }
}

fn print_full(fields: &[(u32, Node)], depth: usize) {
    for (fno, node) in fields {
        let indent = "  ".repeat(depth);
        match node {
            Node::Msg(sub) => {
                println!("{indent}[{fno}] msg:");
                print_full(sub, depth + 1);
            }
            Node::Str(s) => println!("{indent}[{fno}] str: {s}"),
            Node::Varint(v) => println!("{indent}[{fno}] varint: {v}{}", annotate(*v)),
            Node::Fixed64(v) => println!("{indent}[{fno}] fixed64: {v}"),
            Node::Fixed32(v) => println!("{indent}[{fno}] fixed32: {v}"),
            Node::Bytes(b) => println!("{indent}[{fno}] bytes len={}", b.len()),
        }
    }
}
