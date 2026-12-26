//! Dump the DASH manifest for the first video matching a needle.
//! Usage: dump_manifest <auth-file> <needle> <out-file>

use lv_google::GphotosClient;

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let cred = args
        .next()
        .expect("usage: dump_manifest <auth> <needle> <out>");
    let needle = args.next().unwrap_or_default().to_lowercase();
    let out = args.next().expect("out file");
    let auth = std::fs::read_to_string(&cred)?.trim().to_string();
    let mut client = lv_google::mobile_client::MobileClient::new(&auth)?;
    let items = client.list_all()?;
    let item = items
        .into_iter()
        .find(|i| i.is_video && i.display_name().to_lowercase().contains(&needle))
        .ok_or_else(|| anyhow::anyhow!("no item matching {needle:?}"))?;
    let manifest = client.get_dash_manifest(&item.media_key)?;
    std::fs::write(&out, &manifest)?;
    println!("wrote {} bytes for {}", manifest.len(), item.display_name());
    Ok(())
}
