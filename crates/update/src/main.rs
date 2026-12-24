//! `bunker-update new <key file>`                              makes a secret key, and shows its public one
//! `bunker-update sign <key file> <version> <installer> <json>` signs an installer

use bunker_update::{Offer, PUBLIC_KEY, new_key, public};
use std::io::Write;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["new", file] => {
            let key = new_key()?;
            let mut how = std::fs::OpenOptions::new();
            // Never over an old key
            how.write(true).create_new(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut how, 0o600);
            how.open(file)?.write_all(key.as_bytes())?;
            println!("{}", public(&key).ok_or("The new key does not work")?);
        }
        ["sign", key, version, installer, to] => {
            let key = std::fs::read_to_string(key)?;
            if public(&key).as_deref() != Some(PUBLIC_KEY.trim()) {
                return Err("This key does not belong to crates/update/public.key, so no client would trust it".into());
            }
            let offer = Offer::sign(&key, version, std::fs::File::open(installer)?)?;
            std::fs::write(to, serde_json::to_vec_pretty(&offer)?)?;
        }
        _ => return Err("bunker-update new <key file> | sign <key file> <version> <installer> <json>".into()),
    }
    Ok(())
}
