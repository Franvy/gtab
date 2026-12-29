use crate::core::{
    ShortcutMode, apple_escape, is_shortcut_disabled, looks_like_shell_default_title,
    normalize_captured_tab_title, render_ghostty_direct_cd_command, run_osascript,
};
use anyhow::{Context, Result, anyhow, bail};
#[cfg(unix)]
use std::os::unix::process::ExitStatusExt;
use std::{
    collections::HashMap,
    env,
    fmt::Write as _,
    io::Write as _,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
};

pub(crate) const REX_SHORTCUT_INCLUDE_NAME: &str = "rex-shortcut.lua";
pub(crate) const REX_MANAGED_INCLUDE_COMMENT: &str = "-- gtab managed include";
pub(crate) const REX_EXTERNAL_CONFIG_REASON: &str = "Rex config appears to be managed externally (for example by Nix/Home Manager) and was not modified.";
const SHELL_TRIGGER_REX_LUA_ESCAPE: &str = "\\027[71;9u";
const EQUALIZE_TOLERANCE: f64 = 0.03;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SplitAxis {
    Right,
    Down,
}

impl SplitAxis {
    fn ghostty_dir(self) -> &'static str {
        match self {
            Self::Right => "right",
            Self::Down => "down",
        }
    }

    fn rex_dir(self) -> &'static str {
        match self {
            Self::Right => "horizontal",
            Self::Down => "vertical",
        }
    }

    fn rect_indices(self) -> (usize, usize) {
        match self {
            Self::Right => (0, 2),
            Self::Down => (1, 3),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PaneTree<T> {
    Leaf(T),
    Split {
        axis: SplitAxis,
        before: Box<PaneTree<T>>,
        after: Box<PaneTree<T>>,
    },
}

impl<T> PaneTree<T> {
    fn anchor(&self) -> &T {
        match self {
            Self::Leaf(leaf) => leaf,
            Self::Split { before, .. } => before.anchor(),
        }
    }

    fn weight(&self, axis: SplitAxis) -> usize {
        match self {
            Self::Split {
                axis: node_axis,
                before,
                after,
            } if *node_axis == axis => before.weight(axis) + after.weight(axis),
            _ => 1,
        }
    }

    fn equalized_ratio(axis: SplitAxis, before: &Self, after: &Self) -> f64 {
        let wb = before.weight(axis) as f64;
        wb / (wb + after.weight(axis) as f64)
    }

    fn map_leaves<U>(&self, f: &impl Fn(&T) -> U) -> PaneTree<U> {
        match self {
            Self::Leaf(leaf) => PaneTree::Leaf(f(leaf)),
            Self::Split {
                axis,
                before,
                after,
            } => PaneTree::Split {
                axis: *axis,
                before: Box::new(before.map_leaves(f)),
                after: Box::new(after.map_leaves(f)),
            },
        }
    }

    fn collect_leaves<'a>(&'a self, out: &mut Vec<&'a T>) {
        match self {
            Self::Leaf(leaf) => out.push(leaf),
            Self::Split { before, after, .. } => {
                before.collect_leaves(out);
                after.collect_leaves(out);
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RexLaunchLeaf {
    pub working_dir: String,
    pub command: Option<String>,
    pub initial_input: Option<String>,
}

pub(crate) type RexLaunchPane = PaneTree<RexLaunchLeaf>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RexLaunchTab {
    pub explicit_title: Option<String>,
    pub equalized: bool,
    pub root: RexLaunchPane,
}

#[derive(Clone, Debug, PartialEq)]
struct LeafRect {
    text: String, // block_id before cwd lookup, working_dir after
    rect: [f64; 4],
}

#[derive(Clone, Debug, PartialEq)]
struct RexWindow {
    id: String,
    title: String,
    root: PaneTree<LeafRect>,
}

#[derive(Clone, Debug, PartialEq)]
enum JsonValue {
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    Array(Vec<JsonValue>),
    Object(Vec<(String, JsonValue)>),
}

impl JsonValue {
    fn parse(input: &str) -> Result<Self> {
        let mut parser = JsonParser {
            input,
            bytes: input.as_bytes(),
            pos: 0,
        };
        let value = parser.value()?;
        parser.ws();
        if parser.pos < parser.bytes.len() {
            bail!("unexpected trailing characters in JSON");
        }
        Ok(value)
    }

    fn get(&self, key: &str) -> Option<&Self> {
        match self {
            Self::Object(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    fn get_str(&self, key: &str) -> Option<&str> {
        self.get(key).and_then(Self::as_str)
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s.as_str()),
            _ => None,
        }
    }

    fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Number(n) => Some(*n),
            _ => None,
        }
    }

    fn as_array(&self) -> Option<&[Self]> {
        match self {
            Self::Array(items) => Some(items.as_slice()),
            _ => None,
        }
    }
}

struct JsonParser<'a> {
    input: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn ws(&mut self) {
        while matches!(self.bytes.get(self.pos), Some(b' ' | b'\t' | b'\r' | b'\n')) {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn consume(&mut self, expected: u8) -> Result<()> {
        self.ws();
        if self.peek() == Some(expected) {
            self.pos += 1;
            Ok(())
        } else {
            bail!("expected '{}' in JSON", expected as char)
        }
    }

    fn value(&mut self) -> Result<JsonValue> {
        self.ws();
        match self.peek() {
            Some(b'{') => self.object(),
            Some(b'[') => self.array(),
            Some(b'"') => self.string().map(JsonValue::String),
            Some(b't') => self.literal("true", JsonValue::Bool(true)),
            Some(b'f') => self.literal("false", JsonValue::Bool(false)),
            Some(b'n') => self.literal("null", JsonValue::Null),
            Some(b'-' | b'0'..=b'9') => self.number(),
            Some(other) => bail!("unexpected byte 0x{other:02x} in JSON"),
            None => bail!("unexpected end of JSON input"),
        }
    }

    fn literal(&mut self, lit: &str, value: JsonValue) -> Result<JsonValue> {
        if self.input[self.pos..].starts_with(lit) {
            self.pos += lit.len();
            Ok(value)
        } else {
            bail!("expected '{lit}' in JSON")
        }
    }

    fn object(&mut self) -> Result<JsonValue> {
        self.pos += 1;
        self.ws();
        let mut entries = Vec::new();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JsonValue::Object(entries));
        }
        loop {
            let key = self.string()?;
            self.consume(b':')?;
            entries.push((key, self.value()?));
            self.ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JsonValue::Object(entries));
                }
                _ => bail!("expected ',' or '}}' in JSON object"),
            }
        }
    }

    fn array(&mut self) -> Result<JsonValue> {
        self.pos += 1;
        self.ws();
        let mut items = Vec::new();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JsonValue::Array(items));
        }
        loop {
            items.push(self.value()?);
            self.ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JsonValue::Array(items));
                }
                _ => bail!("expected ',' or ']' in JSON array"),
            }
        }
    }

    fn string(&mut self) -> Result<String> {
        self.consume(b'"')?;
        let mut out = String::new();
        while let Some(byte) = self.peek() {
            if byte == b'"' {
                self.pos += 1;
                return Ok(out);
            }
            if byte == b'\\' {
                self.pos += 1;
                let esc = self
                    .peek()
                    .ok_or_else(|| anyhow!("unterminated escape in JSON string"))?;
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\u{0008}'),
                    b'f' => out.push('\u{000C}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => out.push(self.unicode_escape()?),
                    other => bail!("invalid escape '\\{}' in JSON string", other as char),
                }
                continue;
            }
            let ch = self.input[self.pos..]
                .chars()
                .next()
                .ok_or_else(|| anyhow!("unexpected end of UTF-8 in JSON string"))?;
            out.push(ch);
            self.pos += ch.len_utf8();
        }
        bail!("unterminated JSON string")
    }

    fn unicode_escape(&mut self) -> Result<char> {
        let code = self.hex4()?;
        let scalar = if (0xD800..=0xDBFF).contains(&code) {
            if !self.input[self.pos..].starts_with("\\u") {
                bail!("unpaired high surrogate in JSON string");
            }
            self.pos += 2;
            let low = self.hex4()?;
            if !(0xDC00..=0xDFFF).contains(&low) {
                bail!("invalid low surrogate in JSON string");
            }
            0x10000 + (((code as u32 - 0xD800) << 10) | (low as u32 - 0xDC00))
        } else {
            code as u32
        };
        char::from_u32(scalar).ok_or_else(|| anyhow!("invalid unicode scalar in JSON string"))
    }

    fn hex4(&mut self) -> Result<u16> {
        let hex = self
            .input
            .get(self.pos..self.pos + 4)
            .ok_or_else(|| anyhow!("truncated \\u escape in JSON string"))?;
        self.pos += 4;
        u16::from_str_radix(hex, 16).with_context(|| format!("invalid hex escape '\\u{hex}'"))
    }

    fn number(&mut self) -> Result<JsonValue> {
        let start = self.pos;
        while matches!(
            self.peek(),
            Some(b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9')
        ) {
            self.pos += 1;
        }
        let slice = &self.input[start..self.pos];
        slice
            .parse::<f64>()
            .map(JsonValue::Number)
            .with_context(|| format!("invalid JSON number '{slice}'"))
    }
}

