mod support;

use support::TestContext;

fn sample_workspace_script(title: &str, working_dir: &str) -> String {
    format!(
        r#"tell application "Ghostty"
    activate

    set cfg1 to new surface configuration
    set initial working directory of cfg1 to "{working_dir}"
    set win to new window with configuration cfg1
    set term1 to focused terminal of selected tab of win
    perform action "set_tab_title:{title}" on term1
end tell
"#
    )
}

#[test]
fn version_prints_package_version() {
    let ctx = TestContext::new("version");

    let result = ctx.run(["--version"]);

    assert!(result.status.success(), "stderr: {}", result.stderr);
    assert_eq!(
        result.stdout.trim(),
        format!("gtab {}", env!("CARGO_PKG_VERSION"))
    );
    assert!(result.stderr.is_empty());
}

#[test]
fn help_renders_usage() {
    let ctx = TestContext::new("help");

    let result = ctx.run(["--help"]);

    assert!(result.status.success(), "stderr: {}", result.stderr);
    assert!(result.stdout.contains("Ghostty Tab Workspace Manager"));
    assert!(
        result
            .stdout
            .contains("Save the current Ghostty window as a workspace")
    );
    assert!(!result.stdout.contains("--shell-cd"));
}

#[test]
fn list_reports_empty_state() {
    let ctx = TestContext::new("list-empty");

    let result = ctx.run(["list"]);

    assert!(result.status.success(), "stderr: {}", result.stderr);
    assert_eq!(result.stdout, "No workspaces saved.\n");
}

#[test]
fn list_sorts_workspaces_case_insensitively() {
    let ctx = TestContext::new("list-sorted");
    ctx.write_workspace("Zulu", &sample_workspace_script("Zulu", "/tmp/zulu"));
    ctx.write_workspace("alpha", &sample_workspace_script("alpha", "/tmp/alpha"));
    ctx.write_workspace("beta", &sample_workspace_script("beta", "/tmp/beta"));

    let result = ctx.run(["list"]);

    assert!(result.status.success(), "stderr: {}", result.stderr);
    assert_eq!(
        result.stdout,
        "Workspaces:\n  - alpha\n  - beta\n  - Zulu\n"
    );
}

#[test]
fn rename_moves_workspace_file() {
    let ctx = TestContext::new("rename");
    ctx.write_workspace("alpha", &sample_workspace_script("alpha", "/tmp/alpha"));

    let result = ctx.run(["rename", "alpha", "beta"]);

    assert!(result.status.success(), "stderr: {}", result.stderr);
    assert!(
        result
            .stdout
            .contains("Renamed workspace \"alpha\" to \"beta\"")
    );
    assert!(!ctx.workspace_path("alpha").exists());
    assert!(ctx.workspace_path("beta").exists());
}

#[test]
fn rename_same_name_is_a_noop() {
    let ctx = TestContext::new("rename-same");
    ctx.write_workspace("alpha", &sample_workspace_script("alpha", "/tmp/alpha"));

    let result = ctx.run(["rename", "alpha", "alpha"]);

    assert!(result.status.success(), "stderr: {}", result.stderr);
    assert_eq!(result.stdout, "Workspace name unchanged.\n");
    assert!(ctx.workspace_path("alpha").exists());
}

#[test]
fn remove_deletes_workspace_file() {
    let ctx = TestContext::new("remove");
    ctx.write_workspace("alpha", &sample_workspace_script("alpha", "/tmp/alpha"));

    let result = ctx.run(["remove", "alpha"]);

    assert!(result.status.success(), "stderr: {}", result.stderr);
    assert!(result.stdout.contains("Removed workspace \"alpha\""));
    assert!(!ctx.workspace_path("alpha").exists());
}

#[test]
fn remove_reports_not_found() {
    let ctx = TestContext::new("remove-missing");

    let result = ctx.run(["remove", "missing"]);

    assert!(!result.status.success());
    assert!(result.stderr.contains("workspace 'missing' not found"));
}

