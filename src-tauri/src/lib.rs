//! Vault Stickies: sticky notes on the desktop, stored as Markdown files in a
//! folder: `Documents\Stickies` by default, or any folder such as an Obsidian
//! vault's `Sticky/` folder. Obsidian is optional.
//!
//! Each note is one `.md` file with YAML frontmatter (`color`, `created`,
//! `updated`, ...). Frontmatter keys we don't own and any block between the
//! `%% auto-links:start %%` marker and the end of the file are preserved.

use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU32, Ordering},
        Mutex,
    },
    io::Read,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use regex::Regex;

mod cloud;
#[cfg(target_os = "macos")]
mod mac_panel;
mod phones;
use vault_stickies_sync::{merge::merge_body, turns};

use notify::{RecursiveMode, Watcher};
use serde::{Deserialize, Serialize};
use tauri::{
    menu::{MenuBuilder, MenuItemBuilder, PredefinedMenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Emitter, LogicalSize, Manager, RunEvent, WebviewUrl, WebviewWindow, WebviewWindowBuilder,
    WindowEvent,
};
use tauri_plugin_autostart::{MacosLauncher, ManagerExt};
use tauri_plugin_updater::UpdaterExt;
use tauri_plugin_opener::OpenerExt;

const AL_START: &str = "%% auto-links:start %%";
const COLORS: [&str; 7] = ["yellow", "green", "pink", "purple", "blue", "gray", "charcoal"];
const PLACEHOLDER: &str = "Sticky 20";

static EXITING: AtomicBool = AtomicBool::new(false);
static NEXT_LABEL: AtomicU32 = AtomicU32::new(1);

// ---------------------------------------------------------------- settings

#[derive(Serialize, Deserialize, Clone, Default)]
struct Geom {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(default)]
struct Settings {
    folder: String,
    on_top: bool,
    /// Notes that were open as stickies when the app last ran.
    open: Vec<String>,
    /// Last position and size of each sticky, by note file name.
    geoms: HashMap<String, Geom>,
    /// Manual card order on the board (file names).
    order: Vec<String>,
    /// Built-in sync (WebDAV / S3). Off: sync goes through Obsidian.
    cloud: cloud::CloudSettings,
    /// Direct sync with phones on the same network.
    phones: phones::PhoneSettings,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            folder: default_folder(),
            on_top: true,
            open: vec![],
            geoms: HashMap::new(),
            order: vec![],
            cloud: cloud::CloudSettings::default(),
            phones: phones::PhoneSettings::default(),
        }
    }
}

/// Works with or without Obsidian: notes default to Documents\Stickies, and the
/// folder can be pointed at a vault (e.g. `<vault>\Sticky`) in Settings.
fn default_folder() -> String {
    // USERPROFILE on Windows, HOME on macOS.
    let home = std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")).unwrap_or_else(|_| ".".into());
    PathBuf::from(home)
        .join("Documents")
        .join("Stickies")
        .to_string_lossy()
        .into_owned()
}

struct AppState {
    settings: Mutex<Settings>,
    cfg_path: PathBuf,
    /// Window label -> note file name.
    labels: Mutex<HashMap<String, String>>,
    /// Labels of stickies rolled up to their title bar.
    collapsed: Mutex<HashSet<String>>,
    watcher: Mutex<Option<notify::RecommendedWatcher>>,
    last_persist: Mutex<Instant>,
    previews: Mutex<HashMap<String, Preview>>,
    cloud: Mutex<Option<cloud::CloudSync>>,
    phones: Mutex<Option<std::sync::Arc<phones::Phones>>>,
}

impl AppState {
    fn persist(&self) {
        let json = match self.settings.lock() {
            Ok(s) => serde_json::to_string_pretty(&*s).unwrap_or_default(),
            Err(_) => return,
        };
        if let Some(dir) = self.cfg_path.parent() {
            let _ = fs::create_dir_all(dir);
        }
        let _ = fs::write(&self.cfg_path, json);
    }

    fn folder(&self) -> PathBuf {
        PathBuf::from(&self.settings.lock().unwrap().folder)
    }

    fn phones(&self) -> Option<std::sync::Arc<phones::Phones>> {
        self.phones.lock().unwrap().clone()
    }

    fn cloud_enabled(&self) -> bool {
        self.settings.lock().unwrap().cloud.enabled()
    }

    fn cloud_trigger(&self, t: cloud::Trigger) {
        if let Some(c) = self.cloud.lock().unwrap().as_ref() {
            c.trigger(t);
        }
    }

    fn open_ids(&self) -> Vec<String> {
        self.labels.lock().unwrap().values().cloned().collect()
    }

    fn label_for(&self, id: &str) -> Option<String> {
        self.labels
            .lock()
            .unwrap()
            .iter()
            .find(|(_, v)| v.as_str() == id)
            .map(|(k, _)| k.clone())
    }
}

// ---------------------------------------------------------------- markdown files

#[derive(Serialize, Clone)]
struct Note {
    id: String,
    title: String,
    body: String,
    color: String,
    updated: String,
    modified: u64,
    open: bool,
    pinned: bool,
}

struct Parsed {
    fm: Vec<String>,
    body: String,
    tail: String,
}