fn push_json_str(out: &mut String, value: &str) {
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000C}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

pub(crate) fn resolve_rex_binary() -> PathBuf {
    if let Some(explicit) = env::var_os("GTAB_REX_BIN").filter(|v| !v.is_empty()) {
        return PathBuf::from(explicit);
    }
    if let Some(bin_dir) = env::var_os("REX_BIN_DIR").filter(|v| !v.is_empty()) {
        let candidate = PathBuf::from(bin_dir).join("rex");
        if candidate.is_file() {
            return candidate;
        }
    }
    if let Some(path_var) = env::var_os("PATH")
        && let Some(found) = env::split_paths(&path_var)
            .map(|dir| dir.join("rex"))
            .find(|candidate| candidate.is_file())
    {
        return found;
    }
    if let Some(home) = env::var_os("HOME").map(PathBuf::from) {
        let fallback = home.join(
            "Library/Application Support/com.superlogical.rex/RexServer/Versions/Current/Rex Server.app/Contents/MacOS/rex",
        );
        if fallback.is_file() {
            return fallback;
        }
    }
    PathBuf::from("rex")
}

fn run_rex(rex_bin: &Path, args: &[&str]) -> Result<String> {
    run_rex_with(rex_bin, args, None, false)
}

fn run_rex_with(
    rex_bin: &Path,
    args: &[&str],
    stdin_payload: Option<&str>,
    allow_sighup: bool,
) -> Result<String> {
    let mut child = Command::new(rex_bin)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(if stdin_payload.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .spawn()
        .with_context(|| {
            format!(
                "failed to run Rex CLI '{}' (make sure Rex is installed and `rex` is available)",
                rex_bin.display()
            )
        })?;

    if let Some(payload) = stdin_payload {
        child
            .stdin
            .as_mut()
            .ok_or_else(|| anyhow!("failed to open stdin for Rex CLI"))?
            .write_all(payload.as_bytes())
            .context("failed to write request payload to Rex CLI")?;
    }

    let output = child
        .wait_with_output()
        .context("failed to wait for Rex CLI")?;

    if !output.status.success() {
        #[cfg(unix)]
        if allow_sighup && output.status.signal() == Some(1) {
            return Ok(String::new());
        }
        let _ = allow_sighup;
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let detail = [stderr.trim(), stdout.trim()]
            .into_iter()
            .find(|text| !text.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("exited with status {}", output.status));
        bail!("{detail}");
    }

    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn resolve_current_block_id(rex_bin: &Path) -> Result<String> {
    if let Ok(block_id) = env::var("REX_BLOCK")
        && !block_id.trim().is_empty()
    {
        return Ok(block_id.trim().to_string());
    }

    let raw = run_rex(rex_bin, &["session", "inspect", "--json"])
        .context("failed to inspect the current Rex session")?;
    let json = JsonValue::parse(&raw).context("failed to parse `rex session inspect --json`")?;
    extract_focused_block_id(&json).ok_or_else(|| {
        anyhow!("could not determine the focused Rex block (REX_BLOCK is unset and no active window has a focused block)")
    })
}

fn extract_focused_block_id(session_json: &JsonValue) -> Option<String> {
    let active_id = session_json.get_str("active_window_id");
    let windows = session_json.get("windows").and_then(JsonValue::as_array)?;
    let target = active_id
        .and_then(|id| windows.iter().find(|w| w.get_str("window_id") == Some(id)))
        .or_else(|| windows.first())?;
    target
        .get_str("focused_block_id")
        .filter(|id| !id.trim().is_empty())
        .map(str::to_string)
}

pub(crate) fn open_directory_in_focused_block(path: &Path) -> Result<()> {
    let rex_bin = resolve_rex_binary();
    let block_id = resolve_current_block_id(&rex_bin)?;
    let command = format!("{}\r", render_ghostty_direct_cd_command(path));
    let mut payload = String::from("{\"data\":");
    push_json_str(&mut payload, &command);
    payload.push('}');
    run_rex(
        &rex_bin,
        &["block", "call", "-b", &block_id, "write", &payload],
    )
    .context("failed to send directory change to the focused Rex block")?;
    Ok(())
}

pub(crate) fn replace_directory_in_focused_block(path: &Path) -> Result<()> {
    let rex_bin = resolve_rex_binary();
    let old_block_id = resolve_current_block_id(&rex_bin)?;
    let path_str = path.to_string_lossy();
    run_rex(
        &rex_bin,
        &[
            "split",
            "-b",
            &old_block_id,
            "--split=right",
            "--cwd",
            &path_str,
            "--focus",
            "--json",
        ],
    )
    .context("failed to create replacement Rex split")?;

    // Closing our own block may deliver SIGHUP as its PTY tears down; the replacement is already open.
    run_rex_with(&rex_bin, &["block", "close", &old_block_id], None, true)
        .context("failed to close previous Rex block after opening the replacement split")?;
    Ok(())
}

pub(crate) fn capture_workspace_script() -> Result<String> {
    let rex_bin = resolve_rex_binary();
    let raw = run_rex(&rex_bin, &["session", "inspect", "--json"])
        .context("could not read the current Rex session (make sure Rex is running)")?;
    let json = JsonValue::parse(&raw).context("failed to parse `rex session inspect --json`")?;
    let raw_windows = parse_rex_session_windows(&json)?;
    if raw_windows.is_empty() {
        bail!("current Rex session has no tiled terminal windows to save");
    }

    let fallback_home = env::var("HOME").unwrap_or_else(|_| "/".to_string());
    let mut leaves = Vec::new();
    for window in &raw_windows {
        window.root.collect_leaves(&mut leaves);
    }

    let cwds: HashMap<&str, String> = if leaves.len() <= 1 {
        leaves
            .iter()
            .map(|leaf| {
                let id = leaf.text.as_str();
                (id, resolve_block_cwd(&rex_bin, id, &fallback_home))
            })
            .collect()
    } else {
        // Query multi-pane cwds concurrently so larger sessions finish in one wave.
        thread::scope(|scope| {
            let handles: Vec<_> = leaves
                .iter()
                .map(|leaf| {
                    let id = leaf.text.as_str();
                    let bin = &rex_bin;
                    let home = fallback_home.as_str();
                    scope.spawn(move || (id, resolve_block_cwd(bin, id, home)))
                })
                .collect();
            handles
                .into_iter()
                .filter_map(|handle| handle.join().ok())
                .collect()
        })
    };

    let windows: Vec<RexWindow> = raw_windows
        .iter()
        .map(|window| {
            let root = window.root.map_leaves(&|leaf| LeafRect {
                text: cwds
                    .get(leaf.text.as_str())
                    .cloned()
                    .unwrap_or_else(|| fallback_home.clone()),
                rect: leaf.rect,
            });
            let title = normalize_rex_window_title(&window.title, &window.id, &root.anchor().text);
            RexWindow {
                id: window.id.clone(),
                title,
                root,
            }
        })
        .collect();

    Ok(render_captured_windows_as_applescript(&windows))
}

fn parse_rex_session_windows(session_json: &JsonValue) -> Result<Vec<RexWindow>> {
    let windows = session_json
        .get("windows")
        .and_then(JsonValue::as_array)
        .ok_or_else(|| anyhow!("Rex session JSON is missing 'windows'"))?;

    Ok(windows
        .iter()
        .filter_map(|window| {
            let layers = window.get("layers").and_then(JsonValue::as_array)?;
            let layer = layers
                .iter()
                .find(|l| l.get_str("kind") == Some("tiled"))
                .or_else(|| layers.iter().find(|l| l.get("layout").is_some()))?;
            Some(RexWindow {
                id: window.get_str("window_id").unwrap_or_default().to_string(),
                title: window.get_str("label").unwrap_or_default().to_string(),
                root: parse_raw_rex_layout(layer.get("layout")?)?,
            })
        })
        .collect())
}

fn parse_raw_rex_layout(node: &JsonValue) -> Option<PaneTree<LeafRect>> {
    if let Some(split) = node.get("split") {
        let axis = match split.get_str("direction")? {
            "horizontal" => SplitAxis::Right,
            "vertical" => SplitAxis::Down,
            _ => return None,
        };
        return Some(PaneTree::Split {
            axis,
            before: Box::new(parse_raw_rex_layout(split.get("before")?)?),
            after: Box::new(parse_raw_rex_layout(split.get("after")?)?),
        });
    }

    let block_id = node
        .get_str("block_id")
        .filter(|id| !id.trim().is_empty())?
        .to_string();
    let rect = parse_rect(node.get("rect")).unwrap_or([0.0, 0.0, 1.0, 1.0]);
    Some(PaneTree::Leaf(LeafRect {
        text: block_id,
        rect,
    }))
}

fn parse_rect(value: Option<&JsonValue>) -> Option<[f64; 4]> {
    let items = value?.as_array()?;
    (items.len() == 4).then(|| {
        Some([
            items[0].as_f64()?,
            items[1].as_f64()?,
            items[2].as_f64()?,
            items[3].as_f64()?,
        ])
    })?
}

fn resolve_block_cwd(rex_bin: &Path, block_id: &str, fallback_home: &str) -> String {
    let mut process_home = None;
    if let Ok(raw) = run_rex(rex_bin, &["block", "call", "-b", block_id, "process"])
        && let Ok(json) = JsonValue::parse(&raw)
    {
        if let Some(cwd) = extract_cwd_from_process_json(&json) {
            return cwd;
        }
        process_home = json
            .get_str("home")
            .filter(|v| !v.trim().is_empty())
            .map(str::to_string);
    }

    if let Ok(raw) = run_rex(rex_bin, &["block", "call", "-b", block_id, "pwd"])
        && let Ok(json) = JsonValue::parse(&raw)
        && let Some(cwd) = extract_cwd_from_pwd_json(&json)
    {
        return cwd;
    }

    process_home.unwrap_or_else(|| fallback_home.to_string())
}

fn extract_cwd_from_process_json(json: &JsonValue) -> Option<String> {
    let non_empty = |node: &JsonValue| {
        node.get_str("cwd")
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string)
    };
    json.get("foreground").and_then(non_empty).or_else(|| {
        json.get("ancestors")
            .and_then(JsonValue::as_array)?
            .iter()
            .find_map(non_empty)
    })
}

fn extract_cwd_from_pwd_json(json: &JsonValue) -> Option<String> {
    parse_file_url_path(json.get_str("pwd")?.trim())
}

fn parse_file_url_path(raw: &str) -> Option<String> {
    if let Some(rest) = raw.strip_prefix("file://") {
        let decoded = percent_decode(&rest[rest.find('/')?..]);
        (!decoded.is_empty()).then_some(decoded)
    } else if raw.starts_with('/') {
        Some(raw.to_string())
    } else {
        None
    }
}

fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(decoded) = u8::from_str_radix(hex, 16)
        {
            out.push(decoded);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn normalize_rex_window_title(raw_label: &str, window_id: &str, working_dir: &str) -> String {
    let normalized = normalize_captured_tab_title(raw_label);
    if normalized.is_empty()
        || is_rex_default_window_label(&normalized, window_id)
        || looks_like_shell_default_title(&normalized, working_dir)
    {
        String::new()
    } else {
        normalized
    }
}

fn is_rex_default_window_label(label: &str, window_id: &str) -> bool {
    let Some(suffix) = label.strip_prefix("Window ") else {
        return false;
    };
    (suffix.len() == 8 && suffix.chars().all(|c| c.is_ascii_hexdigit()))
        || (!suffix.is_empty()
            && window_id
                .rsplit('-')
                .next()
                .unwrap_or(window_id)
                .to_lowercase()
                .ends_with(&suffix.to_lowercase()))
}

fn captured_bounds(node: &PaneTree<LeafRect>, lo_idx: usize, size_idx: usize) -> (f64, f64) {
    match node {
        PaneTree::Leaf(leaf) => (leaf.rect[lo_idx], leaf.rect[lo_idx] + leaf.rect[size_idx]),
        PaneTree::Split { before, after, .. } => {
            let (a_lo, a_hi) = captured_bounds(before, lo_idx, size_idx);
            let (b_lo, b_hi) = captured_bounds(after, lo_idx, size_idx);
            (a_lo.min(b_lo), a_hi.max(b_hi))
        }
    }
}

fn captured_is_equalized(node: &PaneTree<LeafRect>) -> bool {
    let PaneTree::Split {
        axis,
        before,
        after,
    } = node
    else {
        return true;
    };
    let (lo, size) = axis.rect_indices();
    let (a_lo, a_hi) = captured_bounds(before, lo, size);
    let (b_lo, b_hi) = captured_bounds(after, lo, size);
    let (sa, sb) = ((a_hi - a_lo).max(0.0), (b_hi - b_lo).max(0.0));
    let expected = PaneTree::equalized_ratio(*axis, before, after);
    sa + sb > 0.0
        && (sa / (sa + sb) - expected).abs() <= EQUALIZE_TOLERANCE
        && captured_is_equalized(before)
        && captured_is_equalized(after)
}

fn captured_needs_equalize(node: &PaneTree<LeafRect>) -> bool {
    let PaneTree::Split {
        axis,
        before,
        after,
    } = node
    else {
        return false;
    };
    (PaneTree::equalized_ratio(*axis, before, after) - 0.5).abs() > 1e-9
        || captured_needs_equalize(before)
        || captured_needs_equalize(after)
}

fn render_captured_windows_as_applescript(windows: &[RexWindow]) -> String {
    let mut out = String::from("tell application \"Ghostty\"\n    activate\n");
    let mut counter = 1_usize;

    for (index, window) in windows.iter().enumerate() {
        let anchor_wd = apple_escape(&window.root.anchor().text);
        let _ = writeln!(out);
        let _ = writeln!(out, "    set cfg{counter} to new surface configuration");
        let _ = writeln!(
            out,
            "    set initial working directory of cfg{counter} to \"{anchor_wd}\""
        );
        if index == 0 {
            let _ = writeln!(
                out,
                "    set win to new window with configuration cfg{counter}"
            );
            let _ = writeln!(
                out,
                "    set p{counter} to focused terminal of selected tab of win"
            );
        } else {
            let _ = writeln!(
                out,
                "    set newtab{index} to new tab in win with configuration cfg{counter}"
            );
            let _ = writeln!(
                out,
                "    set p{counter} to focused terminal of newtab{index}"
            );
        }

        let first_var = format!("p{counter}");
        counter += 1;
        if !window.title.is_empty() {
            let _ = writeln!(
                out,
                "    perform action \"set_tab_title:{}\" on {first_var}",
                apple_escape(&window.title)
            );
        }
        counter = write_captured_splits(&window.root, &first_var, &mut out, counter);
        if captured_needs_equalize(&window.root) && captured_is_equalized(&window.root) {
            let _ = writeln!(out, "    perform action \"equalize_splits\" on {first_var}");
        }
    }

    out.push_str("end tell\n");
    out
}

fn write_captured_splits(
    node: &PaneTree<LeafRect>,
    var: &str,
    out: &mut String,
    mut counter: usize,
) -> usize {
    let PaneTree::Split {
        axis,
        before,
        after,
    } = node
    else {
        return counter;
    };
    let anchor_wd = apple_escape(&after.anchor().text);
    let _ = writeln!(out);
    let _ = writeln!(out, "    set cfg{counter} to new surface configuration");
    let _ = writeln!(
        out,
        "    set initial working directory of cfg{counter} to \"{anchor_wd}\""
    );
    let _ = writeln!(
        out,
        "    set p{counter} to split {var} direction {} with configuration cfg{counter}",
        axis.ghostty_dir()
    );
    let next_var = format!("p{counter}");
    counter += 1;
    counter = write_captured_splits(before, var, out, counter);
    write_captured_splits(after, &next_var, out, counter)
}

pub(crate) fn launch_workspace(name: &str, tabs: &[RexLaunchTab]) -> Result<()> {
    if tabs.is_empty() {
        bail!("workspace '{name}' has no tabs that can be opened in Rex");
    }

    let rex_bin = resolve_rex_binary();
    let payload = build_session_create_payload(name, tabs);
    let raw = run_rex_with(
        &rex_bin,
        &["api", "call", "session.create", "-"],
        Some(&payload),
        false,
    )
    .with_context(|| format!("failed to launch workspace '{name}' in Rex"))?;

    let response =
        JsonValue::parse(&raw).context("failed to parse `rex api call session.create` output")?;
    let session_id = response
        .get_str("session_id")
        .filter(|id| !id.trim().is_empty())
        .ok_or_else(|| anyhow!("Rex `session.create` response did not include session_id"))?;
    let first_window_id = response
        .get("initial_windows")
        .and_then(JsonValue::as_array)
        .and_then(|windows| windows.first())
        .and_then(|window| window.get_str("window_id"));

    focus_rex_session(&rex_bin, session_id, first_window_id);
    Ok(())
}

fn focus_rex_session(rex_bin: &Path, session_id: &str, first_window_id: Option<&str>) {
    if let Ok(raw) = run_rex(rex_bin, &["client", "ls", "--json"])
        && let Ok(json) = JsonValue::parse(&raw)
        && let Some(client_id) = find_connected_app_client_id(&json)
    {
        let session_arg = format!("session_id={session_id}");
        let window_arg = first_window_id.map(|id| format!("window_id={id}"));
        let mut args = vec![
            "-C",
            client_id.as_str(),
            "do",
            "session.select",
            &session_arg,
        ];
        if let Some(ref arg) = window_arg {
            args.push(arg);
        }
        if run_rex(rex_bin, &args).is_ok() {
            return;
        }
    }

    let script = format!(
        "tell application \"Rex\"\n    activate\n    show \"{}\"\nend tell",
        apple_escape(session_id)
    );
    let _ = run_osascript(&script);
}

fn find_connected_app_client_id(clients_json: &JsonValue) -> Option<String> {
    let clients = clients_json.get("clients").and_then(JsonValue::as_array)?;
    let is_app = |c: &&JsonValue| {
        c.get_str("connection_state") == Some("connected")
            && c.get("info").and_then(|i| i.get_str("kind")) == Some("app")
    };
    clients
        .iter()
        .filter(is_app)
        .find(|c| c.get("info").and_then(|i| i.get_str("platform")) == Some("macos"))
        .or_else(|| clients.iter().find(is_app))?
        .get_str("client_id")
        .filter(|id| !id.trim().is_empty())
        .map(str::to_string)
}

pub(crate) fn build_session_create_payload(name: &str, tabs: &[RexLaunchTab]) -> String {
    let mut out = String::with_capacity(128 * tabs.len().max(1));
    out.push_str("{\"label\":");
    push_json_str(&mut out, name);
    out.push_str(",\"initial_windows\":[");
    for (index, tab) in tabs.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push('{');
        if let Some(title) = tab
            .explicit_title
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
        {
            out.push_str("\"window_label\":");
            push_json_str(&mut out, title);
            out.push(',');
        }
        out.push_str("\"layout\":");
        write_launch_pane_json(&mut out, &tab.root, tab.equalized);
        out.push('}');
    }
    out.push_str("]}");
    out
}

fn write_launch_pane_json(out: &mut String, pane: &RexLaunchPane, equalized: bool) {
    match pane {
        PaneTree::Leaf(leaf) => {
            out.push_str("{\"block\":{\"flavor\":\"com.superlogical.terminal.shell\"");
            let cwd = (!leaf.working_dir.trim().is_empty()).then_some(leaf.working_dir.as_str());
            let cmd = leaf
                .command
                .as_deref()
                .map(str::trim)
                .filter(|v| !v.is_empty());
            let input = leaf.initial_input.as_deref().filter(|v| !v.is_empty());
            if cwd.is_some() || cmd.is_some() || input.is_some() {
                out.push_str(",\"options\":{");
                let mut sep = false;
                if let Some(dir) = cwd {
                    out.push_str("\"cwd\":");
                    push_json_str(out, dir);
                    sep = true;
                }
                if let Some(command) = cmd {
                    if sep {
                        out.push(',');
                    }
                    out.push_str("\"command\":[\"/bin/sh\",\"-lc\",");
                    push_json_str(out, command);
                    out.push(']');
                    sep = true;
                }
                if let Some(text) = input {
                    if sep {
                        out.push(',');
                    }
                    out.push_str("\"initial_input\":");
                    push_json_str(out, text);
                }
                out.push('}');
            }
            out.push_str("}}");
        }
        PaneTree::Split {
            axis,
            before,
            after,
        } => {
            let _ = write!(out, "{{\"split\":{{\"direction\":\"{}\"", axis.rex_dir());
            if equalized {
                let ratio = PaneTree::equalized_ratio(*axis, before, after);
                if (ratio - 0.5).abs() > 1e-6 {
                    let _ = write!(out, ",\"ratio\":{ratio:.6}");
                }
            }
            out.push_str(",\"before\":");
            write_launch_pane_json(out, before, equalized);
            out.push_str(",\"after\":");
            write_launch_pane_json(out, after, equalized);
            out.push_str("}}");
        }
    }
}

pub(crate) fn resolve_rex_config_path() -> Result<PathBuf> {
    if let Some(explicit) = env::var_os("REX_CONFIG").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(explicit));
    }
    let home = env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| anyhow!("failed to resolve home directory"))?;
    let xdg_dir = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"));
    Ok(xdg_dir.join("rex").join("init.lua"))
}