#[test]
fn set_close_tab_persists_and_is_reported() {
    let ctx = TestContext::new("set-close-tab");

    let set_result = ctx.run(["set", "close_tab", "on"]);
    assert!(set_result.status.success(), "stderr: {}", set_result.stderr);
    assert_eq!(set_result.stdout, "Set close_tab = on\n");

    let show_result = ctx.run(["set"]);
    assert!(
        show_result.status.success(),
        "stderr: {}",
        show_result.stderr
    );
    assert!(show_result.stdout.contains("close_tab = on"));
    assert!(
        ctx.read_to_string(ctx.config_path())
            .contains("close_tab=true")
    );
}

#[test]
fn set_close_tab_rejects_invalid_values() {
    let ctx = TestContext::new("set-close-tab-invalid");

    let result = ctx.run(["set", "close_tab", "maybe"]);

    assert!(!result.status.success());
    assert!(
        result
            .stderr
            .contains("close_tab value must be 'on' or 'off'")
    );
}

#[test]
fn set_unknown_setting_fails() {
    let ctx = TestContext::new("set-unknown");

    let result = ctx.run(["set", "mystery", "value"]);

    assert!(!result.status.success());
    assert!(result.stderr.contains("unknown setting"));
}

#[test]
fn edit_uses_editor_command_with_isolated_workspace_file() {
    let ctx = TestContext::new("edit");
    ctx.write_workspace("alpha", &sample_workspace_script("alpha", "/tmp/alpha"));

    let mut command = ctx.command();
    command.args(["edit", "alpha"]);
    command.env("EDITOR", "/usr/bin/true");
    let result = ctx.capture(&mut command);

    assert!(result.status.success(), "stderr: {}", result.stderr);
}

#[test]
fn init_writes_managed_shortcut_files() {
    let ctx = TestContext::new("init");

    let result = ctx.run(["init"]);

    assert!(result.status.success(), "stderr: {}", result.stderr);
    assert!(
        result
            .stdout
            .contains("Initialized Ghostty-local shortcut.")
    );
    assert!(ctx.config_path().exists());
    assert!(
        ctx.workspace_path("ghostty-shortcut")
            .with_extension("conf")
            .exists()
    );
    assert!(ctx.ghostty_config_path().exists());
}

#[test]
fn init_defaults_to_text_mode_and_points_at_shell_integration() {
    let ctx = TestContext::new("init-text-mode");

    let result = ctx.run(["init"]);

    assert!(result.status.success(), "stderr: {}", result.stderr);
    assert!(result.stdout.contains("shortcut_mode = text"));
    assert!(result.stdout.contains("gtab shell-init"));
    assert!(
        ctx.read_to_string(ctx.shortcut_include_path())
            .contains("keybind = cmd+g=text:gtab\\x0d")
    );
}

#[test]
fn init_switches_to_shell_mode_when_the_shell_integration_is_installed() {
    let ctx = TestContext::new("init-shell-mode");
    std::fs::write(
        ctx.home_path().join(".zshrc"),
        "eval \"$(gtab shell-init zsh)\"\n",
    )
    .unwrap();

    let result = ctx.run(["init"]);

    assert!(result.status.success(), "stderr: {}", result.stderr);
    assert!(result.stdout.contains("shortcut_mode = shell"));
    assert!(!result.stdout.contains("Cmd+G currently types `gtab`"));

    let include = ctx.read_to_string(ctx.shortcut_include_path());
    assert!(include.contains("keybind = cmd+g=text:\\x1b[71;9u"));
    assert!(!include.contains("text:gtab"));
    assert!(
        ctx.read_to_string(ctx.config_path())
            .contains("shortcut_mode=shell")
    );
}

