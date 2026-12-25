# Shell Integration Code

This is the shell-specific shell-integration code that is
used for the shell-integration feature set that Ghostty
supports.

This README is meant as developer documentation and not as
user documentation. For user documentation, see the main
README or [ghostty.org](https://ghostty.org/docs)

## Implementation Details

### Bash

Automatic [Bash](https://www.gnu.org/software/bash/) shell integration works by
starting Bash in POSIX mode and using the `ENV` environment variable to load
our integration script (`bash/qwertty-term.bash`). This prevents Bash from loading
its normal startup files, which becomes our script's responsibility (along with
disabling POSIX mode).

Bash shell integration can also be sourced manually from `bash/qwertty-term.bash`.
This also works for older versions of Bash.

```bash
# Qwertty Term shell integration for Bash. This must be at the top of your bashrc!
if [ -n "${QWERTTY_TERM_RESOURCES_DIR}" ]; then
    builtin source "${QWERTTY_TERM_RESOURCES_DIR}/shell-integration/bash/qwertty-term.bash"
fi
```

> [!NOTE]
>
> The version of Bash distributed with macOS (`/bin/bash`) does not support
> automatic shell integration. You'll need to manually source the shell
> integration script (as shown above). You can also install a standard
> version of Bash from Homebrew or elsewhere and set it as your shell.

### Elvish

For [Elvish](https://elv.sh), `$QWERTTY_TERM_RESOURCES_DIR/src/shell-integration`
contains an `./elvish/lib/qwertty-term-integration.elv` file.

Elvish, on startup, searches for paths defined in `XDG_DATA_DIRS`
variable for `./elvish/lib/*.elv` files and imports them. They are thus
made available for use as modules by way of `use <filename>`.

Ghostty launches Elvish, passing the environment with `XDG_DATA_DIRS` prepended
with `$QWERTTY_TERM_RESOURCES_DIR/src/shell-integration`. It contains
`./elvish/lib/qwertty-term-integration.elv`. The user can then import it
by `use qwertty-term-integration` every time after shell startup or
autostart integration in `$XDG_CONFIG_HOME/elvish/rc.elv`,
which will run the integration routines.

If you decide to autostart `qwertty-term-integration` with `rc.elv`, you should
detect whether the terminal is Ghostty or not. To do this, add this to the end
of your `rc.elv` file:

```elvish
if (eq $E:TERM "xterm-ghostty") {
  try { use qwertty-term-integration } catch { }
}
```

### Fish

For [Fish](https://fishshell.com/), Ghostty prepends to the
`XDG_DATA_DIRS` directory. Fish automatically loads configuration
files in `<XDG_DATA_DIR>/fish/vendor_conf.d/*.fish` on startup,
allowing us to automatically integrate with the shell. For details
on the Fish startup process, see the
[Fish documentation](https://fishshell.com/docs/current/language.html).

### Nushell

For [Nushell](https://www.nushell.sh/), Ghostty prepends to the
`XDG_DATA_DIRS` directory, making the `qwertty_term` module available through
Nushell's vendor autoload mechanism. Ghostty then automatically imports
the module using the `-e "use qwertty_term *"` flag when starting Nushell.

Nushell provides many shell features itself, such as `title` and `cursor`,
so our integration focuses on Ghostty-specific features like `sudo`,
`ssh-env`, and `ssh-terminfo`.

The shell integration is automatically enabled when running Nushell in Ghostty,
but you can also load it manually if shell integration is disabled.

Nushell only sources files whose path is known when it parses the script, so the
`QWERTTY_TERM_RESOURCES_DIR` environment variable can't be used. Put the full path in your
`config.nu` instead:

```nushell
source /path/to/resources/shell-integration/nushell/vendor/autoload/qwertty-term.nu
use qwertty_term *
```

### Zsh

Automatic [Zsh](https://www.zsh.org/) integration works by temporarily setting
`ZDOTDIR` to our `zsh` directory. An existing `ZDOTDIR` environment variable
value will be retained and restored after our shell integration scripts are
run.

However, if `ZDOTDIR` is set in a system-wide file like `/etc/zshenv`, it will
override Ghostty's `ZDOTDIR` value, preventing the shell integration from being
loaded. In this case, the shell integration needs to be loaded manually.

To load the Zsh shell integration manually:

```zsh
if [[ -n $QWERTTY_TERM_RESOURCES_DIR ]]; then
  source "$QWERTTY_TERM_RESOURCES_DIR"/shell-integration/zsh/qwertty-term-integration
fi
```

Shell integration requires Zsh 5.1+.
