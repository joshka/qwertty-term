//! What an app that Finder, the Dock or Spotlight starts lacks, compared to one started from a
//! shell: its current directory is `/`, and `LANG` isn't set.

/// Whether macOS started the app, and not a shell. Such an app is a child of launchd, also with
/// `open`. Port of `launchedFromDesktop` (`desktop.zig:17` at `44d45fd82`).
pub fn from_desktop() -> bool {
    cfg!(target_os = "macos") && std::os::unix::process::parent_id() == 1
}

/// The shell to start, from `SHELL` and from the user's account. Started from the desktop, `SHELL`
/// is the one from when the user logged in, so the account decides. Port of the choice in
/// `Config.finalize` (`Config.zig:4875-4950` at `44d45fd82`).
pub fn choose_shell(
    variable: Option<String>,
    account: Option<String>,
    from_desktop: bool,
) -> Option<String> {
    let variable = variable.filter(|shell| !shell.is_empty());
    if from_desktop {
        account.or(variable)
    } else {
        variable.or(account)
    }
}

/// Start shells in the home directory, and give them a `LANG`, unless the app has these from the
/// shell that started it. Without a UTF-8 locale, shells garble what isn't ASCII.
///
/// # Safety
///
/// This sets environment variables, so no other thread may be running yet.
#[cfg(target_os = "macos")]
pub unsafe fn prepare() {
    if from_desktop()
        && let Some(home) = qwertty_term_termio::exec::current_passwd().home
        && let Err(err) = std::env::set_current_dir(&home)
    {
        eprintln!("cannot start in {home}: {err}");
    }
    if std::env::var_os("LANG").is_none_or(|lang| lang.is_empty()) {
        // SAFETY: the caller makes sure that this is the only thread.
        unsafe { std::env::set_var("LANG", system_locale()) };
    }
}

/// The locale for the language and region in System Settings. Port of `ensureLocale`
/// (`locale.zig:12` at `44d45fd82`).
#[cfg(target_os = "macos")]
fn system_locale() -> String {
    let locale = objc2_foundation::NSLocale::currentLocale();
    let language = locale.languageCode().to_string();
    #[allow(deprecated)] // `regionCode` needs macOS 14.
    let region = locale.countryCode().map(|region| region.to_string());
    let installed = |name: &str| {
        std::path::Path::new("/usr/share/locale")
            .join(name)
            .is_dir()
    };
    locale_name(&language, region.as_deref(), installed)
}

/// Settings allows any language with any region, such as English in Germany, but there are locales
/// for only some of these. `en_US` stands in for the others.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn locale_name(language: &str, region: Option<&str>, installed: impl Fn(&str) -> bool) -> String {
    region
        .map(|region| format!("{language}_{region}.UTF-8"))
        .filter(|name| installed(name))
        .unwrap_or_else(|| "en_US.UTF-8".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_account_decides_the_shell_when_started_from_the_desktop() {
        let shell = |name: &str| Some(name.to_string());
        let choose = |variable, from_desktop| choose_shell(variable, shell("fish"), from_desktop);
        assert_eq!(choose(shell("zsh"), false), shell("zsh"));
        assert_eq!(choose(shell("zsh"), true), shell("fish"));
        assert_eq!(choose(None, false), shell("fish"));
        assert_eq!(choose(shell(""), false), shell("fish"));
        assert_eq!(choose_shell(shell("zsh"), None, true), shell("zsh"));
    }

    #[test]
    fn a_locale_that_is_not_installed_becomes_en_us() {
        let installed = |name: &str| name == "de_DE.UTF-8";
        assert_eq!(locale_name("de", Some("DE"), installed), "de_DE.UTF-8");
        assert_eq!(locale_name("en", Some("DE"), installed), "en_US.UTF-8");
        assert_eq!(locale_name("de", None, installed), "en_US.UTF-8");
    }
}
