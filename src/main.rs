use anyhow::{Context, Result, bail};
use clap::Parser;
use gtab::{
    app,
    cli::{Cli, Commands},
    core::{
        AppEnv, GhosttyShortcutApplyResult, GhosttyShortcutApplyStatus, ShellKind, ShortcutMode,
        TerminalBackend, format_settings, format_workspace_list, render_shell_init,
        resolve_shell_kind,
    },
};
use std::path::Path;

fn main() {
    if let Err(error) = run() {
        eprintln!("error: {error:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let cli = Cli::parse();
    if cli.version {
        println!("gtab {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }

    let shell_cd = cli.shell_cd;
    let mut env = AppEnv::load()?;

    match (cli.command, cli.workspace) {
        (None, None) => {
            let exit = app::run_tui(&mut env)?;
            handle_tui_exit(&env, exit, shell_cd)
        }
        (None, Some(name)) => {
            println!("Launching \"{name}\"...");
            env.launch_workspace(&name)
        }
        (Some(Commands::Tui), None) => {
            let exit = app::run_tui(&mut env)?;
            handle_tui_exit(&env, exit, shell_cd)
        }
        (Some(Commands::Init), None) => handle_init(&mut env),
        (Some(Commands::ShellInit { shell }), None) => {
            let shell = resolve_shell_kind(shell.as_deref())?;
            print!("{}", render_shell_init(shell));
            Ok(())
        }
        (Some(Commands::List), None) => {
            let workspaces = env.list_workspaces()?;
            println!("{}", format_workspace_list(&workspaces));
            Ok(())
        }
        (Some(Commands::Save { name }), None) => {
            let path = env.save_current_window(&name)?;
            println!("Saved workspace \"{name}\"");
            println!("  {}", path.display());
            Ok(())
        }
        (Some(Commands::Edit { name }), None) => env.open_in_editor(&name),
        (Some(Commands::Rename { old, new }), None) => {
            if old == new {
                println!("Workspace name unchanged.");
                return Ok(());
            }

            env.rename_workspace(&old, &new)?;
            println!("Renamed workspace \"{old}\" to \"{new}\"");
            Ok(())
        }
        (Some(Commands::Remove { name }), None) => {
            env.remove_workspace(&name)?;
            println!("Removed workspace \"{name}\"");
            Ok(())
        }
        (Some(Commands::Set { key, value }), None) => {
            handle_set(&mut env, key.as_deref(), value.as_deref())
        }
        _ => bail!("unexpected CLI arguments"),
    }
}

fn handle_tui_exit(env: &AppEnv, exit: app::TuiExit, shell_cd: bool) -> Result<()> {
    match exit {
        app::TuiExit::None => Ok(()),
        app::TuiExit::Cd(path) if shell_cd => {
            println!("{}", render_shell_cd_command(&path));
            Ok(())
        }
        app::TuiExit::Cd(path) => env
            .open_directory_in_focused_terminal(&path)
            .with_context(|| {
                "directory open failed. You can also run `gtab --shell-cd` through a shell wrapper fallback."
            }),
        app::TuiExit::ReplaceSplit(path) if shell_cd => {
            println!("{}", render_shell_cd_command(&path));
            Ok(())
        }
        app::TuiExit::ReplaceSplit(path) => env
            .replace_directory_in_focused_terminal(&path)
            .with_context(|| {
                "directory replace failed. This action swaps the current split with a fresh shell in the target directory."
            }),
    }
}

fn render_shell_cd_command(path: &Path) -> String {
    let path = path.to_string_lossy();
    format!("cd -- '{}'", shell_single_quote_escape(&path))
}

fn shell_single_quote_escape(value: &str) -> String {
    value.replace('\'', r#"'"'"'"#)
}

fn handle_set(env: &mut AppEnv, key: Option<&str>, value: Option<&str>) -> Result<()> {
    match (key, value) {
        (None, None) => {
            println!("{}", format_settings(env));
            Ok(())
        }
        (Some("close_tab"), Some("on" | "true")) => {
            env.set_close_tab(true)?;
            println!("Set close_tab = on");
            Ok(())
        }
        (Some("close_tab"), Some("off" | "false")) => {
            env.set_close_tab(false)?;
            println!("Set close_tab = off");
            Ok(())
        }
        (Some("close_tab"), Some(_)) => bail!("close_tab value must be 'on' or 'off'"),
        (Some("launch_mode"), Some(_)) => {
            bail!("launch_mode has been removed; gtab only uses the Ghostty-local shortcut now")
        }
        (Some("global_shortcut"), Some(_)) => {
            bail!("global_shortcut has been removed; gtab only uses the Ghostty-local shortcut now")
        }
        (Some("shortcut_mode"), Some(mode)) => {
            let result = env.set_shortcut_mode(mode)?;
            println!("Set shortcut_mode = {}", env.shortcut_mode().as_str());
            if env.ghostty_shortcut_display() == "off" {
                match env.terminal {
                    TerminalBackend::Ghostty => {
                        println!(
                            "Ghostty-local shortcut is currently off; run `gtab init` to enable it."
                        );
                    }
                    TerminalBackend::Rex => {
                        println!("Rex shortcut is currently off; run `gtab init` to enable it.");
                    }
                }
            } else {
                print_enabled_shortcut_result(env, &result);
            }
            Ok(())
        }
        (Some(key @ ("ghostty_shortcut" | "shortcut")), Some(shortcut)) => {
            let result = env.set_ghostty_shortcut(shortcut)?;
            println!("Set {key} = {}", env.ghostty_shortcut_display());
            if env.ghostty_shortcut_display() == "off" {
                print_disabled_shortcut_result(&result);
            } else {
                print_enabled_shortcut_result(env, &result);
            }
            Ok(())
        }
        (Some(_), _) => bail!("unknown setting"),
        _ => bail!("usage: gtab set <key> <value>"),
    }
}

fn handle_init(env: &mut AppEnv) -> Result<()> {
    let result = env.init_shortcuts()?;
    let terminal_name = result.sync.terminal.display_name();
    println!("Initialized {terminal_name}-local shortcut.");
    let (shortcut_key, config_key, include_key) = match result.sync.terminal {
        TerminalBackend::Ghostty => ("ghostty_shortcut", "ghostty_config", "ghostty_include"),
        TerminalBackend::Rex => ("shortcut", "rex_config", "rex_include"),
    };
    println!("  {shortcut_key} = {}", result.sync.shortcut);
    println!("  shortcut_mode = {}", result.sync.mode.as_str());
    println!("  {config_key} = {}", result.sync.config_path.display());
    println!("  {include_key} = {}", result.sync.include_path.display());

    if result.status == GhosttyShortcutApplyStatus::ManualConfigRequired {
        print_manual_config_change(&result, "Add this line to", "");
    } else {
        println!(
            "{}",
            match result.sync.terminal {
                TerminalBackend::Ghostty => {
                    "Reload Ghostty config or restart Ghostty, then press Cmd+G inside Ghostty."
                }
                TerminalBackend::Rex if result.reloaded => {
                    "Reloaded Rex config. Press Cmd+G inside Rex to open gtab."
                }
                TerminalBackend::Rex => "Run `rex config reload`, then press Cmd+G inside Rex.",
            }
        );
    }

    match result.sync.mode {
        ShortcutMode::Text => print_shell_init_hint(),
        ShortcutMode::Shell if !env.shell_integration_installed() => {
            print_missing_shell_integration_warning()
        }
        ShortcutMode::Shell => {}
    }

    Ok(())
}

fn print_shell_init_line() {
    match resolve_shell_kind(None).map(ShellKind::as_str) {
        Ok("fish") => println!("  gtab shell-init fish | source"),
        Ok(shell) => println!("  eval \"$(gtab shell-init {shell})\""),
        Err(_) => println!("  eval \"$(gtab shell-init zsh)\""),
    }
}

fn print_missing_shell_integration_warning() {
    println!();
    println!(
        "Warning: shortcut_mode is shell, but no `gtab shell-init` line was found in your shell rc."
    );
    println!("Cmd+G will do nothing until you add it back:");
    print_shell_init_line();
    println!("Or fall back to the typed shortcut with: gtab set shortcut_mode text");
}

fn print_shell_init_hint() {
    println!();
    println!("Cmd+G currently types `gtab` into the shell, so the command stays on screen.");
    println!("For a shortcut that leaves no text and no shell history, add this to your shell rc:");
    print_shell_init_line();
    println!("Then run `gtab init` again to switch shortcut_mode to shell.");
}

fn print_enabled_shortcut_result(env: &AppEnv, result: &GhosttyShortcutApplyResult) {
    let terminal_name = result.sync.terminal.display_name();
    println!(
        "Managed {terminal_name} keybind file: {}",
        result.sync.include_path.display()
    );
    match result.sync.mode {
        ShortcutMode::Text => {
            println!("This shortcut types `gtab` into the focused {terminal_name} shell.");
        }
        ShortcutMode::Shell => {
            println!(
                "This shortcut sends an invisible trigger to the focused {terminal_name} shell."
            );
            if !env.shell_integration_installed() {
                println!(
                    "No `gtab shell-init` line found in your shell rc; the shortcut stays inert until you add it."
                );
            }
        }
    }

    if result.status == GhosttyShortcutApplyStatus::ManualConfigRequired {
        print_manual_config_change(result, "Add this line to", "");
    } else {
        println!("{}", apply_reload_message(result, "apply the shortcut"));
    }
}

fn print_disabled_shortcut_result(result: &GhosttyShortcutApplyResult) {
    let terminal_name = result.sync.terminal.display_name();
    if result.status == GhosttyShortcutApplyStatus::ManualConfigRemovalRequired {
        println!(
            "Removed the local managed {terminal_name} shortcut file: {}",
            result.sync.include_path.display()
        );
        print_manual_config_change(result, "Remove this line from", " to disable Cmd+G");
    } else {
        println!("Removed managed {terminal_name} shortcut reference from:");
        println!("  {}", result.sync.config_path.display());
        println!("{terminal_name}-local shortcut is now disabled.");
        println!(
            "{}",
            match result.sync.terminal {
                TerminalBackend::Ghostty => {
                    "Reload Ghostty config or restart Ghostty to stop Cmd+G from typing `gtab`."
                        .to_string()
                }
                TerminalBackend::Rex => apply_reload_message(result, "disable the shortcut"),
            }
        );
    }
}

fn apply_reload_message(result: &GhosttyShortcutApplyResult, action: &str) -> String {
    match result.sync.terminal {
        TerminalBackend::Ghostty => {
            format!("Reload Ghostty config or restart Ghostty to {action}.")
        }
        TerminalBackend::Rex if result.reloaded => format!("Reloaded Rex config to {action}."),
        TerminalBackend::Rex => format!("Run `rex config reload` to {action}."),
    }
}

fn print_manual_config_change(
    result: &GhosttyShortcutApplyResult,
    instruction: &str,
    suffix: &str,
) {
    let terminal_name = result.sync.terminal.display_name();
    if let Some(reason) = &result.reason {
        println!("{reason}");
    }
    println!("{instruction} your {terminal_name} config source (for example Nix/Home Manager):");
    println!("  {}", result.include_config_line());
    let reload = match result.sync.terminal {
        TerminalBackend::Ghostty => "reload or restart Ghostty",
        TerminalBackend::Rex => "run `rex config reload`",
    };
    println!("Rebuild/apply your config, then {reload}{suffix}.");
}

#[cfg(test)]
mod tests {
    use super::render_shell_cd_command;
    use std::path::Path;

    #[test]
    fn render_shell_cd_command_wraps_path_for_shell_eval() {
        assert_eq!(
            render_shell_cd_command(Path::new("/tmp/demo")),
            "cd -- '/tmp/demo'"
        );
    }

    #[test]
    fn render_shell_cd_command_escapes_single_quotes() {
        assert_eq!(
            render_shell_cd_command(Path::new("/tmp/it'works")),
            "cd -- '/tmp/it'\"'\"'works'"
        );
    }
}
