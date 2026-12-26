//! Window, tabs and toolbar.

use crate::icons::{self, Icon};
use crate::page::{self, Command, Handle, Key, Shared, Update};
use crate::paint::{Bitmap, Painter};
use eframe::egui;
use eframe::egui::vec2;
use rz_css::Cursor;
use rz_layout::{DisplayList, Fonts, Source};
use rz_net::Url;
use rz_store::Store;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};

struct Tab {
    id: u64,
    handle: Handle,
    updates: Receiver<Update>,
    address: String,
    url: String,
    title: String,
    can_back: bool,
    can_forward: bool,
    loading: bool,
    list: DisplayList,
    images: HashMap<Source, Bitmap>,
    scroll: f32,
    console: Vec<(String, String)>,
    source: String,
    notice: Option<String>,
    /// Bumped whenever the texture needs repainting for this tab.
    version: u64,
    document: u64,
    viewport: (f32, f32),
    bookmarked: bool,
    /// Where the pointer was last reported, in page coordinates.
    pointer: Option<(f32, f32)>,
    cursor: Cursor,
    hovered_link: Option<String>,
}

struct Screenshot {
    path: PathBuf,
    /// When the last change was seen.
    settled: std::time::Instant,
    started: std::time::Instant,
}

struct App {
    shared: Arc<Shared>,
    painter: Painter,
    tabs: Vec<Tab>,
    active: usize,
    next_id: u64,
    focus_address: bool,
    dev_tools: bool,
    show_source: bool,
    /// (tab, version, document, scroll, size, scale) last painted.
    painted: Option<(u64, u64, u64, f32, (i32, i32), f32)>,
    screenshot: Option<Screenshot>,
    applied: Option<(page::Settings, bool)>,
    /// What the desktop asks for: 0 unknown, 1 dark, 2 light.
    desktop_theme: Arc<AtomicU8>,
    _runtime: tokio::runtime::Runtime,
}

/// Follow the desktop's colour scheme through the settings portal, which KDE,
/// GNOME and others provide. Stays 0 where there is none.
fn watch_desktop_theme(ctx: egui::Context) -> Arc<AtomicU8> {
    let theme = Arc::new(AtomicU8::new(0));
    #[cfg(target_os = "linux")]
    {
        let shared = theme.clone();
        let read = || {
            let out = std::process::Command::new("gdbus")
                .args(["call", "--session", "--timeout", "2", "--dest", "org.freedesktop.portal.Desktop"])
                .args(["--object-path", "/org/freedesktop/portal/desktop"])
                .args(["--method", "org.freedesktop.portal.Settings.Read", "org.freedesktop.appearance", "color-scheme"])
                .output()
                .ok()
                .filter(|o| o.status.success())?;
            let text = String::from_utf8_lossy(&out.stdout);
            // 1 prefers dark; 2 prefers light; 0 has no preference, meaning light.
            Some(if text.contains("uint32 1") { 1 } else { 2 })
        };
        // Read once before the first frame, then watch for changes.
        shared.store(read().unwrap_or(0), Ordering::Relaxed);
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(std::time::Duration::from_secs(3));
                let Some(now) = read() else { return };
                if shared.swap(now, Ordering::Relaxed) != now {
                    ctx.request_repaint();
                }
            }
        });
    }
    theme
}

/// Turn address bar input into a URL: a URL, a host name, or a search.
pub fn parse_address(input: &str) -> Option<Url> {
    let input = input.trim();
    if input.is_empty() {
        return None;
    }
    if let Some(path) = Some(input).filter(|i| i.starts_with('/')) {
        return Url::from_file_path(path).ok();
    }
    let host_like = !input.contains(' ')
        && (input.starts_with("localhost") || input.split(['/', '?', '#']).next().is_some_and(|h| h.contains('.')));
    if let Ok(url) = Url::parse(input) {
        if matches!(url.scheme(), "http" | "https" | "file" | "about" | "data" | "rhyzen") {
            return Some(url);
        }
    }
    if host_like {
        let scheme = if input.starts_with("localhost") || input.starts_with("127.") { "http" } else { "https" };
        return Url::parse(&format!("{scheme}://{input}")).ok();
    }
    Url::parse_with_params("https://duckduckgo.com/html/", [("q", input)]).ok()
}