fn parse(text: &str) -> Parsed {
    let text = text.replace("\r\n", "\n");
    let mut fm = vec![];
    let mut rest: &str = &text;
    if let Some(after) = text.strip_prefix("---\n") {
        if let Some(end) = after.find("\n---") {
            let close_end = after[end + 4..]
                .find('\n')
                .map(|i| end + 4 + i + 1)
                .unwrap_or(after.len());
            fm = after[..end].lines().map(String::from).collect();
            rest = &after[close_end..];
        }
    }
    let (body, tail) = match rest.find(AL_START) {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    Parsed {
        fm,
        body: body.trim_matches('\n').trim_end().to_string(),
        tail: tail.trim().to_string(),
    }
}

fn compose(p: &Parsed) -> String {
    let mut s = String::new();
    if !p.fm.is_empty() {
        s.push_str("---\n");
        s.push_str(&p.fm.join("\n"));
        s.push_str("\n---\n\n");
    }
    s.push_str(p.body.trim_end());
    s.push('\n');
    if !p.tail.is_empty() {
        s.push('\n');
        s.push_str(&p.tail);
        s.push('\n');
    }
    s
}

fn fm_get(fm: &[String], key: &str) -> Option<String> {
    let k = format!("{key}:");
    fm.iter()
        .find(|l| l.starts_with(&k))
        .map(|l| l[k.len()..].trim().to_string())
}

fn fm_set(fm: &mut Vec<String>, key: &str, val: &str) {
    let k = format!("{key}:");
    let line = format!("{key}: {val}");
    if let Some(i) = fm.iter().position(|l| l.starts_with(&k)) {
        fm[i] = line;
        // Drop a YAML block list that belonged to the old value.
        while i + 1 < fm.len() && (fm[i + 1].starts_with("  ") || fm[i + 1].starts_with("- ")) {
            fm.remove(i + 1);
        }
    } else {
        fm.push(line);
    }
}

fn fm_remove(fm: &mut Vec<String>, key: &str) {
    let k = format!("{key}:");
    if let Some(i) = fm.iter().position(|l| l.starts_with(&k)) {
        fm.remove(i);
        while i < fm.len() && (fm[i].starts_with("  ") || fm[i].starts_with("- ")) {
            fm.remove(i);
        }
    }
}

fn is_pinned(fm: &[String]) -> bool {
    fm_get(fm, "pinned").map(|v| v == "true").unwrap_or(false)
}

fn note_pinned(dir: &PathBuf, id: &str) -> bool {
    fs::read_to_string(dir.join(id))
        .map(|t| is_pinned(&parse(&t).fm))
        .unwrap_or(false)
}

/// Pinned notes always float on top; the rest follow the global setting.
fn apply_on_top(app: &AppHandle) {
    let st = app.state::<AppState>();
    let dir = st.folder();
    let on_top = st.settings.lock().unwrap().on_top;
    let pairs: Vec<(String, String)> = st
        .labels
        .lock()
        .unwrap()
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    for (label, id) in pairs {
        if let Some(w) = app.get_webview_window(&label) {
            let top = on_top || note_pinned(&dir, &id);
            let _ = w.set_always_on_top(top);
            #[cfg(target_os = "macos")]
            mac_panel::apply(&w, top);
        }
    }
}

fn title_of(body: &str, fallback: &str) -> String {
    for line in body.lines() {
        let mut t = line.trim().trim_start_matches(|c: char| "#->* ".contains(c));
        for p in ["[ ] ", "[x] ", "[X] "] {
            t = t.strip_prefix(p).unwrap_or(t);
        }
        let t = t.replace("**", "").replace("~~", "").replace("==", "");
        let t = t.trim();
        if !t.is_empty() {
            return t.to_string();
        }
    }
    fallback.trim_end_matches(".md").to_string()
}

fn valid_color(c: &str) -> bool {
    COLORS.contains(&c)
}

fn read_note(dir: &PathBuf, id: &str, open: &[String]) -> Option<Note> {
    let path = dir.join(id);
    let text = fs::read_to_string(&path).ok()?;
    let p = parse(&text);
    let modified = fs::metadata(&path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let color = fm_get(&p.fm, "color")
        .filter(|c| valid_color(c))
        .unwrap_or_else(|| "yellow".into());
    Some(Note {
        id: id.to_string(),
        pinned: is_pinned(&p.fm),
        title: title_of(&p.body, id),
        updated: fm_get(&p.fm, "updated").unwrap_or_default(),
        body: p.body,
        color,
        modified,
        open: open.iter().any(|o| o == id),
    })
}

fn now() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M").to_string()
}

fn safe_name(s: &str) -> String {
    let n: String = s
        .chars()
        .filter(|c| !r#"\/:*?"<>|#^[]"#.contains(*c) && !c.is_control())
        .collect();
    let n: String = n.trim().trim_matches('.').chars().take(60).collect();
    n.trim().trim_end_matches('.').to_string()
}

fn unique_name(dir: &PathBuf, base: &str) -> String {
    let mut name = format!("{base}.md");
    let mut i = 2;
    while dir.join(&name).exists() {
        name = format!("{base} {i}.md");
        i += 1;
    }
    name
}

fn new_note_file(dir: &PathBuf, color: &str, body: &str) -> Result<String, String> {
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let title = safe_name(&title_of(body, ""));
    let base = if title.is_empty() {
        format!("Sticky {}", chrono::Local::now().format("%Y-%m-%d %H%M%S"))
    } else {
        title
    };
    let id = unique_name(dir, &base);
    let c = if valid_color(color) { color } else { "yellow" };
    let ts = now();
    let p = Parsed {
        fm: vec![
            format!("color: {c}"),
            format!("cssclasses: [sticky, sticky-{c}]"),
            format!("created: {ts}"),
            format!("updated: {ts}"),
            "tags: [sticky]".into(),
        ],
        body: body.to_string(),
        tail: String::new(),
    };
    fs::write(dir.join(&id), compose(&p)).map_err(|e| e.to_string())?;
    Ok(id)
}

// ---------------------------------------------------------------- windows

fn show_main(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
}

fn open_sticky_window(app: &AppHandle, id: &str) -> Result<(), String> {
    let st = app.state::<AppState>();
    if let Some(label) = st.label_for(id) {
        if let Some(w) = app.get_webview_window(&label) {
            let _ = w.show();
            let _ = w.unminimize();
            let _ = w.set_focus();
            return Ok(());
        }
    }
    let label = format!("sticky-{}", NEXT_LABEL.fetch_add(1, Ordering::SeqCst));
    st.labels.lock().unwrap().insert(label.clone(), id.to_string());
    let (geom, on_top) = {
        let s = st.settings.lock().unwrap();
        (s.geoms.get(id).cloned(), s.on_top)
    };
    let on_top = on_top || note_pinned(&st.folder(), id);
    let mut b = WebviewWindowBuilder::new(app, &label, WebviewUrl::App("sticky.html".into()))
        .title(id.trim_end_matches(".md"))
        .decorations(false)
        .always_on_top(on_top)
        .skip_taskbar(true)
        .disable_drag_drop_handler() // let text be dragged inside the editor
        .resizable(true)
        .shadow(true)
        .min_inner_size(220.0, 160.0);
    b = match geom {
        Some(g) if g.x > -5000.0 && g.y > -5000.0 => b.inner_size(g.w, g.h).position(g.x, g.y),
        _ => b.inner_size(300.0, 320.0),
    };
    let _window = match b.build() {
        Ok(w) => w,
        Err(e) => {
            st.labels.lock().unwrap().remove(&label);
            return Err(e.to_string());
        }
    };
    // Stickies kept on top also stay over other apps in full screen.
    #[cfg(target_os = "macos")]
    mac_panel::apply(&_window, on_top);
    {
        let mut s = st.settings.lock().unwrap();
        if !s.open.iter().any(|o| o == id) {
            s.open.push(id.to_string());
        }
    }
    st.persist();
    let _ = app.emit("stickies-changed", ());
    Ok(())
}

// ---------------------------------------------------------------- bridge

const MARKER: &str = ".stickies.json";

/// Leaves `.stickies.json` in the notes folder so other tools (the Obsidian
/// plugin) know the folder is managed here and how to launch the app.
fn write_marker(folder: &Path) {
    let exe = std::env::current_exe().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
    let text = serde_json::to_string_pretty(&serde_json::json!({
        "app": "Vault Stickies",
        "version": env!("CARGO_PKG_VERSION"),
        "exe": exe,
    }))
    .unwrap_or_default();
    let path = folder.join(MARKER);
    if fs::read_to_string(&path).ok().as_deref() != Some(text.as_str()) {
        let _ = fs::write(path, text);
    }
}

/// What to do for a launch like `vault-stickies --open "Note.md"`. Used for the
/// first launch and when a second launch is forwarded to the running app.
#[derive(Debug, PartialEq)]
enum Launch {
    Board,
    New,
    ShowStickies,
    Open(String),
}

/// `%XX` decoding for the `note=` value of a vaultstickies:// link.
fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let hex = |c: u8| (c as char).to_digit(16);
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(if b[i] == b'+' { b' ' } else { b[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// vaultstickies://board | new | show | open?note=<file name>
fn parse_link(url: &str) -> Option<Launch> {
    let rest = url.strip_prefix("vaultstickies://")?;
    let (kind, query) = rest.split_once('?').unwrap_or((rest, ""));
    match kind.trim_end_matches('/') {
        "board" => Some(Launch::Board),
        "new" => Some(Launch::New),
        "show" => Some(Launch::ShowStickies),
        "open" => query
            .split('&')
            .find_map(|kv| kv.strip_prefix("note="))
            .map(|v| Launch::Open(percent_decode(v))),
        _ => None,
    }
}

fn parse_launch(args: &[String]) -> Option<Launch> {
    let mut it = args.iter().skip(1);
    while let Some(a) = it.next() {
        if a.starts_with("vaultstickies://") {
            return parse_link(a);
        }
        match a.as_str() {
            "--board" => return Some(Launch::Board),
            "--new" => return Some(Launch::New),
            "--show-stickies" => return Some(Launch::ShowStickies),
            "--open" => return it.next().map(|v| Launch::Open(v.clone())),
            _ => {}
        }
    }
    None
}

/// Accepts a note file name or a full path; it must live in the notes folder.
fn note_id_from(folder: &Path, v: &str) -> Option<String> {
    let p = PathBuf::from(v);
    let name = p.file_name()?.to_string_lossy().into_owned();
    if p.components().count() > 1 {
        let parent = p.parent()?;
        let same = fs::canonicalize(parent).ok()? == fs::canonicalize(folder).ok()?;
        if !same {
            return None;
        }
    }
    let name = if name.ends_with(".md") { name } else { format!("{name}.md") };
    folder.join(&name).is_file().then_some(name)
}

fn run_launch(app: &AppHandle, l: Launch) {
    let app = app.clone();
    // Window creation happens off the calling thread to avoid Windows deadlocks.
    tauri::async_runtime::spawn(async move {
        match l {
            Launch::Board => show_main(&app),
            Launch::ShowStickies => set_stickies_visible(&app, true),
            Launch::New => {
                let dir = app.state::<AppState>().folder();
                if let Ok(id) = new_note_file(&dir, "yellow", "") {
                    let _ = open_sticky_window(&app, &id);
                }
            }
            Launch::Open(v) => {
                let dir = app.state::<AppState>().folder();
                match note_id_from(&dir, &v) {
                    Some(id) => {
                        let _ = open_sticky_window(&app, &id);
                    }
                    None => show_main(&app),
                }
            }
        }
    });
}

fn close_sticky_for(app: &AppHandle, id: &str) {
    let st = app.state::<AppState>();
    if let Some(label) = st.label_for(id) {
        if let Some(w) = app.get_webview_window(&label) {
            let _ = w.close();
        }
    }
}

fn set_stickies_visible(app: &AppHandle, visible: bool) {
    let st = app.state::<AppState>();
    let labels: Vec<String> = st.labels.lock().unwrap().keys().cloned().collect();
    for l in labels {
        if let Some(w) = app.get_webview_window(&l) {
            let _ = if visible { w.show() } else { w.hide() };
        }
    }
}

fn start_watcher(app: &AppHandle) {
    let st = app.state::<AppState>();
    let dir = st.folder();
    let handle = app.clone();
    let watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        if let Ok(ev) = res {
            if ev.kind.is_access() {
                return;
            }
            // The bridge plugin's and our own small files: not notes.
            let ours = |p: &Path| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with(".stickies") || n == MARKER);
            if ev.paths.iter().all(|p| ours(p)) {
                if ev.paths.iter().any(|p| p.file_name().map_or(false, |n| n == SYNC_STATUS)) {
                    let _ = handle.emit("sync-status", ());
                }
                // Obsidian is about to sync and lets us go first.
                if !ev.kind.is_remove() && ev.paths.iter().any(|p| p.file_name().is_some_and(|n| n == turns::APP_REQUEST)) {
                    handle.state::<AppState>().cloud_trigger(cloud::Trigger::Now);
                }
                return;
            }
            if ev.paths.iter().any(|p| cloud::is_note_event(p)) {
                handle.state::<AppState>().cloud_trigger(cloud::Trigger::LocalChange);
            }
            apply_on_top(&handle);
            let _ = handle.emit("notes-changed", ());
        }
    });
    if let Ok(mut w) = watcher {
        let _ = w.watch(&dir, RecursiveMode::NonRecursive);
        *st.watcher.lock().unwrap() = Some(w);
    }
}

// ---------------------------------------------------------------- commands

// Reads files: runs off the main thread so the window stays responsive.
#[tauri::command(async)]
fn list_notes(st: tauri::State<AppState>) -> Vec<Note> {
    let dir = st.folder();
    let open = st.open_ids();
    let mut notes: Vec<Note> = fs::read_dir(&dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .filter_map(|e| {
                    let name = e.file_name().to_string_lossy().into_owned();
                    if name.ends_with(".md") && !name.starts_with('.') {
                        read_note(&dir, &name, &open)
                    } else {
                        None
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    // Manually ordered notes keep their place; notes not yet ordered (new ones)
    // come first, newest first, like Keep.
    let order = st.settings.lock().unwrap().order.clone();
    let pos = |id: &str| order.iter().position(|o| o == id);
    notes.sort_by(|a, b| match (pos(&a.id), pos(&b.id)) {
        (Some(x), Some(y)) => x.cmp(&y),
        (None, Some(_)) => std::cmp::Ordering::Less,
        (Some(_), None) => std::cmp::Ordering::Greater,
        (None, None) => b.modified.cmp(&a.modified),
    });
    notes
}

#[tauri::command]
fn set_order(st: tauri::State<AppState>, ids: Vec<String>) {
    st.settings.lock().unwrap().order = ids;
    st.persist();
}

#[tauri::command]
fn set_pinned(app: AppHandle, st: tauri::State<AppState>, id: String, pinned: bool) -> Result<(), String> {
    let path = st.folder().join(&id);
    let mut p = parse(&fs::read_to_string(&path).map_err(|e| e.to_string())?);
    if pinned {
        fm_set(&mut p.fm, "pinned", "true");
    } else {
        fm_remove(&mut p.fm, "pinned");
    }
    fs::write(&path, compose(&p)).map_err(|e| e.to_string())?;
    apply_on_top(&app);
    Ok(())
}

/// Rolls a sticky up to its title bar, or back down to its saved height.
#[tauri::command]
fn set_collapsed(window: WebviewWindow, st: tauri::State<AppState>, collapsed: bool) -> Result<(), String> {
    let label = window.label().to_string();
    let sf = window.scale_factor().map_err(|e| e.to_string())?;
    let size = window.inner_size().map_err(|e| e.to_string())?.to_logical::<f64>(sf);
    if collapsed {
        st.collapsed.lock().unwrap().insert(label);
        let _ = window.set_min_size(Some(LogicalSize::new(180.0, 34.0)));
        window.set_size(LogicalSize::new(size.width, 34.0)).map_err(|e| e.to_string())?;
    } else {
        st.collapsed.lock().unwrap().remove(&label);
        let id = st.labels.lock().unwrap().get(&label).cloned().unwrap_or_default();
        let h = st
            .settings
            .lock()
            .unwrap()
            .geoms
            .get(&id)
            .map(|g| g.h)
            .filter(|h| *h >= 160.0)
            .unwrap_or(320.0);
        window.set_size(LogicalSize::new(size.width, h)).map_err(|e| e.to_string())?;
        let _ = window.set_min_size(Some(LogicalSize::new(220.0, 160.0)));
    }
    Ok(())
}

// Reads files: runs off the main thread so the window stays responsive.
#[tauri::command(async)]
fn get_note(st: tauri::State<AppState>, id: String) -> Option<Note> {
    let dir = st.folder();
    // Don't show a sticky empty because Obsidian was just writing the file.
    let _ = read_settled(&dir.join(&id));
    read_note(&dir, &id, &st.open_ids())
}

/// The note shown in the calling sticky window.
#[tauri::command]
fn my_note(window: WebviewWindow, st: tauri::State<AppState>) -> Option<String> {
    st.labels.lock().unwrap().get(window.label()).cloned()
}

#[tauri::command]
fn create_note(st: tauri::State<AppState>, color: String, body: Option<String>) -> Result<String, String> {
    new_note_file(&st.folder(), &color, &body.unwrap_or_default())
}

/// What an editor's text started from: the note as it was when it was loaded
/// or last saved there.
#[derive(Deserialize, Clone)]
struct Base {
    body: String,
    color: String,
}

/// The outcome of [`save_note`].
#[derive(Serialize)]
struct Saved {
    /// The (possibly new) file name.
    id: String,
    /// The text and color now in the file. They differ from what was sent when
    /// the note was also changed elsewhere, e.g. in Obsidian.
    body: String,
    color: String,
    /// Both sides changed the same lines: the other version was kept under this name.
    copy: Option<String>,
}

/// A note's text; `None` when there is no such file. Obsidian empties a file
/// before it fills it again, so an empty one gets a moment to settle.
fn read_settled(path: &Path) -> Result<Option<String>, String> {
    for _ in 0..4 {
        match fs::read_to_string(path) {
            Ok(t) if t.is_empty() => std::thread::sleep(Duration::from_millis(40)),
            Ok(t) => return Ok(Some(t)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(Some(String::new()))
}

/// Writes an editor's text and color into the note. If the file changed since
/// the editor read it (`base`), the two edits are merged; if they overlap, the
/// editor's text keeps the note and the other version becomes a note of its own.
/// Also returns whether the text in the file changed.
fn write_note(dir: &PathBuf, id: &str, body: &str, color: Option<&str>, base: Option<&Base>) -> Result<(Saved, bool), String> {
    let path = dir.join(id);
    let on_disk = read_settled(&path)?;
    let exists = on_disk.is_some();
    let mut p = parse(on_disk.as_deref().unwrap_or(""));
    let disk_color = fm_get(&p.fm, "color").filter(|c| valid_color(c));
    // Empty lines around the text aren't kept in the file, so they are no change.
    let tidy = |s: &str| format!("{}\n", s.replace("\r\n", "\n").trim_matches('\n').trim_end());
    let mut text = body.to_string();
    let mut copy = None;
    if let (Some(base), true) = (base, exists) {
        let (was, disk) = (tidy(&base.body), tidy(&p.body));
        if disk != was && disk != tidy(body) {
            match merge_body(&was, &tidy(body), &disk) {
                Some(merged) => text = merged.trim_end().to_string(),
                None => {
                    let when = chrono::Local::now().format("%Y-%m-%d %H-%M");
                    let name = unique_name(dir, &format!("{} (conflict {when})", stem(id)));
                    fs::write(dir.join(&name), compose(&p)).map_err(|e| e.to_string())?;
                    copy = Some(name);
                }
            }
        }
    }
    let changed = p.body.trim_end() != text.trim_end();
    p.body = text;
    // A color this editor didn't touch stays as it is in the file.
    let color = color.filter(|c| valid_color(c)).filter(|c| !(exists && base.is_some_and(|b| b.color == *c)));
    let c = color.map(String::from).or(disk_color).unwrap_or_else(|| "yellow".into());
    let ts = now();
    fm_set(&mut p.fm, "color", &c);
    fm_set(&mut p.fm, "cssclasses", &format!("[sticky, sticky-{c}]"));
    if fm_get(&p.fm, "created").is_none() {
        fm_set(&mut p.fm, "created", &ts);
    }
    fm_set(&mut p.fm, "updated", &ts);
    if fm_get(&p.fm, "tags").is_none() {
        fm_set(&mut p.fm, "tags", "[sticky]");
    }
    fs::write(&path, compose(&p)).map_err(|e| e.to_string())?;
    Ok((Saved { id: id.to_string(), body: p.body, color: c, copy }, changed))
}

/// Saves a note's text and color, merged with changes made elsewhere since
/// `base` (see [`write_note`]). With `finalize`, a note that still has a
/// placeholder file name is renamed after its first line.
#[tauri::command]
fn save_note(
    app: AppHandle,
    st: tauri::State<AppState>,
    id: String,
    body: String,
    color: Option<String>,
    base: Option<Base>,
    finalize: Option<bool>,
) -> Result<Saved, String> {
    let dir = st.folder();
    let path = dir.join(&id);
    let (mut saved, changed) = write_note(&dir, &id, &body, color.as_deref(), base.as_ref())?;
    if changed {
        // Edited notes jump back to the top of the board, like Keep.
        st.settings.lock().unwrap().order.retain(|o| o != &id);
        st.persist();
    }

    if finalize.unwrap_or(false) && id.starts_with(PLACEHOLDER) {
        let t = safe_name(&title_of(&saved.body, ""));
        if !t.is_empty() {
            let nid = unique_name(&dir, &t);
            if fs::rename(&path, dir.join(&nid)).is_ok() {
                {
                    let mut labels = st.labels.lock().unwrap();
                    for v in labels.values_mut() {
                        if *v == id {
                            *v = nid.clone();
                        }
                    }
                }
                {
                    let mut s = st.settings.lock().unwrap();
                    for o in s.open.iter_mut() {
                        if *o == id {
                            *o = nid.clone();
                        }
                    }
                    if let Some(g) = s.geoms.remove(&id) {
                        s.geoms.insert(nid.clone(), g);
                    }
                    for o in s.order.iter_mut() {
                        if *o == id {
                            *o = nid.clone();
                        }
                    }
                }
                st.persist();
                let _ = app.emit("stickies-changed", ());
                saved.id = nid;
            }
        }
    }
    Ok(saved)
}

// ---------------------------------------------------------------- trash

const TRASH_DAYS: u64 = 30;

fn trash_dir(st: &AppState) -> PathBuf {
    st.folder().join(".trash")
}

fn stem(id: &str) -> &str {
    id.strip_suffix(".md").unwrap_or(id)
}

/// Moves a note into the folder's hidden `.trash` (or, for an empty note,
/// removes it) and closes its sticky.
#[tauri::command]
fn delete_note(app: AppHandle, st: tauri::State<AppState>, id: String, discard: Option<bool>) -> Result<Option<String>, String> {
    let path = st.folder().join(&id);
    close_sticky_for(&app, &id);
    {
        let mut s = st.settings.lock().unwrap();
        s.geoms.remove(&id);
        s.open.retain(|o| o != &id);
        s.order.retain(|o| o != &id);
    }
    st.persist();
    if !path.exists() {
        return Ok(None);
    }
    let empty = fs::read_to_string(&path).map(|t| parse(&t).body.trim().is_empty()).unwrap_or(false);
    if discard.unwrap_or(false) && empty {
        fs::remove_file(&path).map_err(|e| e.to_string())?;
        return Ok(None);
    }
    let tdir = trash_dir(&st);
    fs::create_dir_all(&tdir).map_err(|e| e.to_string())?;
    let name = unique_name(&tdir, stem(&id));
    let dest = tdir.join(&name);
    fs::rename(&path, &dest).map_err(|e| e.to_string())?;
    // The file time records when it was trashed.
    if let Ok(f) = fs::File::options().write(true).open(&dest) {
        let _ = f.set_modified(SystemTime::now());
    }
    Ok(Some(name))
}

// Reads files: runs off the main thread so the window stays responsive.
#[tauri::command(async)]
fn list_trash(st: tauri::State<AppState>) -> Vec<Note> {
    let dir = trash_dir(&st);
    let mut v: Vec<Note> = fs::read_dir(&dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .filter_map(|e| {
                    let n = e.file_name().to_string_lossy().into_owned();
                    if n.ends_with(".md") { read_note(&dir, &n, &[]) } else { None }
                })
                .collect()
        })
        .unwrap_or_default();
    v.sort_by(|a, b| b.modified.cmp(&a.modified));
    v
}

#[tauri::command]
fn restore_note(st: tauri::State<AppState>, id: String) -> Result<String, String> {
    let dir = st.folder();
    let nid = unique_name(&dir, stem(&id));
    fs::rename(trash_dir(&st).join(&id), dir.join(&nid)).map_err(|e| e.to_string())?;
    Ok(nid)
}

/// "Delete forever" still goes through the system's own trash.
#[tauri::command]
fn delete_forever(st: tauri::State<AppState>, id: String) -> Result<(), String> {
    trash::delete(trash_dir(&st).join(&id)).map_err(|e| e.to_string())
}

#[tauri::command]
fn empty_trash(st: tauri::State<AppState>) -> Result<(), String> {
    let dir = trash_dir(&st);
    if let Ok(rd) = fs::read_dir(&dir) {
        for e in rd.filter_map(|e| e.ok()) {
            if e.path().extension().map(|x| x == "md").unwrap_or(false) {
                trash::delete(e.path()).map_err(|e| e.to_string())?;
            }
        }
    }
    Ok(())
}

fn purge_old_trash(st: &AppState) {
    let Ok(rd) = fs::read_dir(trash_dir(st)) else { return };
    for e in rd.filter_map(|e| e.ok()) {
        let old = e
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .map(|d| d.as_secs() > TRASH_DAYS * 86_400)
            .unwrap_or(false);
        if old {
            let _ = trash::delete(e.path());
        }
    }
}

// ---------------------------------------------------------------- link previews

#[derive(Serialize, Deserialize, Clone, Default)]
struct Preview {
    url: String,
    title: String,
    description: String,
    image: String,
    site: String,
}

fn host_of(url: &str) -> String {
    let rest = url.split("://").nth(1).unwrap_or(url);
    let host = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    host.trim_start_matches("www.").to_string()
}

fn absolutize(link: &str, base: &str) -> String {
    if link.starts_with("http://") || link.starts_with("https://") {
        return link.to_string();
    }
    let scheme = if base.starts_with("http://") { "http" } else { "https" };
    if let Some(r) = link.strip_prefix("//") {
        return format!("{scheme}://{r}");
    }
    let rest = base.split("://").nth(1).unwrap_or(base);
    let host = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    if link.starts_with('/') {
        format!("{scheme}://{host}{link}")
    } else {
        let dir = base.rsplit_once('/').map(|(d, _)| d).unwrap_or(base);
        format!("{dir}/{link}")
    }
}

fn decode_entities(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&nbsp;", " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn parse_meta(html: &str, url: &str, final_url: &str) -> Preview {
    let meta_re = Regex::new(r"(?is)<meta\b[^>]*>").unwrap();
    let attr_re = |name: &str| {
        Regex::new(&format!(r#"(?is)\b{name}\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))"#)).unwrap()
    };
    let (prop_re, name_re, content_re) = (attr_re("property"), attr_re("name"), attr_re("content"));
    let get = |re: &Regex, tag: &str| {
        re.captures(tag)
            .and_then(|c| c.get(1).or(c.get(2)).or(c.get(3)))
            .map(|m| m.as_str().to_string())
    };
    let mut meta: HashMap<String, String> = HashMap::new();
    for m in meta_re.find_iter(html) {
        let tag = m.as_str();
        let key = get(&prop_re, tag).or_else(|| get(&name_re, tag)).map(|k| k.to_lowercase());
        if let (Some(k), Some(c)) = (key, get(&content_re, tag)) {
            meta.entry(k).or_insert_with(|| decode_entities(&c));
        }
    }
    let pick = |keys: &[&str]| {
        keys.iter()
            .find_map(|k| meta.get(*k).filter(|v| !v.is_empty()).cloned())
    };
    let title_tag = Regex::new(r"(?is)<title[^>]*>(.*?)</title>")
        .unwrap()
        .captures(html)
        .map(|c| decode_entities(&c[1]))
        .filter(|t| !t.is_empty());
    let host = host_of(final_url);
    Preview {
        url: url.to_string(),
        title: pick(&["og:title", "twitter:title"]).or(title_tag).unwrap_or_else(|| host.clone()),
        description: pick(&["og:description", "twitter:description", "description"])
            .unwrap_or_default()
            .chars()
            .take(220)
            .collect(),
        image: pick(&["og:image", "og:image:url", "og:image:secure_url", "twitter:image", "twitter:image:src"])
            .map(|i| absolutize(&i, final_url))
            .unwrap_or_default(),
        site: pick(&["og:site_name"]).unwrap_or(host),
    }
}

fn fetch_preview(url: &str) -> Result<Preview, String> {
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(8))
        .redirects(5)
        .build();
    let resp = agent
        .get(url)
        .set("User-Agent", "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0 Safari/537.36")
        .set("Accept", "text/html,application/xhtml+xml,*/*;q=0.8")
        .call()
        .map_err(|e| e.to_string())?;
    let final_url = resp.get_url().to_string();
    let ctype = resp.header("content-type").unwrap_or("").to_lowercase();
    if !ctype.contains("html") {
        let name = final_url.rsplit('/').find(|s| !s.is_empty()).unwrap_or("").to_string();
        return Ok(Preview {
            url: url.to_string(),
            title: if name.is_empty() { host_of(&final_url) } else { name },
            image: if ctype.starts_with("image/") { final_url.clone() } else { String::new() },
            site: host_of(&final_url),
            description: String::new(),
        });
    }
    let mut buf = Vec::new();
    resp.into_reader()
        .take(800_000)
        .read_to_end(&mut buf)
        .map_err(|e| e.to_string())?;
    Ok(parse_meta(&String::from_utf8_lossy(&buf), url, &final_url))
}

/// Title, description and image for a pasted link (cached on disk).
#[tauri::command]
async fn link_preview(app: AppHandle, url: String) -> Result<Preview, String> {
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err("Not a web link".into());
    }
    let st = app.state::<AppState>();
    if let Some(p) = st.previews.lock().unwrap().get(&url).cloned() {
        return Ok(p);
    }
    let u = url.clone();
    let p = tauri::async_runtime::spawn_blocking(move || fetch_preview(&u))
        .await
        .map_err(|e| e.to_string())??;
    let json = {
        let mut cache = st.previews.lock().unwrap();
        cache.insert(url, p.clone());
        serde_json::to_string(&*cache).unwrap_or_default()
    };
    let _ = fs::write(st.cfg_path.with_file_name("previews.json"), json);
    Ok(p)
}

// Window creation must not run on the main thread inside a sync command on
// Windows, so these two are async.
#[tauri::command]
async fn open_sticky(app: AppHandle, id: String) -> Result<(), String> {
    open_sticky_window(&app, &id)
}

#[tauri::command]
async fn new_sticky(app: AppHandle, color: Option<String>) -> Result<String, String> {
    let dir = app.state::<AppState>().folder();
    let id = new_note_file(&dir, &color.unwrap_or_else(|| "yellow".into()), "")?;
    open_sticky_window(&app, &id)?;
    Ok(id)
}

#[tauri::command]
fn show_notes_list(app: AppHandle) {
    show_main(&app);
}

#[derive(Serialize)]
struct SettingsOut {
    folder: String,
    on_top: bool,
    autostart: bool,
}

#[tauri::command]
fn get_settings(app: AppHandle, st: tauri::State<AppState>) -> SettingsOut {
    let s = st.settings.lock().unwrap();
    SettingsOut {
        folder: s.folder.clone(),
        on_top: s.on_top,
        autostart: app.autolaunch().is_enabled().unwrap_or(false),
    }
}

#[tauri::command]
fn set_settings(
    app: AppHandle,
    st: tauri::State<AppState>,
    folder: String,
    on_top: bool,
    autostart: bool,
) -> Result<(), String> {
    let folder = folder.trim().to_string();
    if !PathBuf::from(&folder).is_dir() {
        return Err("That folder doesn't exist.".into());
    }
    let changed = {
        let mut s = st.settings.lock().unwrap();
        let changed = s.folder != folder;
        if changed {
            let _ = fs::remove_file(PathBuf::from(&s.folder).join(MARKER));
            write_marker(Path::new(&folder));
        }
        s.folder = folder;
        s.on_top = on_top;
        changed
    };
    let labels: Vec<String> = st.labels.lock().unwrap().keys().cloned().collect();
    apply_on_top(&app);
    let auto = app.autolaunch();
    let _ = if autostart { auto.enable() } else { auto.disable() };
    if changed {
        for l in &labels {
            if let Some(w) = app.get_webview_window(l) {
                let _ = w.close();
            }
        }
        start_watcher(&app);
    }
    st.persist();
    if changed {
        st.cloud_trigger(cloud::Trigger::Now);
        if let Some(p) = st.phones() {
            p.restart(&st.folder());
        }
    }
    let _ = app.emit("notes-changed", ());
    Ok(())
}

// ---------------------------------------------------------------- phones

// Reads files: runs off the main thread so the window stays responsive.
#[tauri::command(async)]
fn get_phones(st: tauri::State<AppState>) -> Option<phones::PhonesOut> {
    st.phones().map(|p| p.status())
}

#[tauri::command]
fn set_phones_enabled(st: tauri::State<AppState>, enabled: bool) -> Option<phones::PhonesOut> {
    let p = st.phones()?;
    p.set_enabled(enabled, &st.folder());
    st.settings.lock().unwrap().phones = p.settings();
    st.persist();
    Some(p.status())
}

// Reads files: runs off the main thread so the window stays responsive.
#[tauri::command(async)]
fn pair_phone(st: tauri::State<AppState>) -> Result<phones::PairOut, String> {
    st.phones().ok_or("Not ready yet.")?.pair()
}

#[tauri::command]
fn unpair_phone(st: tauri::State<AppState>, id: String) -> Option<phones::PhonesOut> {
    let p = st.phones()?;
    p.unpair(&id);
    Some(p.status())
}

// ---------------------------------------------------------------- sync

/// Written by the Obsidian bridge plugin after every Remotely Save run.
const SYNC_STATUS: &str = ".stickies-sync.json";
/// Written by us when Obsidian is already running; the plugin polls for it,
/// so the sync starts without bringing Obsidian to the front.
const SYNC_REQUEST: &str = ".stickies-sync-request.json";

/// Is Obsidian running? (Windows: ask tasklist, without flashing a console.)
fn obsidian_running() -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::process::Command::new("tasklist")
            .args(["/FI", "IMAGENAME eq Obsidian.exe", "/NH", "/FO", "CSV"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).to_ascii_lowercase().contains("obsidian.exe"))
            .unwrap_or(false)
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("pgrep")
            .args(["-x", "Obsidian"])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }
    // Linux: "obsidian" in the .deb, AppImage, Snap and Flatpak alike.
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        std::process::Command::new("pgrep")
            .args(["-i", "-x", "obsidian"])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }
}

/// The Obsidian bridge's status, from the file the plugin writes.
fn bridge_status(st: &AppState) -> Option<serde_json::Value> {
    let text = fs::read_to_string(st.folder().join(SYNC_STATUS)).ok()?;
    let mut v: serde_json::Value = serde_json::from_str(&text).ok()?;
    v["source"] = "obsidian".into();
    Some(v)
}

/// What the Sync button shows: built-in sync when it is set up, else the
/// Obsidian bridge (hidden when neither is there).
// Reads files: runs off the main thread so the window stays responsive.
#[tauri::command(async)]
fn sync_status(st: tauri::State<AppState>) -> Option<serde_json::Value> {
    if st.cloud_enabled() {
        let s = st.cloud.lock().unwrap().as_ref().map(|c| c.status())?;
        return serde_json::to_value(s).ok();
    }
    bridge_status(&st)
}

fn request_sync_for(app: &AppHandle) -> Result<(), String> {
    let st = app.state::<AppState>();
    if st.cloud_enabled() {
        st.cloud_trigger(cloud::Trigger::Now);
        return Ok(());
    }
    let folder = st.folder();
    let vault = bridge_status(&st)
        .and_then(|v| v.get("vault").and_then(|n| n.as_str()).map(String::from))
        .ok_or("Set up sync in Settings, or use Obsidian with the Vault Stickies Bridge plugin.")?;
    let enc: String = vault
        .bytes()
        .map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{:02X}", b) })
        .collect();
    if obsidian_running() {
        let body = format!("{{\"requested\": {}}}", SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0));
        return fs::write(folder.join(SYNC_REQUEST), body).map_err(|e| e.to_string());
    }
    // Not running: the link starts it; back=1 makes the plugin minimize it after the sync.
    let url = format!("obsidian://vault-stickies?vault={enc}&run=sync&back=1");
    app.opener().open_url(url, None::<&str>).map_err(|e| e.to_string())
}

#[tauri::command]
fn request_sync(app: AppHandle) -> Result<(), String> {
    request_sync_for(&app)
}

// ---------------------------------------------------------------- built-in sync settings

/// Connects the sync worker to the app.
struct AppHost {
    app: AppHandle,
}

impl AppHost {
    fn state_path(app: &AppHandle) -> PathBuf {
        app.state::<AppState>().cfg_path.with_file_name("sync-state.json")
    }
}

impl cloud::Host for AppHost {
    fn job(&self) -> Option<Result<cloud::Job, String>> {
        let st = self.app.state::<AppState>();
        let (folder, cs) = {
            let s = st.settings.lock().unwrap();
            (PathBuf::from(&s.folder), s.cloud.clone())
        };
        if !cs.enabled() {
            // Tell the Obsidian bridge the app no longer syncs this folder.
            vault_stickies_sync::turns::clear_app_flag(&folder);
            return None;
        }
        let secrets = cloud::effective_secrets(&cloud::KeyringStore, &cloud::Secrets::default());
        let side = phones::side_dir(st.cfg_path.parent().unwrap_or(Path::new(".")), &folder);
        Some(cloud::make_job(&folder, &cs, &secrets, &Self::state_path(&self.app)).map(|mut j| {
            j.peer_history = Some(side);
            j
        }))
    }

    fn status_changed(&self, _status: &cloud::Status) {
        let _ = self.app.emit("sync-status", ());
    }

    fn poll(&self) -> Duration {
        let secs = self.app.state::<AppState>().settings.lock().unwrap().cloud.poll_secs;
        Duration::from_secs(if secs == 0 { 30 } else { secs.max(10) })
    }

    fn notes_changed(&self) {
        apply_on_top(&self.app);
        let _ = self.app.emit("notes-changed", ());
    }
}

#[derive(Serialize)]
struct SyncSettingsOut {
    settings: cloud::CloudSettings,
    /// Which passwords are saved (never their values).
    saved: HashMap<&'static str, bool>,
    /// Where the notes folder sits in a vault, for the form's placeholders.
    place: cloud::VaultPlace,
    device: String,
}

#[tauri::command]
fn get_sync_settings(st: tauri::State<AppState>) -> SyncSettingsOut {
    let (folder, settings) = {
        let s = st.settings.lock().unwrap();
        (PathBuf::from(&s.folder), s.cloud.clone())
    };
    let [w, s3, e2e] = cloud::saved_secret_flags(&cloud::KeyringStore);
    SyncSettingsOut {
        settings,
        saved: HashMap::from([("webdav_password", w), ("s3_secret", s3), ("e2e_password", e2e)]),
        place: cloud::vault_place(&folder),
        device: cloud::default_device(),
    }
}

#[tauri::command]
fn set_sync_settings(app: AppHandle, st: tauri::State<AppState>, settings: cloud::CloudSettings, secrets: cloud::Secrets) -> Result<(), String> {
    if settings.enabled() {
        // Catch missing fields now rather than at the first sync.
        let given = cloud::effective_secrets(&cloud::KeyringStore, &secrets);
        cloud::make_job(&st.folder(), &settings, &given, &AppHost::state_path(&app))?;
    }
    cloud::store_secrets(&cloud::KeyringStore, &secrets)?;
    st.settings.lock().unwrap().cloud = settings;
    st.persist();
    st.cloud_trigger(cloud::Trigger::Now);
    let _ = app.emit("sync-status", ());
    Ok(())
}

/// The form's "Test connection": uses what is typed, falling back to saved passwords.
#[tauri::command]
async fn test_sync(app: AppHandle, settings: cloud::CloudSettings, secrets: cloud::Secrets) -> Result<String, String> {
    let folder = app.state::<AppState>().folder();
    let state_path = AppHost::state_path(&app);
    tauri::async_runtime::spawn_blocking(move || {
        let given = cloud::effective_secrets(&cloud::KeyringStore, &secrets);
        let job = cloud::make_job(&folder, &settings, &given, &state_path)?;
        cloud::test_connection(&job)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Fills the form from Remotely Sync's "Export settings" link (not saved yet).
#[tauri::command]
fn import_sync_link(st: tauri::State<AppState>, link: String, form: Option<cloud::CloudSettings>) -> Result<cloud::Imported, String> {
    // Merge into what the form shows, so Remotely Save's parts can be imported one after another.
    let current = form.unwrap_or_else(|| st.settings.lock().unwrap().cloud.clone());
    cloud::import_remotely_sync(&link, &current)
}

// ---------------------------------------------------------------- updates

const RELEASES_URL: &str = "https://github.com/apoorvnema/vault-stickies-desktop/releases/latest";

/// The NSIS installer puts `uninstall.exe` next to the app; the portable exe
/// runs from anywhere without it and can't replace itself, so it only links
/// to the download page. The Mac app isn't signed by Apple, so it doesn't
/// update itself either: it links to the new .dmg. Linux packages are updated
/// from the download page too.
fn is_portable() -> bool {
    if !cfg!(windows) {
        return true;
    }
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| !d.join("uninstall.exe").exists()))
        .unwrap_or(true)
}

#[derive(Serialize)]
struct AppInfo {
    version: String,
    portable: bool,
}

#[tauri::command]
fn app_info(app: AppHandle) -> AppInfo {
    AppInfo { version: app.package_info().version.to_string(), portable: cfg!(windows) && is_portable() }
}

#[derive(Serialize, Clone)]
struct UpdateInfo {
    version: String,
    notes: String,
    portable: bool,
}

#[tauri::command]
async fn check_update(app: AppHandle) -> Result<Option<UpdateInfo>, String> {
    if !cfg!(windows) {
        return check_release(app.package_info().version.to_string()).await;
    }
    let update = app.updater().map_err(|e| e.to_string())?.check().await.map_err(|e| e.to_string())?;
    Ok(update.map(|u| UpdateInfo {
        version: u.version.clone(),
        notes: u.body.clone().unwrap_or_default(),
        portable: is_portable(),
    }))
}

#[tauri::command]
async fn install_update(app: AppHandle) -> Result<(), String> {
    if is_portable() {
        return app.opener().open_url(RELEASES_URL, None::<&str>).map_err(|e| e.to_string());
    }
    let Some(update) = app.updater().map_err(|e| e.to_string())?.check().await.map_err(|e| e.to_string())? else {
        return Ok(());
    };
    app.state::<AppState>().persist();
    update.download_and_install(|_, _| {}, || {}).await.map_err(|e| e.to_string())?;
    EXITING.store(true, Ordering::SeqCst);
    app.restart();
}

/// The newest GitHub release, when it is newer than `current` (Mac and
/// Linux, which the Windows updater's `latest.json` doesn't cover).
async fn check_release(current: String) -> Result<Option<UpdateInfo>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let v: serde_json::Value = ureq::get("https://api.github.com/repos/apoorvnema/vault-stickies-desktop/releases/latest")
            .set("User-Agent", "vault-stickies")
            .timeout(Duration::from_secs(15))
            .call()
            .map_err(|e| e.to_string())
            .and_then(|r| serde_json::from_reader(r.into_reader()).map_err(|e| e.to_string()))?;
        let tag = v["tag_name"].as_str().unwrap_or("").trim_start_matches('v').to_string();
        Ok(newer(&tag, &current).then(|| UpdateInfo {
            version: tag,
            notes: v["body"].as_str().unwrap_or("").to_string(),
            portable: true,
        }))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// True when version `a` (e.g. "0.6.0") is newer than `b`.
fn newer(a: &str, b: &str) -> bool {
    let parse = |s: &str| s.split('.').map(|p| p.parse::<u64>().unwrap_or(0)).collect::<Vec<_>>();
    !a.is_empty() && parse(a) > parse(b)
}

/// Quietly look for a new version shortly after start; the board shows a toast.
fn check_update_later(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio_sleep(Duration::from_secs(15)).await;
        if let Ok(Some(info)) = check_update(app.clone()).await {
            let _ = app.emit("update-available", info);
        }
    });
}

async fn tokio_sleep(d: Duration) {
    let _ = tauri::async_runtime::spawn_blocking(move || std::thread::sleep(d)).await;
}

// ---------------------------------------------------------------- app

fn build_tray(app: &tauri::App) -> tauri::Result<()> {
    let open = MenuItemBuilder::with_id("open", "Open notes").build(app)?;
    let new = MenuItemBuilder::with_id("new", "New sticky").build(app)?;
    let show = MenuItemBuilder::with_id("show", "Show stickies").build(app)?;
    let hide = MenuItemBuilder::with_id("hide", "Hide stickies").build(app)?;
    let sync = MenuItemBuilder::with_id("sync", "Sync now").build(app)?;
    let quit = MenuItemBuilder::with_id("quit", "Quit").build(app)?;
    let sep = PredefinedMenuItem::separator(app)?;
    let menu = MenuBuilder::new(app)
        .items(&[&open, &new, &show, &hide, &sync, &sep, &quit])
        .build()?;
    let mut tray = TrayIconBuilder::with_id("tray")
        .tooltip("Vault Stickies")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "open" => show_main(app),
            "new" => {
                let dir = app.state::<AppState>().folder();
                if let Ok(id) = new_note_file(&dir, "yellow", "") {
                    let _ = open_sticky_window(app, &id);
                }
            }
            "show" => set_stickies_visible(app, true),
            "hide" => set_stickies_visible(app, false),
            "sync" => {
                let _ = request_sync_for(app);
            }
            "quit" => {
                EXITING.store(true, Ordering::SeqCst);
                app.state::<AppState>().persist();
                app.exit(0);
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_main(tray.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    tray.build(app)?;
    Ok(())
}

fn on_window_event(window: &tauri::Window, event: &WindowEvent) {
    let label = window.label().to_string();
    let app = window.app_handle();
    if label == "main" {
        if let WindowEvent::CloseRequested { api, .. } = event {
            // Closing the board keeps the app (and its stickies) running in the tray.
            api.prevent_close();
            let _ = window.hide();
        }
        return;
    }
    if !label.starts_with("sticky-") {
        return;
    }
    let st = app.state::<AppState>();
    match event {
        WindowEvent::Moved(_) | WindowEvent::Resized(_) => {
            let id = st.labels.lock().unwrap().get(&label).cloned();
            let (Some(id), Ok(pos), Ok(size), Ok(sf)) =
                (id, window.outer_position(), window.inner_size(), window.scale_factor())
            else {
                return;
            };
            if size.width == 0 || pos.x < -10000 {
                return; // minimized
            }
            let p = pos.to_logical::<f64>(sf);
            let s = size.to_logical::<f64>(sf);
            let rolled_up = st.collapsed.lock().unwrap().contains(&label);
            {
                let mut set = st.settings.lock().unwrap();
                // While rolled up, keep the expanded height.
                let h = match (rolled_up, set.geoms.get(&id)) {
                    (true, Some(g)) => g.h,
                    (true, None) => 320.0,
                    _ => s.height,
                };
                set.geoms.insert(id, Geom { x: p.x, y: p.y, w: s.width, h });
            }
            let due = {
                let mut last = st.last_persist.lock().unwrap();
                let due = last.elapsed().as_millis() > 700;
                if due {
                    *last = Instant::now();
                }
                due
            };
            if due {
                st.persist();
            }
        }
        WindowEvent::Destroyed => {
            st.collapsed.lock().unwrap().remove(&label);
            if EXITING.load(Ordering::SeqCst) {
                return; // keep it in the reopen list
            }
            let id = st.labels.lock().unwrap().remove(&label);
            if let Some(id) = id {
                st.settings.lock().unwrap().open.retain(|o| o != &id);
            }
            st.persist();
            let _ = app.emit("stickies-changed", ());
        }
        _ => {}
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // Wayland lets no app place its windows or keep them on top, which is what
    // stickies are for. XWayland does, so use it when it's there.
    #[cfg(target_os = "linux")]
    if std::env::var_os("GDK_BACKEND").is_none() && std::env::var_os("DISPLAY").is_some() {
        std::env::set_var("GDK_BACKEND", "x11");
    }
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            match parse_launch(&args) {
                Some(l) => run_launch(app, l),
                None => show_main(app),
            }
        }))
        .plugin(tauri_plugin_autostart::init(
            MacosLauncher::LaunchAgent,
            Some(vec!["--hidden"]),
        ))
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_deep_link::init())
        .setup(|app| {
            let cfg_path = app.path().app_config_dir()?.join("settings.json");
            let saved: Settings = fs::read_to_string(&cfg_path)
                .ok()
                .and_then(|t| serde_json::from_str(&t).ok())
                .unwrap_or_default();
            let reopen = saved.open.clone();
            let previews: HashMap<String, Preview> = fs::read_to_string(cfg_path.with_file_name("previews.json"))
                .ok()
                .and_then(|t| serde_json::from_str(&t).ok())
                .unwrap_or_default();
            app.manage(AppState {
                settings: Mutex::new(Settings { open: vec![], ..saved }),
                cfg_path,
                labels: Mutex::new(HashMap::new()),
                collapsed: Mutex::new(HashSet::new()),
                watcher: Mutex::new(None),
                last_persist: Mutex::new(Instant::now()),
                previews: Mutex::new(previews),
                cloud: Mutex::new(None),
                phones: Mutex::new(None),
            });
            // The sync worker idles until built-in sync is set up.
            let worker = cloud::CloudSync::start(std::sync::Arc::new(AppHost { app: app.handle().clone() }));
            *app.state::<AppState>().cloud.lock().unwrap() = Some(worker);
            // Phones: the paired list is saved whenever a phone pairs or shows up.
            {
                let st = app.state::<AppState>();
                let h = app.handle().clone();
                let on_change: std::sync::Arc<phones::OnChange> = std::sync::Arc::new(move |list: Vec<phones::Paired>| {
                    let st = h.state::<AppState>();
                    st.settings.lock().unwrap().phones.devices = list;
                    st.persist();
                    let _ = h.emit("phones-changed", ());
                });
                let cfg_dir = st.cfg_path.parent().map(Path::to_path_buf).unwrap_or_default();
                let saved = st.settings.lock().unwrap().phones.clone();
                let p = std::sync::Arc::new(phones::Phones::new(cfg_dir, &saved, on_change));
                // Starting the server can take a moment (certificate, mDNS); keep startup quick.
                let (p2, folder) = (p.clone(), st.folder());
                std::thread::spawn(move || p2.restart(&folder));
                *st.phones.lock().unwrap() = Some(p);
            }
            let handle = app.handle().clone();
            // First run on a PC without Obsidian: make the default notes folder.
            let _ = fs::create_dir_all(app.state::<AppState>().folder());
            purge_old_trash(&app.state::<AppState>());
            start_watcher(&handle);
            let dir = app.state::<AppState>().folder();
            for id in reopen {
                if dir.join(&id).exists() {
                    let _ = open_sticky_window(&handle, &id);
                }
            }
            write_marker(&dir);
            // Let Obsidian (and anything else) open vaultstickies:// links. The
            // installer registers the scheme too; this covers the portable exe.
            #[cfg(windows)]
            {
                use tauri_plugin_deep_link::DeepLinkExt;
                let _ = app.deep_link().register_all();
            }
            // The .deb and .rpm register the scheme; an AppImage has to do it itself.
            #[cfg(target_os = "linux")]
            if std::env::var_os("APPIMAGE").is_some() {
                use tauri_plugin_deep_link::DeepLinkExt;
                let _ = app.deep_link().register_all();
            }
            // macOS hands links to the running app as events, not arguments.
            #[cfg(target_os = "macos")]
            {
                use tauri_plugin_deep_link::DeepLinkExt;
                let h = handle.clone();
                app.deep_link().on_open_url(move |ev| {
                    for url in ev.urls() {
                        if let Some(l) = parse_link(url.as_str()) {
                            run_launch(&h, l);
                        }
                    }
                });
            }
            let args: Vec<String> = std::env::args().collect();
            let launch = parse_launch(&args);
            if launch.is_some() || args.iter().any(|a| a == "--hidden") {
                // Started from Obsidian (or at sign-in): only show what was asked for.
                if let Some(w) = app.get_webview_window("main") {
                    let _ = w.hide();
                }
            }
            if let Some(l) = launch {
                run_launch(&handle, l);
            }
            build_tray(app)?;
            check_update_later(&handle);
            Ok(())
        })
        .on_window_event(on_window_event)
        .invoke_handler(tauri::generate_handler![
            list_notes,
            get_note,
            my_note,
            create_note,
            save_note,
            delete_note,
            open_sticky,
            new_sticky,
            show_notes_list,
            set_order,
            set_pinned,
            set_collapsed,
            list_trash,
            restore_note,
            delete_forever,
            empty_trash,
            link_preview,
            get_settings,
            set_settings,
            app_info,
            check_update,
            install_update,
            sync_status,
            get_phones,
            set_phones_enabled,
            pair_phone,
            unpair_phone,
            request_sync,
            get_sync_settings,
            set_sync_settings,
            test_sync,
            import_sync_link
        ])
        .build(tauri::generate_context!())
        .expect("error while building Vault Stickies")
        .run(|_app, event| {
            if let RunEvent::ExitRequested { api, code, .. } = event {
                // Stay in the tray when the last window closes; only Quit exits.
                if code.is_none() && !EXITING.load(Ordering::SeqCst) {
                    api.prevent_exit();
                }
            }
        });
}

#[cfg(test)]
mod tests {

    #[test]
    fn compares_versions() {
        assert!(newer("0.6.0", "0.5.0"));
        assert!(newer("0.10.0", "0.9.3"));
        assert!(!newer("0.5.0", "0.5.0"));
        assert!(!newer("0.4.9", "0.5.0"));
        assert!(!newer("", "0.5.0"));
    }
    use super::*;

    #[test]
    fn round_trip_keeps_frontmatter_and_auto_links() {
        let src = "---\ncolor: blue\naliases:\n  - X\n---\n\nHello\n- [ ] task\n\n%% auto-links:start %%\n\n---\n**Topics:** [[Hubs/A|A]]\n%% auto-links:end %%\n";
        let mut p = parse(src);
        assert_eq!(p.body, "Hello\n- [ ] task");
        assert!(p.tail.starts_with(AL_START));
        p.body = "Changed".into();
        fm_set(&mut p.fm, "color", "pink");
        let out = compose(&p);
        assert!(out.contains("color: pink"));
        assert!(out.contains("aliases:\n  - X"));
        assert!(out.contains("Changed\n\n%% auto-links:start %%"));
        assert!(out.ends_with("%% auto-links:end %%\n"));
    }

    #[test]
    fn titles_skip_markdown() {
        assert_eq!(title_of("\n**LHR**\nmore", "x.md"), "LHR");
        assert_eq!(title_of("- [ ] buy milk", "x.md"), "buy milk");
        assert_eq!(title_of("", "Note.md"), "Note");
        assert_eq!(safe_name("a/b: c?"), "ab c");
    }

    #[test]
    fn meta_parsing() {
        let html = r#"<html><head><title>Fallback</title>
            <meta property="og:title" content="Rust &amp; Tauri">
            <meta name='description' content='A  short
               summary'>
            <meta content="/img/card.png" property="og:image"></head></html>"#;
        let p = parse_meta(html, "https://www.example.com/a/b", "https://www.example.com/a/b");
        assert_eq!(p.title, "Rust & Tauri");
        assert_eq!(p.description, "A short summary");
        assert_eq!(p.image, "https://www.example.com/img/card.png");
        assert_eq!(p.site, "example.com");
        assert_eq!(absolutize("//cdn.x/y.png", "https://a.com/"), "https://cdn.x/y.png");
    }

    #[test]
    fn no_frontmatter_file() {
        let p = parse("just text\n");
        assert!(p.fm.is_empty());
        assert_eq!(p.body, "just text");
    }

    #[test]
    fn deep_links() {
        assert!(matches!(parse_link("vaultstickies://board"), Some(Launch::Board)));
        assert!(matches!(parse_link("vaultstickies://show/"), Some(Launch::ShowStickies)));
        match parse_link("vaultstickies://open?note=My%20Note%20%C3%A9.md") {
            Some(Launch::Open(n)) => assert_eq!(n, "My Note é.md"),
            _ => panic!("open link"),
        }
        let args = vec!["exe".to_string(), "vaultstickies://new".to_string()];
        assert!(matches!(parse_launch(&args), Some(Launch::New)));
    }

    #[test]
    fn launch_args() {
        let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(parse_launch(&a(&["exe"])), None);
        assert_eq!(parse_launch(&a(&["exe", "--hidden"])), None);
        assert_eq!(parse_launch(&a(&["exe", "--new"])), Some(Launch::New));
        assert_eq!(parse_launch(&a(&["exe", "--board"])), Some(Launch::Board));
        assert_eq!(parse_launch(&a(&["exe", "--open", "A b.md"])), Some(Launch::Open("A b.md".into())));

        let dir = std::env::temp_dir().join(format!("vs-launch-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("Note.md"), "x").unwrap();
        assert_eq!(note_id_from(&dir, "Note.md").as_deref(), Some("Note.md"));
        assert_eq!(note_id_from(&dir, "Note").as_deref(), Some("Note.md"));
        assert_eq!(note_id_from(&dir, &dir.join("Note.md").to_string_lossy()).as_deref(), Some("Note.md"));
        assert_eq!(note_id_from(&dir, "Missing.md"), None);
        assert_eq!(note_id_from(&dir, &std::env::temp_dir().join("Note.md").to_string_lossy()), None);
        let _ = fs::remove_dir_all(&dir);
    }

    fn base(body: &str) -> Base {
        Base { body: body.into(), color: "yellow".into() }
    }

    fn body_of(dir: &Path, id: &str) -> String {
        parse(&fs::read_to_string(dir.join(id)).unwrap()).body
    }

    /// The note was changed in Obsidian while a sticky had it open.
    #[test]
    fn saving_merges_edits_made_outside() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();
        let shown = "- [ ] milk\n- [ ] eggs\n- [ ] bread";
        let outside = "---\ncolor: blue\naliases: [Shop]\n---\n- [ ] milk\n- [ ] eggs\n- [ ] bread\n- [ ] tea\n";
        fs::write(dir.join("Shop.md"), outside).unwrap();

        let sent = "- [ ] eggs\n- [ ] bread\n- [x] milk";
        let (saved, changed) = write_note(&dir, "Shop.md", sent, Some("yellow"), Some(&base(shown))).unwrap();
        assert!(changed && saved.copy.is_none());
        assert_eq!(saved.body, "- [ ] eggs\n- [ ] bread\n- [ ] tea\n- [x] milk");
        assert_eq!(body_of(&dir, "Shop.md"), saved.body);
        // The color and property set outside stay too.
        assert_eq!(saved.color, "blue");
        assert!(fs::read_to_string(dir.join("Shop.md")).unwrap().contains("aliases: [Shop]"));

        // The sticky typed on before it saw the merge: its next save still knows only its own text.
        let (again, _) = write_note(&dir, "Shop.md", "- [x] eggs\n- [ ] bread\n- [x] milk", Some("yellow"), Some(&base(sent))).unwrap();
        assert_eq!(again.body, "- [x] eggs\n- [ ] bread\n- [ ] tea\n- [x] milk");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
    }

    #[test]
    fn saving_over_an_edit_of_the_same_line_keeps_both() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();
        fs::write(dir.join("N.md"), "---\ncolor: pink\n---\ncall mum tonight\n").unwrap();
        let (saved, _) = write_note(&dir, "N.md", "call mum at 6", Some("yellow"), Some(&base("call mum"))).unwrap();
        let copy = saved.copy.unwrap();
        assert!(copy.starts_with("N (conflict "), "{copy}");
        assert_eq!(body_of(&dir, "N.md"), "call mum at 6");
        assert_eq!(body_of(&dir, &copy), "call mum tonight");
        assert!(fs::read_to_string(dir.join(&copy)).unwrap().contains("color: pink"));
    }

    #[test]
    fn saving_without_outside_edits_writes_the_text_as_is() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();
        fs::write(dir.join("N.md"), "---\ncolor: yellow\n---\n\none\ntwo\n").unwrap();
        // Empty lines around the text are not an outside edit.
        let (saved, changed) = write_note(&dir, "N.md", "\none", Some("green"), Some(&base("\none\ntwo\n"))).unwrap();
        assert!(changed && saved.copy.is_none());
        assert_eq!((saved.body.as_str(), saved.color.as_str()), ("\none", "green"));
        // Only the color changed here: text from outside stays.
        fs::write(dir.join("N.md"), "---\ncolor: green\n---\none\nmore\n").unwrap();
        let (saved, changed) = write_note(&dir, "N.md", "one", Some("pink"), Some(&Base { body: "one".into(), color: "green".into() })).unwrap();
        assert!(!changed);
        assert_eq!((saved.body.as_str(), saved.color.as_str()), ("one\nmore", "pink"));
        // Deleted outside while being edited: the edit wins.
        fs::remove_file(dir.join("N.md")).unwrap();
        let (saved, _) = write_note(&dir, "N.md", "two", Some("pink"), Some(&base("one"))).unwrap();
        assert_eq!((body_of(&dir, "N.md").as_str(), saved.color.as_str()), ("two", "pink"));
    }

    #[test]
    fn an_unreadable_note_is_not_overwritten() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();
        fs::write(dir.join("N.md"), [0xff, 0xfe, 0x41]).unwrap();
        assert!(write_note(&dir, "N.md", "new", None, None).is_err());
        assert_eq!(fs::read(dir.join("N.md")).unwrap(), [0xff, 0xfe, 0x41]);
    }
}