#[test]
fn set_shortcut_mode_rewrites_the_managed_keybind() {
    let ctx = TestContext::new("set-shortcut-mode");
    assert!(ctx.run(["init"]).status.success());

    let result = ctx.run(["set", "shortcut_mode", "shell"]);

    assert!(result.status.success(), "stderr: {}", result.stderr);
    assert!(result.stdout.contains("Set shortcut_mode = shell"));
    assert!(result.stdout.contains("invisible trigger"));
    assert!(result.stdout.contains("No `gtab shell-init` line found"));
    assert!(
        ctx.read_to_string(ctx.shortcut_include_path())
            .contains("keybind = cmd+g=text:\\x1b[71;9u")
    );

    let back = ctx.run(["set", "shortcut_mode", "text"]);
    assert!(back.status.success(), "stderr: {}", back.stderr);
    assert!(
        ctx.read_to_string(ctx.shortcut_include_path())
            .contains("keybind = cmd+g=text:gtab\\x0d")
    );

    let settings = ctx.run(["set"]);
    assert!(settings.stdout.contains("shortcut_mode = text"));
}

#[test]
fn init_warns_when_shell_mode_has_no_shell_integration() {
    let ctx = TestContext::new("init-shell-mode-missing-integration");
    std::fs::write(
        ctx.home_path().join(".zshrc"),
        "eval \"$(gtab shell-init zsh)\"\n",
    )
    .unwrap();
    assert!(ctx.run(["init"]).stdout.contains("shortcut_mode = shell"));

    // The user later drops the integration line but keeps shell mode.
    std::fs::remove_file(ctx.home_path().join(".zshrc")).unwrap();
    let result = ctx.run(["init"]);

    assert!(result.status.success(), "stderr: {}", result.stderr);
    assert!(result.stdout.contains("shortcut_mode = shell"));
    assert!(
        result
            .stdout
            .contains("no `gtab shell-init` line was found in your shell rc")
    );
    assert!(result.stdout.contains("Cmd+G will do nothing"));
    assert!(result.stdout.contains("gtab set shortcut_mode text"));

    let settings = ctx.run(["set"]);
    assert!(
        settings
            .stdout
            .contains("WARNING: no `gtab shell-init` line")
    );
}

#[test]
fn settings_confirm_a_working_shell_integration() {
    let ctx = TestContext::new("settings-shell-integration-ok");
    std::fs::write(
        ctx.home_path().join(".zshrc"),
        "eval \"$(gtab shell-init zsh)\"\n",
    )
    .unwrap();
    assert!(ctx.run(["init"]).status.success());

    let settings = ctx.run(["set"]);

    assert!(settings.stdout.contains("shortcut_mode = shell"));
    assert!(settings.stdout.contains("widget in your shell rc"));
    assert!(!settings.stdout.contains("WARNING"));
}

#[test]
fn set_shortcut_mode_rejects_invalid_values() {
    let ctx = TestContext::new("set-shortcut-mode-invalid");

    let result = ctx.run(["set", "shortcut_mode", "global"]);

    assert!(!result.status.success());
    assert!(
        result
            .stderr
            .contains("shortcut_mode value must be \'shell\' or \'text\'")
    );
}

