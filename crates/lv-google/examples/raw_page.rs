//! Debug example: mint a bearer from a credential file, POST the raw library-page
//! protobuf request, and dump the response bytes for offline analysis.
//!
//! Usage: cargo run -p lv-google --release --example raw_page -- <auth-data-file> <out-file>

use anyhow::Result;
use std::fs;
use std::time::Instant;

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let cred_path = args
        .next()
        .expect("usage: raw_page <auth-data-file> <out-file>");
    let out_path = args
        .next()
        .expect("usage: raw_page <auth-data-file> <out-file>");

    let auth_data = fs::read_to_string(&cred_path)?.trim().to_string();
    let mut client = lv_google::mobile_client::MobileClient::new(&auth_data)?;

    // We need the raw response, which list_page hides. Re-implement the calls
    // through the public trait first to reuse the bearer mint, then use the
    // debug hook exposed by the crate.
    let t0 = Instant::now();
    let raw = client.debug_raw_library_page()?;
    println!(
        "Response: {} bytes in {:.1}s",
        raw.len(),
        t0.elapsed().as_secs_f32()
    );

    // Hex + ASCII preview of the first 512 bytes.
    let preview = raw.len().min(512);
    for (i, chunk) in raw[..preview].chunks(16).enumerate() {
        let hex: Vec<String> = chunk.iter().map(|b| format!("{b:02x}")).collect();
        let ascii: String = chunk
            .iter()
            .map(|&b| {
                if (0x20..0x7f).contains(&b) {
                    b as char
                } else {
                    '.'
                }
            })
            .collect();
        println!("{:08x}  {:<48}  {}", i * 16, hex.join(" "), ascii);
    }

    fs::write(&out_path, &raw)?;
    println!("Wrote {} bytes to {out_path}", raw.len());
    Ok(())
}
