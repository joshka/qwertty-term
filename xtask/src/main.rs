mod bundle;
mod gen_nerd_constraints;
mod gen_unicode;

use std::{env, error::Error};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const USAGE: &str = "\
usage: cargo xtask <command>

  install [--sign <identity>] [--profile <profile>] [--dir <directory>]
      build the macOS app and put it in /Applications, or in <directory>
  bundle [--sign <identity>] [--profile <profile>]
      only build the app, in the target directory
  package [--sign <identity>] [--profile <profile>]
      build the app for a release, signed with the release certificate, and zip it
  gen-unicode
  gen-nerd-constraints [path]";

fn main() -> Result<()> {
    let mut args = env::args().skip(1);
    match args.next().as_deref() {
        Some("install") => bundle::install(args),
        Some("bundle") => bundle::bundle(args),
        Some("package") => bundle::package(args),
        Some("gen-unicode") => gen_unicode::run(),
        Some("gen-nerd-constraints") => {
            let rest: Vec<String> = args.collect();
            gen_nerd_constraints::run(&rest)
        }
        _ => {
            eprintln!("{USAGE}");
            Ok(())
        }
    }
}