#[test]
fn shell_init_prints_a_bindable_widget_for_each_supported_shell() {
    let ctx = TestContext::new("shell-init");

    let zsh = ctx.run(["shell-init", "zsh"]);
    assert!(zsh.status.success(), "stderr: {}", zsh.stderr);
    assert!(zsh.stdout.contains("zle -N _gtab_launch_widget"));
    assert!(
        zsh.stdout
            .contains("bindkey \'\\e[71;9u\' _gtab_launch_widget")
    );
    assert!(!zsh.stdout.contains("alias"));

    let bash = ctx.run(["shell-init", "bash"]);
    assert!(bash.status.success(), "stderr: {}", bash.stderr);
    assert!(
        bash.stdout
            .contains(r#"-x '"\C-x\C-g": _gtab_launch_widget'"#)
    );
    assert!(bash.stdout.contains(r#"'"\e[71;9u": "\C-x\C-g"'"#));

    let fish = ctx.run(["shell-init", "fish"]);
    assert!(fish.status.success(), "stderr: {}", fish.stderr);
    assert!(fish.stdout.contains("commandline -f repaint"));
}

#[test]
fn shell_init_falls_back_to_the_shell_environment_variable() {
    let ctx = TestContext::new("shell-init-env");

    let mut command = ctx.command();
    command.arg("shell-init");
    command.env("SHELL", "/opt/homebrew/bin/fish");
    let result = ctx.capture(&mut command);

    assert!(result.status.success(), "stderr: {}", result.stderr);
    assert!(result.stdout.contains("gtab shell integration (fish)"));
}

#[test]
fn shell_init_rejects_unsupported_shells() {
    let ctx = TestContext::new("shell-init-unsupported");

    let result = ctx.run(["shell-init", "tcsh"]);

    assert!(!result.status.success());
    assert!(result.stderr.contains("unsupported shell \'tcsh\'"));
}

#[test]
fn shell_init_reports_a_missing_shell_environment() {
    let ctx = TestContext::new("shell-init-missing-env");

    let result = ctx.run(["shell-init"]);

    assert!(!result.status.success());
    assert!(result.stderr.contains("could not detect the current shell"));
}

#[test]
fn direct_launch_of_missing_workspace_reports_error() {
    let ctx = TestContext::new("launch-missing");

    let result = ctx.run(["missing"]);

    assert!(!result.status.success());
    assert!(result.stdout.contains("Launching \"missing\"..."));
    assert!(result.stderr.contains("workspace 'missing' not found"));
}

#[test]
fn shell_cd_flag_keeps_non_tui_list_output_unchanged() {
    let ctx = TestContext::new("shell-cd-list");
    ctx.write_workspace("alpha", &sample_workspace_script("alpha", "/tmp/alpha"));

    let result = ctx.run(["--shell-cd", "list"]);

    assert!(result.status.success(), "stderr: {}", result.stderr);
    assert_eq!(result.stdout, "Workspaces:\n  - alpha\n");
}

#[test]
fn shell_cd_flag_keeps_non_tui_error_path_unchanged() {
    let ctx = TestContext::new("shell-cd-launch-missing");

    let result = ctx.run(["--shell-cd", "missing"]);

    assert!(!result.status.success());
    assert!(result.stdout.contains("Launching \"missing\"..."));
    assert!(result.stderr.contains("workspace 'missing' not found"));
}

#[cfg(unix)]
fn write_fake_rex_cli(ctx: &TestContext, script_body: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let bin_path = ctx.root_path().join("fake-rex");
    std::fs::write(&bin_path, format!("#!/bin/sh\n{script_body}\n")).unwrap();
    std::fs::set_permissions(&bin_path, std::fs::Permissions::from_mode(0o755)).unwrap();
    bin_path
}

#[cfg(unix)]
#[test]
fn rex_init_writes_lua_shortcut_and_does_not_touch_ghostty_config() {
    let ctx = TestContext::new("rex-init");
    std::fs::write(
        ctx.home_path().join(".zshrc"),
        "eval \"$(gtab shell-init zsh)\"\n",
    )
    .unwrap();
    let log_path = ctx.root_path().join("rex.log");
    let fake_rex = write_fake_rex_cli(
        &ctx,
        &format!("printf '%s\\n' \"$*\" >> \"{}\"", log_path.display()),
    );

    let mut command = ctx.command();
    command.arg("init");
    command.env("TERM_PROGRAM", "rex");
    command.env("GTAB_REX_BIN", &fake_rex);
    let result = ctx.capture(&mut command);

    assert!(result.status.success(), "stderr: {}", result.stderr);
    assert!(result.stdout.contains("Initialized Rex-local shortcut."));
    assert!(result.stdout.contains("shortcut_mode = shell"));
    assert!(result.stdout.contains("Reloaded Rex config."));
    assert!(!ctx.ghostty_config_path().exists());
    assert!(!ctx.shortcut_include_path().exists());
    assert!(ctx.rex_shortcut_include_path().exists());
    assert!(ctx.rex_config_path().exists());

    let lua_include = ctx.read_to_string(ctx.rex_shortcut_include_path());
    assert!(
        lua_include.contains(
            r#"rex.bind("cmd+g", "com.superlogical.terminal.write", { data = "\027[71;9u" })"#
        ),
        "{lua_include}"
    );
    let init_lua = ctx.read_to_string(ctx.rex_config_path());
    assert!(init_lua.contains("dofile("), "{init_lua}");
    assert_eq!(ctx.read_to_string(&log_path).trim(), "config reload");
}

#[cfg(unix)]
#[test]
fn rex_set_shortcut_alias_updates_and_disables_rex_config() {
    let ctx = TestContext::new("rex-set-shortcut");
    let fake_rex = write_fake_rex_cli(&ctx, "exit 0");

    let mut set_cmd = ctx.command();
    set_cmd.args(["set", "shortcut", "cmd+shift+g"]);
    set_cmd.env("TERM_PROGRAM", "rex");
    set_cmd.env("GTAB_REX_BIN", &fake_rex);
    let set_result = ctx.capture(&mut set_cmd);
    assert!(set_result.status.success(), "stderr: {}", set_result.stderr);
    assert!(set_result.stdout.contains("Set shortcut = cmd+shift+g"));
    assert!(
        ctx.read_to_string(ctx.rex_shortcut_include_path())
            .contains(r#"rex.bind("cmd+shift+g""#)
    );

    let mut show_cmd = ctx.command();
    show_cmd.arg("set");
    show_cmd.env("TERM_PROGRAM", "rex");
    let show_result = ctx.capture(&mut show_cmd);
    assert!(show_result.status.success());
    assert!(show_result.stdout.contains("terminal = rex"));
    assert!(show_result.stdout.contains("shortcut = cmd+shift+g"));

    let mut off_cmd = ctx.command();
    off_cmd.args(["set", "shortcut", "off"]);
    off_cmd.env("TERM_PROGRAM", "rex");
    off_cmd.env("GTAB_REX_BIN", &fake_rex);
    let off_result = ctx.capture(&mut off_cmd);
    assert!(off_result.status.success(), "stderr: {}", off_result.stderr);
    assert!(!ctx.rex_shortcut_include_path().exists());
    assert!(
        !ctx.read_to_string(ctx.rex_config_path())
            .contains("dofile(")
    );
}

#[cfg(unix)]
#[test]
fn rex_save_captures_session_as_interchangeable_applescript() {
    let ctx = TestContext::new("rex-save");
    let fake_rex = write_fake_rex_cli(
        &ctx,
        r#"case "$*" in
  "session inspect --json")
    cat <<'JSON'
{
  "active_window_id": "window:1",
  "windows": [
    {
      "window_id": "window:01a24006-ef45-7ec9-8ea4-69d816f5f1ac",
      "label": "dev",
      "focused_block_id": "block:1",
      "layers": [{
        "kind": "tiled",
        "layout": {
          "rect": [0, 0, 1, 1],
          "split": {
            "direction": "horizontal",
            "ratio": 0.333333,
            "before": {"rect": [0, 0, 0.333333, 1], "block_id": "block:1"},
            "after": {
              "rect": [0.333333, 0, 0.666667, 1],
              "split": {
                "direction": "horizontal",
                "ratio": 0.5,
                "before": {"rect": [0.333333, 0, 0.333333, 1], "block_id": "block:2"},
                "after": {"rect": [0.666666, 0, 0.333334, 1], "block_id": "block:3"}
              }
            }
          }
        }
      }]
    },
    {
      "window_id": "window:01a24006-ef45-7ec9-8ea4-69d889abcdef",
      "label": "Window 89abcdef",
      "focused_block_id": "block:4",
      "layers": [{
        "kind": "tiled",
        "layout": {"rect": [0, 0, 1, 1], "block_id": "block:4"}
      }]
    }
  ]
}
JSON
    ;;
  "block call -b block:1 process") echo '{"foreground":{"cwd":"/tmp/a"}}' ;;
  "block call -b block:2 process") echo '{"ancestors":[{"cwd":"/tmp/b"}]}' ;;
  "block call -b block:3 process") echo '{"foreground":{}}' ;;
  "block call -b block:3 pwd") echo '{"pwd":"file://mac.local/tmp/c%20dir"}' ;;
  "block call -b block:4 process") echo '{"foreground":{"cwd":"/tmp/d"}}' ;;
  *) echo "unexpected args: $*" >&2; exit 1 ;;