fn lua_escape(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
}

pub(crate) fn build_rex_shortcut_include(shortcut: &str, mode: ShortcutMode) -> String {
    if is_shortcut_disabled(shortcut) {
        return "-- Managed by gtab. Update this with `gtab init` or `gtab set shortcut`.\n-- Rex shortcut is disabled.\n".to_string();
    }
    let key = lua_escape(shortcut);
    match mode {
        ShortcutMode::Text => format!(
            "-- Managed by gtab. Update this with `gtab init` or `gtab set shortcut`.\n-- shortcut_mode = text: type `gtab` into the focused shell for same-tab launch.\nrex.bind(\"{key}\", \"com.superlogical.terminal.write\", {{ data = \"gtab\\r\" }})\n"
        ),
        ShortcutMode::Shell => format!(
            "-- Managed by gtab. Update this with `gtab init` or `gtab set shortcut`.\n-- shortcut_mode = shell: send an invisible trigger handled by `gtab shell-init`.\n-- Nothing is echoed into the prompt and nothing enters shell history.\nrex.bind(\"{key}\", \"com.superlogical.terminal.write\", {{ data = \"{SHELL_TRIGGER_REX_LUA_ESCAPE}\" }})\n"
        ),
    }
}

pub(crate) fn render_rex_include_config_line(include_path: &Path) -> String {
    format!(
        "dofile(\"{}\")",
        lua_escape(&include_path.display().to_string())
    )
}

