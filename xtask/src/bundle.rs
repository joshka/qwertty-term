//! The macOS app bundle, `qwertty-term.app`. `install` is for the Mac it is built on, and `package`
//! makes the zip that people download. Neither is notarized, so after a download macOS only opens it
//! once the user has allowed it.

use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

use crate::Result;

const APP: &str = "qwertty-term.app";

/// The self-signed certificate that signs releases. It has to stay the same: Homebrew and macOS only
/// see a new version as the same app if the certificate matches, and otherwise ask the user again.
const RELEASE_IDENTITY: &str = "qwertty-term release signing";

struct Options {
    profile: String,
    /// The identity to sign with, as `codesign` takes it. `-` is an ad hoc signature.
    sign: String,
    /// Where to install the app.
    dir: PathBuf,
    /// Whether the app is for other Macs, and so must not contain paths of this one.
    package: bool,
}

impl Options {
    fn parse(mut args: impl Iterator<Item = String>, installs: bool) -> Result<Self> {
        let mut options = Options {
            profile: "dist".into(),
            sign: "-".into(),
            dir: "/Applications".into(),
            package: false,
        };
        while let Some(arg) = args.next() {
            let mut value = || args.next().ok_or(format!("{arg} needs a value"));
            match arg.as_str() {
                "--profile" => options.profile = value()?,
                "--sign" => options.sign = value()?,
                "--dir" if installs => options.dir = value()?.into(),
                _ => return Err(format!("unknown option {arg}").into()),
            }
        }
        Ok(options)
    }
}

/// Build the app in the target directory.
pub fn bundle(args: impl Iterator<Item = String>) -> Result<()> {
    let app = build(&Options::parse(args, false)?)?;
    println!("{}", app.display());
    Ok(())
}

/// Build the app and install it, in place of an older version.
pub fn install(args: impl Iterator<Item = String>) -> Result<()> {
    let options = Options::parse(args, true)?;
    let app = build(&options)?;
    let installed = options.dir.join(APP);
    replace(&app, &installed)?;
    // Otherwise Spotlight and Launch Services can find two apps.
    fs::remove_dir_all(&app)?;
    println!("Installed {}", installed.display());
    println!("If qwertty-term is running, quit and reopen it to use this version.");
    Ok(())
}

/// Build the app, sign it with the release certificate and zip it, for a GitHub release.
pub fn package(args: impl Iterator<Item = String>) -> Result<()> {
    let release = ["--sign".to_owned(), RELEASE_IDENTITY.to_owned()];
    let mut options = Options::parse(release.into_iter().chain(args), false)?;
    options.package = true;
    let app = build(&options)?;
    let version = Workspace::read()?.version;
    let arch = env::consts::ARCH;
    let zip = app.with_file_name(format!("qwertty-term-{version}-{arch}-apple-darwin.zip"));
    if zip.exists() {
        fs::remove_file(&zip)?;
    }
    // Without the options, the zip has a `._` file for each file with extended attributes.
    run(Command::new("ditto")
        .args(["-c", "-k", "--keepParent", "--norsrc", "--noextattr"])
        .args([&app, &zip]))?;
    run(Command::new("shasum").args(["-a", "256"]).arg(&zip))
}

/// Put `app` at `installed`. An older version is moved and not written over, because it can be
/// running, and macOS ends a program whose file changes.
fn replace(app: &Path, installed: &Path) -> Result<()> {
    let new = installed.with_file_name(format!(".{APP}.new"));
    let old = installed.with_file_name(format!(".{APP}.old"));
    for leftover in [&new, &old] {
        if leftover.exists() {
            fs::remove_dir_all(leftover)?;
        }
    }
    run(Command::new("ditto").arg(app).arg(&new))?;
    let failed = |err| format!("cannot write {}: {err}", installed.display());
    let had_old = installed.exists();
    if had_old {
        fs::rename(installed, &old).map_err(failed)?;
    }
    if let Err(err) = fs::rename(&new, installed) {
        if had_old {
            fs::rename(&old, installed)?;
        }
        return Err(failed(err).into());
    }
    if had_old {
        fs::remove_dir_all(&old)?;
    }
    Ok(())
}