fn profile_path() -> Option<PathBuf> {
    let base = if cfg!(windows) {
        PathBuf::from(std::env::var_os("APPDATA")?)
    } else if cfg!(target_os = "macos") {
        crate::download::home_dir()?.join("Library/Application Support")
    } else {
        match std::env::var_os("XDG_DATA_HOME") {
            Some(v) => PathBuf::from(v),
            None => crate::download::home_dir()?.join(".local/share"),
        }
    };
    let dir = base.join("rhyzen");
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir.join("profile.redb"))
}

pub fn run(args: Vec<String>) -> Result<(), String> {
    let mut screenshot = None;
    let mut start = None;
    let mut args = args.into_iter();
    while let Some(a) = args.next() {
        match &*a {
            "--screenshot" => screenshot = Some(PathBuf::from(args.next().ok_or("--screenshot needs a path")?)),
            _ => start = parse_address(&a),
        }
    }
    // Before any thread starts: the limits are inherited by new threads only.
    if std::env::var_os("RHYZEN_NO_SANDBOX").is_none() {
        let shots = screenshot.as_ref().map(|p| match p.parent() {
            Some(dir) if !dir.as_os_str().is_empty() => dir,
            _ => std::path::Path::new("."),
        });
        match crate::sandbox::restrict(shots) {
            Ok(what) => log::info!("sandbox: {what}"),
            Err(e) => eprintln!("rhyzen: running without a sandbox: {e}"),
        }
    }
    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build().map_err(|e| e.to_string())?;
    let started = std::time::Instant::now();
    let phase = move |name: &str| {
        if std::env::var_os("RHYZEN_TIMING").is_some() {
            eprintln!("startup {name} {:.1} ms", started.elapsed().as_secs_f64() * 1000.0);
        }
    };
    let fonts = Arc::new(Mutex::new(Fonts::system()?));
    phase("fonts");
    // A screenshot run must not touch the user's profile.
    let store = profile_path().filter(|_| screenshot.is_none()).and_then(|p| match Store::open(&p) {
        Ok(s) => Some(s),
        Err(e) => {
            eprintln!("rhyzen: profile unavailable, history will not be saved: {e}");
            None
        }
    });
    let shared = Arc::new(Shared::new(fonts.clone(), store, runtime.handle().clone()));
    let options = eframe::NativeOptions {
        renderer: eframe::Renderer::Glow,
        viewport: egui::ViewportBuilder::default().with_title("Rhyzen").with_app_id("rhyzen").with_inner_size([1100.0, 760.0]),
        ..Default::default()
    };
    phase("store");
    eframe::run_native(
        "rhyzen",
        options,
        Box::new(move |cc| {
            phase("window");
            let painter = Painter::new(cc, fonts)?;
            phase("renderer");
            let mut app = App {
                shared,
                painter,
                tabs: Vec::new(),
                active: 0,
                next_id: 0,
                focus_address: start.is_none(),
                dev_tools: false,
                show_source: false,
                painted: None,
                applied: None,
                desktop_theme: watch_desktop_theme(cc.egui_ctx.clone()),
                screenshot: screenshot.map(|path| Screenshot { path, settled: std::time::Instant::now(), started: std::time::Instant::now() }),
                _runtime: runtime,
            };
            let url = start.or_else(|| parse_address("about:newtab")).ok_or("bad start URL")?;
            app.open(&cc.egui_ctx, url);
            phase("first tab");
            Ok(Box::new(app))
        }),
    )
    .map_err(|e| e.to_string())
}

impl App {
    fn open(&mut self, ctx: &egui::Context, url: Url) {
        let (tx, updates) = channel();
        let ctx = ctx.clone();
        let handle = match page::spawn(self.shared.clone(), tx, move || ctx.request_repaint()) {
            Ok(h) => h,
            Err(e) => {
                eprintln!("rhyzen: cannot start a tab: {e}");
                return;
            }
        };
        self.next_id += 1;
        let address = if url.as_str() == "about:newtab" { String::new() } else { url.to_string() };
        handle.send(Command::Navigate(url));
        self.tabs.push(Tab {
            id: self.next_id,
            handle,
            updates,
            address,
            url: String::new(),
            title: String::new(),
            can_back: false,
            can_forward: false,
            loading: true,
            list: DisplayList::default(),
            images: HashMap::new(),
            scroll: 0.0,
            console: Vec::new(),
            source: String::new(),
            notice: None,
            version: 0,
            document: 0,
            viewport: (0.0, 0.0),
            bookmarked: false,
            pointer: None,
            cursor: Cursor::Auto,
            hovered_link: None,
        });
        self.active = self.tabs.len() - 1;
    }