pub(crate) fn is_rex_include_reference_line(line: &str, include_path: &Path) -> bool {
    line.trim() == render_rex_include_config_line(include_path)
}

pub(crate) fn reload_rex_config() -> bool {
    run_rex(&resolve_rex_binary(), &["config", "reload"]).is_ok()
}

#[cfg(test)]
mod tests {
    use super::{
        JsonValue, LeafRect, PaneTree, RexLaunchLeaf, RexLaunchTab, RexWindow, SplitAxis,
        build_rex_shortcut_include, build_session_create_payload, extract_cwd_from_process_json,
        extract_cwd_from_pwd_json, extract_focused_block_id, find_connected_app_client_id,
        is_rex_default_window_label, parse_file_url_path, parse_rex_session_windows,
        render_captured_windows_as_applescript,
    };
    use crate::core::ShortcutMode;

    fn leaf(wd: &str, rect: [f64; 4]) -> PaneTree<LeafRect> {
        PaneTree::Leaf(LeafRect {
            text: wd.to_string(),
            rect,
        })
    }

    fn launch_leaf(wd: &str, command: Option<&str>) -> PaneTree<RexLaunchLeaf> {
        PaneTree::Leaf(RexLaunchLeaf {
            working_dir: wd.to_string(),
            command: command.map(str::to_string),
            initial_input: None,
        })
    }