fn build(options: &Options) -> Result<PathBuf> {
    if !cfg!(target_os = "macos") {
        return Err("the app bundle can only be built on macOS".into());
    }
    let workspace = Workspace::read()?;
    let mut build = cargo();
    build
        .args(["build", "--package", "qwertty-term", "--profile"])
        .arg(&options.profile)
        .current_dir(&workspace.root);
    let home = env::var("HOME")?;
    if options.package {
        // Panic messages have the paths of the source files.
        build
            .arg("--locked")
            .env("RUSTFLAGS", format!("--remap-path-prefix={home}=/home"))
            .env("QWERTTY_TERM_PACKAGE", "1");
    }
    run(&mut build)?;
    // Cargo's name for the directory of its `dev` profile.
    let profile = match options.profile.as_str() {
        "dev" => "debug",
        other => other,
    };

    let app = workspace.target.join(APP);
    if app.exists() {
        fs::remove_dir_all(&app)?;
    }
    let contents = app.join("Contents");
    let macos = contents.join("MacOS");
    let resources = contents.join("Resources");
    fs::create_dir_all(&macos)?;
    fs::create_dir_all(resources.join("qwertty-term"))?;

    let program = workspace.target.join(profile).join("qwertty-term");
    if options.package && contains(&fs::read(&program)?, home.as_bytes()) {
        return Err(format!("{} contains the path {home}", program.display()).into());
    }
    fs::copy(program, macos.join("qwertty-term"))?;
    fs::copy(
        workspace.root.join("assets/icon/qwertty-term.icns"),
        resources.join("qwertty-term.icns"),
    )?;
    // `shell_integration::resources_dir` looks for them here.
    let scripts = "crates/qwertty-term-termio/resources/shell-integration";
    run(Command::new("ditto")
        .arg(workspace.root.join(scripts))
        .arg(resources.join("qwertty-term/shell-integration")))?;
    fs::write(contents.join("Info.plist"), info_plist(&workspace.version))?;

    // Signing comes last, because the signature covers everything else.
    run(Command::new("codesign")
        .args(["--force", "--timestamp=none", "--sign", &options.sign])
        .arg(&app))?;
    run(Command::new("codesign")
        .args(["--verify", "--strict"])
        .arg(&app))?;
    Ok(app)
}

fn contains(bytes: &[u8], text: &[u8]) -> bool {
    bytes.windows(text.len()).any(|window| window == text)
}

struct Workspace {
    root: PathBuf,
    target: PathBuf,
    /// The version of the app.
    version: String,
}

impl Workspace {
    fn read() -> Result<Self> {
        let output = cargo()
            .args(["metadata", "--no-deps", "--format-version", "1"])
            .output()?;
        if !output.status.success() {
            return Err(String::from_utf8_lossy(&output.stderr).into());
        }
        let metadata: serde_json::Value = serde_json::from_slice(&output.stdout)?;
        let packages = metadata["packages"].as_array();
        let app = packages.and_then(|all| all.iter().find(|one| one["name"] == "qwertty-term"));
        let text = |value: &serde_json::Value| value.as_str().map(str::to_owned);
        (|| {
            Some(Workspace {
                root: text(&metadata["workspace_root"])?.into(),
                target: text(&metadata["target_directory"])?.into(),
                version: text(&app?["version"])?,
            })
        })()
        .ok_or_else(|| "cargo metadata doesn't describe qwertty-term".into())
    }
}

fn cargo() -> Command {
    Command::new(env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
}

fn run(command: &mut Command) -> Result<()> {
    let status = command.status()?;
    if !status.success() {
        let program = command.get_program().to_string_lossy();
        return Err(format!("{program} failed: {status}").into());
    }
    Ok(())
}

/// What macOS shows when a program in the terminal first asks for one of these, because it asks in
/// the name of the app. Without the text, macOS refuses most of them, or ends the program. They are
/// those of upstream (`macos/Ghostty.xcodeproj` at `44d45fd82`), and the ones for files.
const PERMISSIONS: [(&str, &str); 19] = [
    ("AppleEvents", "use AppleScript"),
    ("AudioCapture", "access your system's audio"),
    ("BluetoothAlways", "use Bluetooth"),
    ("Calendars", "access your Calendar"),
    ("Camera", "use the camera"),
    ("Contacts", "access your Contacts"),
    ("DesktopFolder", "access files in your Desktop folder"),
    ("DocumentsFolder", "access files in your Documents folder"),
    ("DownloadsFolder", "access files in your Downloads folder"),
    ("LocalNetwork", "access the local network"),
    ("Location", "access your location information"),
    ("Microphone", "use your microphone"),
    ("Motion", "access motion data"),
    ("NetworkVolumes", "access files on a network volume"),
    ("PhotoLibrary", "access your Photo Library"),
    ("Reminders", "access your reminders"),
    ("RemovableVolumes", "access files on a removable volume"),
    ("SpeechRecognition", "use speech recognition"),
    ("SystemAdministration", "use elevated privileges"),
];

fn info_plist(version: &str) -> String {
    let permissions: String = PERMISSIONS
        .iter()
        .map(|(name, wish)| {
            format!(
                "  <key>NS{name}UsageDescription</key>\n  \
                 <string>A program running within qwertty-term would like to {wish}.</string>\n"
            )
        })
        .collect();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN"
  "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>en</string>
  <key>CFBundleDisplayName</key>
  <string>qwertty-term</string>
  <key>CFBundleExecutable</key>
  <string>qwertty-term</string>
  <key>CFBundleIconFile</key>
  <string>qwertty-term</string>
  <key>CFBundleIdentifier</key>
  <string>net.joshka.qwertty-term</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>qwertty-term</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>{version}</string>
  <key>CFBundleVersion</key>
  <string>{version}</string>
  <key>LSApplicationCategoryType</key>
  <string>public.app-category.developer-tools</string>
  <key>LSMinimumSystemVersion</key>
  <string>13.0</string>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>NSPrincipalClass</key>
  <string>NSApplication</string>
  <key>NSSupportsAutomaticGraphicsSwitching</key>
  <true/>
{permissions}</dict>
</plist>
"#
    )
}