    fn close(&mut self, ctx: &egui::Context, index: usize) {
        self.tabs.remove(index);
        if self.tabs.is_empty() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        if self.active > index {
            self.active -= 1;
        }
        self.active = self.active.min(self.tabs.len() - 1);
    }

    fn receive(&mut self, ctx: &egui::Context) {
        for (i, tab) in self.tabs.iter_mut().enumerate() {
            while let Ok(update) = tab.updates.try_recv() {
                if let Some(s) = self.screenshot.as_mut().filter(|s| s.started.elapsed().as_secs() < 15) {
                    s.settled = std::time::Instant::now();
                }
                match update {
                    Update::Frame { list, images, new_document } => {
                        tab.list = *list;
                        tab.images = images;
                        tab.version += 1;
                        if new_document {
                            tab.scroll = 0.0;
                            tab.document += 1;
                        }
                    }
                    Update::Location { url, title, can_back, can_forward } => {
                        if url != tab.url {
                            tab.address = if url == "about:newtab" { String::new() } else { url.clone() };
                        }
                        (tab.url, tab.title, tab.can_back, tab.can_forward) = (url, title, can_back, can_forward);
                        tab.bookmarked = self.shared.store.as_ref().and_then(|s| s.bookmarks().ok()).is_some_and(|b| b.iter().any(|b| b.0 == tab.url));
                        if i == self.active {
                            let title = if tab.title.is_empty() { "Rhyzen".to_owned() } else { format!("{} — Rhyzen", tab.title) };
                            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title));
                        }
                    }
                    Update::Loading(l) => {
                        tab.loading = l;
                        if l {
                            tab.notice = None;
                            tab.console.clear();
                        }
                    }
                    Update::Console(lines) => {
                        if self.screenshot.is_some() {
                            for (level, message) in &lines {
                                eprintln!("console.{level}: {message}");
                            }
                        }
                        tab.console.extend(lines);
                        let extra = tab.console.len().saturating_sub(1000);
                        tab.console.drain(..extra);
                    }
                    Update::Source(s) => tab.source = s,
                    Update::Hover { cursor, link } => (tab.cursor, tab.hovered_link) = (cursor, link),
                    Update::Notice(n) => tab.notice = Some(n),
                }
            }
        }
    }

    fn shortcuts(&mut self, ctx: &egui::Context) {
        use egui::{Key as K, Modifiers as M};
        let pressed = |m: M, k: K| ctx.input_mut(|i| i.consume_key(m, k));
        if pressed(M::COMMAND, K::T) {
            if let Some(url) = parse_address("about:newtab") {
                self.open(ctx, url);
                self.focus_address = true;
            }
        }
        if pressed(M::COMMAND, K::W) && !self.tabs.is_empty() {
            self.close(ctx, self.active);
        }
        if pressed(M::COMMAND, K::L) {
            self.focus_address = true;
        }
        if pressed(M::NONE, K::F12) {
            self.dev_tools = !self.dev_tools;
        }
        let Some(tab) = self.tabs.get(self.active) else { return };
        if tab.loading && pressed(M::NONE, K::Escape) {
            tab.handle.send(Command::Stop);
        }
        if pressed(M::COMMAND, K::R) || pressed(M::NONE, K::F5) {
            tab.handle.send(Command::Reload);
        }
        if pressed(M::ALT, K::ArrowLeft) {
            tab.handle.send(Command::Back);
        }
        if pressed(M::ALT, K::ArrowRight) {
            tab.handle.send(Command::Forward);
        }
        if pressed(M::COMMAND, K::D) {
            self.bookmark();
        }
    }

    fn bookmark(&mut self) {
        let Some(tab) = self.tabs.get_mut(self.active) else { return };
        let Some(store) = &self.shared.store else {
            tab.notice = Some("No profile: bookmarks cannot be saved".into());
            return;
        };
        tab.notice = Some(match store.toggle_bookmark(&tab.url, &tab.title) {
            Ok(added) => {
                tab.bookmarked = added;
                if added { "Bookmarked".into() } else { "Bookmark removed".into() }
            }
            Err(e) => format!("Bookmark failed: {e}"),
        });
    }

    /// Follow the theme and reading settings, and redraw pages when they change.
    fn apply_settings(&mut self, ctx: &egui::Context) {
        let settings = *self.shared.settings.lock().unwrap_or_else(|e| e.into_inner());
        let desktop = self.desktop_theme.load(Ordering::Relaxed);
        let dark = match settings.theme {
            // Wayland does not report a theme to the window, so ask the desktop.
            page::Theme::System => match desktop {
                0 => ctx.system_theme() == Some(egui::Theme::Dark),
                d => d == 1,
            },
            theme => theme == page::Theme::Dark,
        };
        if self.applied != Some((settings, dark)) {
            ctx.set_theme(if dark { egui::ThemePreference::Dark } else { egui::ThemePreference::Light });
        }
        if self.applied != Some((settings, dark)) {
            rz_css::DARK.store(dark, std::sync::atomic::Ordering::Relaxed);
            // The settings page is rebuilt so that it shows the new choice.
            for tab in &self.tabs {
                let own = tab.url.starts_with("rhyzen:") && self.applied.is_some();
                tab.handle.send(if own { Command::Reload } else { Command::Redraw });
            }
            self.applied = Some((settings, dark));
        }
    }

    fn new_tab(&mut self, ctx: &egui::Context) {
        if let Some(url) = parse_address("about:newtab") {
            self.open(ctx, url);
            self.focus_address = true;
        }
    }

    fn tab_strip(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let (mut close, mut add) = (None, false);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            let count = self.tabs.len().max(1) as f32;
            let width = ((ui.available_width() - 40.0) / count - 2.0).clamp(40.0, 220.0);
            for (i, tab) in self.tabs.iter().enumerate() {
                let active = i == self.active;
                let (rect, response) = ui.allocate_exact_size(vec2(width, 32.0), egui::Sense::click());
                let visuals = ui.visuals();
                let fill = if active {
                    visuals.panel_fill
                } else if ui.rect_contains_pointer(rect) {
                    visuals.widgets.hovered.weak_bg_fill
                } else {
                    egui::Color32::TRANSPARENT
                };
                ui.painter().rect_filled(rect, egui::CornerRadius { nw: 8, ne: 8, sw: 0, se: 0 }, fill);
                let color = if active { visuals.strong_text_color() } else { visuals.weak_text_color() };
                // An untitled page is named by its file, or else its address.
                let name = match &*tab.title {
                    "" if tab.url.is_empty() || tab.url.starts_with("about:") => "New tab",
                    "" => tab.url.trim_end_matches('/').rsplit('/').next().unwrap_or(&tab.url),
                    title => title,
                };
                let closable = width > 70.0 || active;
                let text = egui::Rect::from_min_max(rect.min + vec2(12.0, 0.0), rect.max - vec2(if closable { 28.0 } else { 8.0 }, 0.0));
                let mut job = egui::text::LayoutJob::simple_singleline(name.to_owned(), egui::FontId::proportional(12.5), color);
                job.wrap = egui::text::TextWrapping::truncate_at_width(text.width());
                let galley = ui.painter().layout_job(job);
                ui.painter().galley(egui::pos2(text.left(), text.center().y - galley.size().y / 2.0), galley, color);
                if closable {
                    let button = egui::Rect::from_center_size(egui::pos2(rect.right() - 16.0, rect.center().y), vec2(18.0, 18.0));
                    let hit = ui.interact(button, ui.scope_id().with(("close", tab.id)), egui::Sense::click());
                    if hit.hovered() {
                        ui.painter().rect_filled(button, 4.0, ui.visuals().widgets.active.bg_fill);
                    }
                    icons::paint(ui.painter(), button, Icon::Close, color);
                    if hit.on_hover_text("Close tab (Ctrl+W)").clicked() {
                        close = Some(i);
                    }
                }
                if response.middle_clicked() {
                    close = Some(i);
                } else if response.on_hover_text(name).clicked() {
                    self.active = i;
                }
            }
            add = icons::button(ui, Icon::Plus, 28.0, true, "New tab (Ctrl+T)").clicked();
        });
        if add {
            self.new_tab(&ctx);
        }
        if let Some(i) = close {
            self.close(&ctx, i);
        }
    }

    fn toolbar(&mut self, ui: &mut egui::Ui) {
        let strip = egui::Frame::new().fill(ui.visuals().extreme_bg_color).inner_margin(egui::Margin { left: 8, right: 8, top: 6, bottom: 0 });
        egui::Panel::top("tabs").frame(strip).show_separator_line(false).show(ui, |ui| self.tab_strip(ui));
        let mut bookmark = false;
        let bar = egui::Frame::new().fill(ui.visuals().panel_fill).inner_margin(egui::Margin::symmetric(8, 6));
        egui::Panel::top("toolbar").frame(bar).show(ui, |ui| {
            let Some(tab) = self.tabs.get_mut(self.active) else { return };
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                if icons::button(ui, Icon::Settings, 30.0, true, "Settings").clicked() {
                    if let Some(url) = parse_address("rhyzen://settings") {
                        tab.handle.send(Command::Navigate(url));
                    }
                }
                if icons::button(ui, Icon::Back, 30.0, tab.can_back, "Back (Alt+Left)").clicked() {
                    tab.handle.send(Command::Back);
                }
                if icons::button(ui, Icon::Forward, 30.0, tab.can_forward, "Forward (Alt+Right)").clicked() {
                    tab.handle.send(Command::Forward);
                }
                if tab.loading {
                    if icons::button(ui, Icon::Stop, 30.0, true, "Stop (Esc)").clicked() {
                        tab.handle.send(Command::Stop);
                    }
                } else if icons::button(ui, Icon::Reload, 30.0, true, "Reload (Ctrl+R)").clicked() {
                    tab.handle.send(Command::Reload);
                }
                ui.add_space(4.0);
                let width = (ui.available_width() - 2.0).max(100.0);
                let visuals = ui.visuals();
                let (fill, accent, weak) = (visuals.extreme_bg_color, visuals.selection.stroke.color, visuals.weak_text_color());
                let id = egui::Id::unique("address");
                let focused = ui.memory(|m| m.has_focus(id));
                let pill = egui::Frame::new()
                    .fill(fill)
                    .corner_radius(15.0)
                    .stroke(egui::Stroke::new(1.0, if focused { accent } else { egui::Color32::TRANSPARENT }))
                    .inner_margin(egui::Margin { left: 8, right: 4, top: 2, bottom: 2 });
                pill.show(ui, |ui| {
                    ui.set_width(width - 14.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        let (mark, color, tip) = if tab.url.starts_with("https://") {
                            (Icon::Lock, weak, "Connection is encrypted")
                        } else if tab.url.starts_with("http://") {
                            (Icon::Warning, egui::Color32::from_rgb(220, 140, 40), "Not secure")
                        } else {
                            (Icon::Search, weak, "Search or enter address")
                        };
                        let (rect, response) = ui.allocate_exact_size(vec2(18.0, 26.0), egui::Sense::hover());
                        icons::paint(ui.painter(), rect, mark, color);
                        response.on_hover_text(tip);
                        let edit = egui::TextEdit::singleline(&mut tab.address)
                            .id(id)
                            .frame(egui::Frame::NONE)
                            .align(egui::Align2::LEFT_CENTER)
                            .min_size(vec2(0.0, 26.0))
                            .desired_width(ui.available_width() - 32.0)
                            .hint_text("Search or enter address");
                        let response = ui.add(edit);
                        if std::mem::take(&mut self.focus_address) {
                            response.request_focus();
                        }
                        if response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                            if let Some(url) = parse_address(&tab.address) {
                                tab.handle.send(Command::Navigate(url));
                            }
                        }
                        let star = if tab.bookmarked { Icon::StarFilled } else { Icon::Star };
                        bookmark = icons::button(ui, star, 26.0, true, "Bookmark (Ctrl+D)").clicked();
                    });
                });
            });
            if let Some(notice) = &tab.notice {
                ui.add_space(2.0);
                ui.weak(notice);
            }
            // A sliding bar while the page loads.
            let edge = ui.max_rect().expand2(vec2(8.0, 6.0));
            if tab.loading {
                let t = ui.input(|i| i.time) as f32;
                let w = edge.width() * 0.3;
                let x = edge.left() - w + (t * 0.8).fract() * (edge.width() + w);
                let line = egui::Rect::from_min_size(egui::pos2(x.max(edge.left()), edge.bottom() - 2.0), vec2((x + w).min(edge.right()) - x.max(edge.left()), 2.0));
                ui.painter().rect_filled(line, 1.0, ui.visuals().selection.stroke.color);
                ui.ctx().request_repaint();
            }
        });
        if bookmark {
            self.bookmark();
        }
    }

    fn tools(&mut self, ui: &mut egui::Ui) {
        if !self.dev_tools {
            return;
        }
        egui::Panel::bottom("devtools").resizable(true).default_size(220.0).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.show_source, false, "Console");
                ui.selectable_value(&mut self.show_source, true, "Source");
            });
            let Some(tab) = self.tabs.get(self.active) else { return };
            egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                if self.show_source {
                    let shown: String = tab.source.chars().take(100_000).collect();
                    ui.monospace(shown);
                } else {
                    for (level, message) in &tab.console {
                        let color = match &**level {
                            "error" => egui::Color32::from_rgb(220, 60, 60),
                            "warn" => egui::Color32::from_rgb(200, 140, 0),
                            _ => ui.visuals().text_color(),
                        };
                        ui.colored_label(color, egui::RichText::new(message).monospace());
                    }
                }
            });
        });
    }

    fn page_area(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let Some(tab) = self.tabs.get_mut(self.active) else { return };
        let rect = ui.available_rect_before_wrap();
        let response = ui.allocate_rect(rect, egui::Sense::click());
        let scale = ui.ctx().pixels_per_point();
        let viewport = (rect.width().floor(), rect.height().floor());
        if viewport != tab.viewport {
            tab.viewport = viewport;
            tab.handle.send(Command::Viewport(viewport.0, viewport.1));
        }

        let max_scroll = (tab.list.height - rect.height()).max(0.0);
        if let Some(at) = response.hover_pos() {
            let delta = -ui.input(|i| i.smooth_scroll_delta().y);
            if delta != 0.0 {
                let (x, y) = (at.x - rect.left(), at.y - rect.top() + tab.scroll);
                // The innermost element under the pointer that can still move that way.
                let inner = tab.list.scrollers.iter_mut().rev().find(|s| s.rect.contains(x, y) && if delta > 0.0 { s.offset < s.max - 0.5 } else { s.offset > 0.5 });
                match inner {
                    Some(s) => {
                        tab.handle.send(Command::ScrollElement(s.node, delta));
                        s.offset = (s.offset + delta).clamp(0.0, s.max);
                    }
                    None => tab.scroll += delta,
                }
            }
        }
        if response.has_focus() {
            ui.input(|i| {
                for event in &i.events {
                    match event {
                        egui::Event::Text(t) | egui::Event::Paste(t) => tab.handle.send(Command::Text(t.clone())),
                        egui::Event::Key { key, pressed: true, modifiers, .. } if !modifiers.command && !modifiers.alt => match key {
                            egui::Key::Enter => tab.handle.send(Command::Key(Key::Enter)),
                            egui::Key::Backspace => tab.handle.send(Command::Key(Key::Backspace)),
                            egui::Key::Tab => tab.handle.send(Command::Key(Key::Tab)),
                            egui::Key::ArrowDown => tab.scroll += 40.0,
                            egui::Key::ArrowUp => tab.scroll -= 40.0,
                            egui::Key::PageDown => tab.scroll += rect.height() * 0.9,
                            egui::Key::PageUp => tab.scroll -= rect.height() * 0.9,
                            egui::Key::Home => tab.scroll = 0.0,
                            egui::Key::End => tab.scroll = max_scroll,
                            _ => {}
                        },
                        _ => {}
                    }
                }
            });
            // Keep Tab and the arrows from moving egui's own focus.
            ui.memory_mut(|m| {
                m.set_focus_lock_filter(response.id, egui::EventFilter { tab: true, vertical_arrows: true, horizontal_arrows: true, escape: false });
            });
        }
        tab.scroll = tab.scroll.clamp(0.0, max_scroll);

        let to_page = |p: egui::Pos2| (p.x - rect.left(), p.y - rect.top() + tab.scroll);
        if response.clicked() {
            response.request_focus();
            if let Some(p) = response.interact_pointer_pos() {
                let (x, y) = to_page(p);
                tab.handle.send(Command::Click(x, y));
            }
        }
        let pointer = response.hover_pos().map(to_page);
        if pointer != tab.pointer {
            tab.pointer = pointer;
            tab.handle.send(Command::Hover(pointer));
        }
        if pointer.is_some() {
            ui.ctx().set_cursor_icon(match tab.cursor {
                Cursor::Pointer => egui::CursorIcon::PointingHand,
                Cursor::Text => egui::CursorIcon::Text,
                Cursor::NotAllowed => egui::CursorIcon::NotAllowed,
                Cursor::Grab => egui::CursorIcon::Grab,
                Cursor::Auto | Cursor::Default => egui::CursorIcon::Default,
            });
        }

        let size = ((rect.width() * scale).round() as i32, (rect.height() * scale).round() as i32);
        let key = (tab.id, tab.version, tab.document, tab.scroll, size, scale);
        if self.painted != Some(key) {
            // Images are keyed by node, so they are only valid per document.
            if self.painted.is_none_or(|p| (p.0, p.2) != (key.0, key.2)) {
                self.painter.reset_images();
            }
            self.painter.paint(&tab.list, &tab.images, tab.scroll, size, scale);
            self.painted = Some(key);
        }
        // GL textures are stored bottom row first.
        let uv = egui::Rect::from_min_max(egui::pos2(0.0, 1.0), egui::pos2(1.0, 0.0));
        ui.painter().image(self.painter.texture_id(frame), rect, uv, egui::Color32::WHITE);

        // The address a hovered link leads to.
        if let Some(link) = tab.hovered_link.as_ref().filter(|_| pointer.is_some()) {
            let visuals = ui.visuals();
            let mut job = egui::text::LayoutJob::simple_singleline(link.clone(), egui::FontId::proportional(12.0), visuals.text_color());
            job.wrap = egui::text::TextWrapping::truncate_at_width(rect.width() * 0.6);
            let galley = ui.painter().layout_job(job);
            let size = galley.size() + vec2(16.0, 8.0);
            let label = egui::Rect::from_min_size(egui::pos2(rect.left(), rect.bottom() - size.y), size);
            ui.painter().rect_filled(label, egui::CornerRadius { nw: 0, ne: 6, sw: 0, se: 0 }, visuals.panel_fill);
            ui.painter().galley(label.min + vec2(8.0, 4.0), galley, visuals.text_color());
        }
    }

    fn take_screenshot(&mut self, ctx: &egui::Context) {
        let Some(shot) = &self.screenshot else { return };
        let ready = self.tabs.get(self.active).is_some_and(|t| !t.loading && t.version > 0)
            && shot.settled.elapsed().as_millis() > 5000;
        if !ready && shot.started.elapsed().as_secs() < 30 {
            ctx.request_repaint_after(std::time::Duration::from_millis(50));
            return;
        }
        let (w, h, data) = self.painter.read_pixels();
        match image::save_buffer(&shot.path, &data, w, h, image::ColorType::Rgba8) {
            Ok(()) => println!("saved {}", shot.path.display()),
            Err(e) => eprintln!("rhyzen: screenshot failed: {e}"),
        }
        self.screenshot = None;
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.receive(&ctx);
        self.apply_settings(&ctx);
        self.shortcuts(&ctx);
        self.toolbar(ui);
        self.tools(ui);
        egui::CentralPanel::default().frame(egui::Frame::NONE).show(ui, |ui| self.page_area(ui, frame));
        self.take_screenshot(&ctx);
    }

    fn on_exit(&mut self, _: Option<&eframe::glow::Context>) {
        self.painter.shut_down();
        // Persist localStorage written during this session.
        self.shared.flush_storage();
    }
}

#[cfg(test)]
mod tests {
    use super::parse_address;

    #[test]
    fn address_bar_input() {
        let p = |s| parse_address(s).map(|u| u.to_string()).unwrap_or_default();
        assert_eq!(p("example.com"), "https://example.com/");
        assert_eq!(p("localhost:8000/a"), "http://localhost:8000/a");
        assert_eq!(p("http://x.test"), "http://x.test/");
        assert_eq!(p("rust language"), "https://duckduckgo.com/html/?q=rust+language");
        assert_eq!(p("javascript:alert(1)"), "https://duckduckgo.com/html/?q=javascript%3Aalert%281%29");
    }
}
