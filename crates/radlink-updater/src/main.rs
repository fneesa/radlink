//! Keeps an installed RADLINK up to date on Windows.
//!
//! A scheduled task runs `radlink-updater --update` as SYSTEM. The same program makes the signed
//! update information when a release is built (`--manifest`), on any system.

// Other systems only build and check the update information.
#[cfg_attr(not(windows), allow(dead_code))]
mod feed;
#[cfg(windows)]
mod windows;

use std::path::Path;

use feed::Res;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Err(e) = run(&args) {
        eprintln!("Error: {e}");
        std::process::exit(1);
    }
}

fn run(args: &[String]) -> Res<()> {
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["--new-key"] => {
            let (private, public) = feed::new_key()?;
            println!("private {private}\npublic {public}");
        }
        // The key is not an argument: other users can see those.
        ["--manifest", setup, version] => {
            let key = std::env::var("RADLINK_UPDATE_KEY").map_err(|_| "RADLINK_UPDATE_KEY is not set")?;
            print!("{}", feed::sign(Path::new(setup), version, &key)?);
        }
        // Fails if the public key that programs are built with does not belong to the private one.
        ["--check-manifest", file] => {
            let r = feed::verify(&std::fs::read_to_string(file)?, PUBLIC_KEY)?;
            println!("version {} is signed with the built-in key", r.version());
        }
        #[cfg(windows)]
        ["--install-task"] => windows::install_task()?,
        #[cfg(windows)]
        ["--remove-task"] => windows::remove_task()?,
        #[cfg(windows)]
        ["--update"] => windows::update(FEED, PUBLIC_KEY)?,
        // For tests. Whoever can use this to change the program folder is an administrator already.
        #[cfg(windows)]
        ["--update", "--feed", feed, "--key", key] => windows::update(feed, key)?,
        _ => return Err("usage: radlink-updater --update | --install-task | --remove-task | --new-key | --manifest <setup> <version> | --check-manifest <file>".into()),
    }
    Ok(())
}

#[cfg(windows)]
const FEED: &str = "https://github.com/fneesa/radlink/releases";
/// Empty until the owner has made a key; the updater then refuses everything.
const PUBLIC_KEY: &str = include_str!("../update-key.pub");