    #[test]
    fn json_parser_handles_nested_structures_and_escapes() {
        let parsed = JsonValue::parse(
            r#"{"name":"a \"quoted\" \\ line\n\u4e2d\u6587","ratio":0.333333,"active":true,"empty":null,"nums":[0,0.5,1]}"#,
        )
        .unwrap();
        assert_eq!(parsed.get_str("name"), Some("a \"quoted\" \\ line\n中文"));
        assert!((parsed.get("ratio").and_then(JsonValue::as_f64).unwrap() - 0.333333).abs() < 1e-6);
        assert_eq!(
            parsed
                .get("nums")
                .and_then(JsonValue::as_array)
                .unwrap()
                .len(),
            3
        );
    }

    #[test]
    fn parses_rex_session_inspect_windows_and_focused_block() {
        let json = JsonValue::parse(
            r#"{
              "active_window_id": "window:2",
              "windows": [
                {
                  "window_id": "window:1",
                  "label": "Window 16f5f1ac",
                  "focused_block_id": "block:a",
                  "layers": [{
                    "kind": "tiled",
                    "layout": {
                      "split": {
                        "direction": "horizontal",
                        "before": {"rect": [0, 0, 0.5, 1], "block_id": "block:a"},
                        "after": {"rect": [0.5, 0, 0.5, 1], "block_id": "block:b"}
                      }
                    }
                  }]
                },
                {
                  "window_id": "window:2",
                  "label": "api",
                  "focused_block_id": "block:c",
                  "layers": [{"kind": "tiled", "layout": {"rect": [0, 0, 1, 1], "block_id": "block:c"}}]
                }
              ]
            }"#,
        )
        .unwrap();