esac"#,
    );

    let mut save_cmd = ctx.command();
    save_cmd.args(["save", "rexwork"]);
    save_cmd.env("TERM_PROGRAM", "rex");
    save_cmd.env("GTAB_REX_BIN", &fake_rex);
    let result = ctx.capture(&mut save_cmd);

    assert!(result.status.success(), "stderr: {}", result.stderr);
    assert!(result.stdout.contains("Saved workspace \"rexwork\""));

    let script = ctx.read_to_string(ctx.workspace_path("rexwork"));
    assert!(script.contains("tell application \"Ghostty\""), "{script}");
    assert!(script.contains("set initial working directory of cfg1 to \"/tmp/a\""));
    assert!(script.contains("set initial working directory of cfg2 to \"/tmp/b\""));
    assert!(script.contains("set initial working directory of cfg3 to \"/tmp/c dir\""));
    assert!(script.contains("set initial working directory of cfg4 to \"/tmp/d\""));
    assert!(script.contains("perform action \"set_tab_title:dev\" on p1"));
    assert!(script.contains("perform action \"equalize_splits\" on p1"));
    assert!(!script.contains("Window 89abcdef"), "{script}");
}

#[cfg(unix)]
#[test]
fn rex_launch_creates_session_from_applescript_and_selects_macos_client() {
    let ctx = TestContext::new("rex-launch");
    ctx.write_workspace(
        "demo",
        r#"tell application "Ghostty"
    activate

    set cfg1 to new surface configuration
    set initial working directory of cfg1 to "/tmp/a"
    set win to new window with configuration cfg1
    set p1 to focused terminal of selected tab of win
    perform action "set_tab_title:dev" on p1

    set cfg2 to new surface configuration
    set initial working directory of cfg2 to "/tmp/b"
    set p2 to split p1 direction right with configuration cfg2

    set cfg3 to new surface configuration
    set initial working directory of cfg3 to "/tmp/c"
    set p3 to split p2 direction right with configuration cfg3
    perform action "equalize_splits" on p1
end tell
"#,
    );

    let payload_path = ctx.root_path().join("session-create.json");
    let log_path = ctx.root_path().join("rex-launch.log");
    let fake_rex = write_fake_rex_cli(
        &ctx,
        &format!(
            r#"printf '%s\n' "$*" >> "{log}"
case "$*" in
  "api call session.create -")
    cat > "{payload}"
    echo '{{"session_id":"session:new-1","initial_windows":[{{"window_id":"window:w1","block_ids":["block:b1"],"revision":1}}]}}'
    ;;
  "client ls --json")
    echo '{{"clients":[{{"client_id":"client:mac-1","connection_state":"connected","info":{{"kind":"app","platform":"macos"}}}}]}}'
    ;;
  "-C client:mac-1 do session.select session_id=session:new-1 window_id=window:w1")
    echo '{{}}'
    ;;
  *)
    echo "unexpected args: $*" >&2
    exit 1
    ;;
esac"#,
            log = log_path.display(),
            payload = payload_path.display(),
        ),
    );

    let mut launch_cmd = ctx.command();
    launch_cmd.arg("demo");
    launch_cmd.env("TERM_PROGRAM", "rex");
    launch_cmd.env("GTAB_REX_BIN", &fake_rex);
    let result = ctx.capture(&mut launch_cmd);

    assert!(result.status.success(), "stderr: {}", result.stderr);
    assert!(result.stdout.contains("Launching \"demo\"..."));

    let payload = ctx.read_to_string(&payload_path);
    assert!(payload.contains(r#""label":"demo""#), "{payload}");
    assert!(payload.contains(r#""window_label":"dev""#), "{payload}");
    assert!(payload.contains(r#""ratio":0.333333"#), "{payload}");
    assert!(payload.contains(r#""cwd":"/tmp/a""#), "{payload}");
    assert!(payload.contains(r#""cwd":"/tmp/b""#), "{payload}");
    assert!(payload.contains(r#""cwd":"/tmp/c""#), "{payload}");

    let log = ctx.read_to_string(&log_path);
    assert!(
        log.contains(
            "-C client:mac-1 do session.select session_id=session:new-1 window_id=window:w1"
        ),
        "{log}"
    );
}
