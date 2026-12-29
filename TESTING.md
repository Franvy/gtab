# Testing

`gtab` now uses layered testing:

- Unit tests in `src/core.rs` for workspace parsing, title normalization, launch routing, config sync, terminal detection, and validation logic.
- Unit tests in `src/rex.rs` for JSON parsing/serialization, Rex session layout parsing, AppleScript generation, `session.create` payload generation, and Rex `init.lua` shortcut sync.
- Unit tests in `src/app.rs` for TUI state transitions, dialog flows, search/filter behavior, and mouse/keyboard interactions.
- Black-box CLI tests in `tests/cli_blackbox.rs` that run the compiled `gtab` binary with isolated `GTAB_DIR`, `HOME`, and `XDG_CONFIG_HOME` (covering both Ghostty and fake-`rex` CLI flows).

## Automated

Run the full automated suite:

```bash
cargo test
```

The automated suite is expected to cover:

- CLI output and exit codes for `--help`, `--version`, `list`, `rename`, `remove`, `set`, `edit`, `init`, and missing-workspace errors
- Workspace name validation and filesystem behavior
- Workspace AppleScript parsing and generation
- Launch strategy selection for legacy, split-pane, reconstructable, and fallback workspaces
- TUI dialog and filter state transitions
- Ghostty shortcut config generation, `shortcut_mode` selection, and config-file sync behavior
- `gtab shell-init` snippet generation for zsh, bash, and fish

## Manual macOS / Ghostty Matrix

The following scenarios still require manual verification on macOS with Ghostty:

1. Save a workspace with manually renamed tabs and confirm the generated `.applescript` contains the expected `set_tab_title:...` values.
2. Reopen that workspace and confirm tab titles restore correctly.
3. Save and reopen a split-pane workspace.
4. Split a tab into three or more evenly sized panes, save it, and reopen it — every pane must come back at the same size (the generated script should contain `perform action "equalize_splits"`). Repeat with a deliberately uneven layout and confirm no `equalize_splits` line is written.
5. Launch from the TUI and confirm window frame sync works when Accessibility permissions are granted.
6. Run `gtab init` and `gtab set ghostty_shortcut ...` against a normal writable Ghostty config.
7. Repeat shortcut setup against a Nix/Home Manager or otherwise externally managed Ghostty config and confirm the manual-setup messaging is correct.
8. Shell-mode shortcut: install `eval "$(gtab shell-init zsh)"`, run `gtab init`, reload Ghostty, then in a Ghostty shell run `cat -v` and press `Cmd+G` — Ghostty must emit `^[[71;9u`. Press `Ctrl+C`, type half a command, press `Cmd+G`, and confirm the TUI opens, the prompt comes back with the half-typed command intact, and neither `gtab` nor the escape sequence is left on screen or in shell history.

## Manual macOS / Rex Matrix

1. Inside Rex, open `gtab`, switch to Directory space (`f`), and press `Enter` on a saved directory — confirm the current block is replaced with a fresh shell in that directory without error.
2. Save a Rex session containing multiple tabs (including custom-labeled and default-labeled windows) and split panes (`gtab save <name>`) — confirm `<name>.applescript` is written with expected directories, titles, and `equalize_splits` when panes are evenly sized.
3. Launch a workspace saved in Ghostty or Rex from Rex (`gtab <name>` or via TUI `Enter`) — confirm a new Rex session is created with the expected tabs, splits, and working directories, and Rex focuses it without any Ghostty Accessibility warning.
4. Run `gtab init` inside Rex (both `text` and `shell` mode) — confirm `~/.config/gtab/rex-shortcut.lua` and `~/.config/rex/init.lua` are updated, `rex config reload` succeeds, Ghostty config is untouched, and pressing `Cmd+G` opens `gtab`.

## Notes

- Automated tests intentionally avoid depending on a live Ghostty or Rex server instance.
- Regressions in Ghostty AppleScript, macOS Accessibility, or live Rex server behavior must be caught by the manual matrices above.