        assert_eq!(extract_focused_block_id(&json).as_deref(), Some("block:c"));
        let windows = parse_rex_session_windows(&json).unwrap();
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].title, "Window 16f5f1ac");
        assert_eq!(windows[1].title, "api");
    }

    #[test]
    fn extracts_cwd_from_process_and_pwd_responses() {
        let fg = JsonValue::parse(
            r#"{"foreground":{"cwd":"/Users/fran/Documents/Limns/gtab"},"ancestors":[{"cwd":"/Users/fran"}]}"#,
        )
        .unwrap();
        assert_eq!(
            extract_cwd_from_process_json(&fg).as_deref(),
            Some("/Users/fran/Documents/Limns/gtab")
        );

        let ancestor =
            JsonValue::parse(r#"{"foreground":{},"ancestors":[{"cwd":"/tmp/demo"}]}"#).unwrap();
        assert_eq!(
            extract_cwd_from_process_json(&ancestor).as_deref(),
            Some("/tmp/demo")
        );

        let pwd =
            JsonValue::parse(r#"{"pwd":"file://MacBook.local/Users/fran/My%20Projects/gtab"}"#)
                .unwrap();
        assert_eq!(
            extract_cwd_from_pwd_json(&pwd).as_deref(),
            Some("/Users/fran/My Projects/gtab")
        );
        assert_eq!(
            parse_file_url_path("/tmp/plain").as_deref(),
            Some("/tmp/plain")
        );
    }

    #[test]
    fn detects_rex_default_window_labels() {
        assert!(is_rex_default_window_label(
            "Window 16f5f1ac",
            "window:01a24006-ef45-7ec9-8ea4-69d816f5f1ac"
        ));
        assert!(is_rex_default_window_label(
            "Window 89abcdef",
            "window:other"
        ));
        assert!(!is_rex_default_window_label("api", "window:1"));
        assert!(!is_rex_default_window_label("Window notes", "window:1"));
    }

    #[test]
    fn captured_rex_equal_three_columns_renders_equalize_splits_applescript() {
        let windows = vec![RexWindow {
            id: "window:1".to_string(),
            title: "dev".to_string(),
            root: PaneTree::Split {
                axis: SplitAxis::Right,
                before: Box::new(leaf("/a", [0.0, 0.0, 0.333, 1.0])),
                after: Box::new(PaneTree::Split {
                    axis: SplitAxis::Right,
                    before: Box::new(leaf("/b", [0.333, 0.0, 0.333, 1.0])),
                    after: Box::new(leaf("/c", [0.666, 0.0, 0.334, 1.0])),
                }),
            },
        }];

        let script = render_captured_windows_as_applescript(&windows);
        assert!(script.contains("perform action \"set_tab_title:dev\" on p1"));
        assert!(script.contains("set p2 to split p1 direction right with configuration cfg2"));
        assert!(script.contains("set p3 to split p2 direction right with configuration cfg3"));
        assert!(script.contains("perform action \"equalize_splits\" on p1"));
    }

    #[test]
    fn session_create_payload_preserves_equalized_ratios_and_titles() {
        let tabs = vec![
            RexLaunchTab {
                explicit_title: Some("dev".to_string()),
                equalized: true,
                root: PaneTree::Split {
                    axis: SplitAxis::Right,
                    before: Box::new(launch_leaf("/a", None)),
                    after: Box::new(PaneTree::Split {
                        axis: SplitAxis::Right,
                        before: Box::new(launch_leaf("/b", None)),
                        after: Box::new(launch_leaf("/c", None)),
                    }),
                },
            },
            RexLaunchTab {
                explicit_title: None,
                equalized: false,
                root: launch_leaf("/tmp/work", Some("npm run dev")),
            },
        ];

        let parsed = JsonValue::parse(&build_session_create_payload("my-project", &tabs)).unwrap();
        assert_eq!(parsed.get_str("label"), Some("my-project"));
        let windows = parsed
            .get("initial_windows")
            .and_then(JsonValue::as_array)
            .unwrap();
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].get_str("window_label"), Some("dev"));
        let outer_ratio = windows[0]
            .get("layout")
            .and_then(|l| l.get("split"))
            .and_then(|s| s.get("ratio"))
            .and_then(JsonValue::as_f64)
            .unwrap();
        assert!((outer_ratio - (1.0 / 3.0)).abs() < 1e-4);

        assert!(windows[1].get("window_label").is_none());
        let cmd = windows[1]
            .get("layout")
            .and_then(|l| l.get("block"))
            .and_then(|b| b.get("options"))
            .and_then(|o| o.get("command"))
            .and_then(JsonValue::as_array)
            .unwrap();
        assert_eq!(cmd[2].as_str(), Some("npm run dev"));
    }

    #[test]
    fn finds_connected_macos_app_client_for_session_focus() {
        let json = JsonValue::parse(
            r#"{"clients":[
              {"client_id":"client:cli","connection_state":"connected","info":{"kind":"cli","platform":"macos"}},
              {"client_id":"client:ios","connection_state":"connected","info":{"kind":"app","platform":"ios"}},
              {"client_id":"client:mac","connection_state":"connected","info":{"kind":"app","platform":"macos"}}
            ]}"#,
        )
        .unwrap();
        assert_eq!(
            find_connected_app_client_id(&json).as_deref(),
            Some("client:mac")
        );
    }

    #[test]
    fn rex_shortcut_lua_uses_lua51_escape_in_shell_mode_and_cr_in_text_mode() {
        assert!(
            build_rex_shortcut_include("cmd+g", ShortcutMode::Shell).contains(
                r#"rex.bind("cmd+g", "com.superlogical.terminal.write", { data = "\027[71;9u" })"#
            )
        );
        assert!(
            build_rex_shortcut_include("cmd+shift+g", ShortcutMode::Text).contains(
                r#"rex.bind("cmd+shift+g", "com.superlogical.terminal.write", { data = "gtab\r" })"#
            )
        );
        assert!(!build_rex_shortcut_include("off", ShortcutMode::Shell).contains("rex.bind"));
    }
}
