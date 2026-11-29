#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    thread,
    time::Duration,
};
use url::Url;
use winit::{
    application::ApplicationHandler,
    dpi::{LogicalSize, PhysicalPosition, PhysicalSize},
    event::{ElementState, WindowEvent},
    event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy},
    keyboard::{Key, ModifiersState},
    window::{Window, WindowId},
};
use wry::{dpi::Position, PageLoadEvent, Rect, WebView, WebViewBuilder};

const TOOLBAR_HEIGHT: u32 = 124;
const UTILITIES_PANEL_EXTRA_HEIGHT: u32 = 170;
const DOWNLOADS_PANEL_WIDTH: u32 = 360;
const DOWNLOADS_PANEL_MAX_HEIGHT: u32 = 430;
const DOWNLOADS_PANEL_TOP: u32 = TOOLBAR_HEIGHT - 28;
const MAX_DOWNLOAD_HISTORY: usize = 20;
const MAX_GIF_PREVIEW_BYTES: u64 = 2 * 1024 * 1024;
const MAX_GIF_PREVIEWS: usize = 3;
const START_URL: &str = "https://www.google.com";
const MAX_LIVE_TABS: usize = 2;
const RELEASES_URL: &str = "https://github.com/03c1xdlkz1/chromee/releases/latest";
const RELEASE_API_URL: &str = "https://api.github.com/repos/03c1xdlkz1/chromee/releases/latest";
const THEMES: [&str; 6] = ["classic", "sakura", "starlight", "aurora", "sunset", "neon"];

#[derive(Debug, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
enum UiAction {
    Navigate { url: String },
    NewTab,
    CloseTab { id: u64 },
    SelectTab { id: u64 },
    Back,
    Forward,
    Reload,
    OpenUpdate,
    SetTheme { theme: String },
    ToggleDownloads,
    OpenDownload { id: u64 },
    OpenDownloadsFolder,
    ToggleBookmark,
    ToggleUtilities,
    SetTelex { enabled: bool },
    OpenFacebook,
}

fn download_panel_bounds(size: PhysicalSize<u32>, scale: f64) -> Rect {
    let margin = (12.0 * scale).round() as u32;
    let top = (DOWNLOADS_PANEL_TOP as f64 * scale).round() as u32;
    let width = ((DOWNLOADS_PANEL_WIDTH as f64 * scale).round() as u32)
        .min(size.width.saturating_sub(margin.saturating_mul(2)))
        .max(1);
    let height = ((DOWNLOADS_PANEL_MAX_HEIGHT as f64 * scale).round() as u32)
        .min(size.height.saturating_sub(top.saturating_add(margin)))
        .max(1);
    Rect {
        position: Position::Physical(PhysicalPosition::new(
            size.width.saturating_sub(width.saturating_add(margin)) as i32,
            top as i32,
        )),
        size: PhysicalSize::new(width, height).into(),
    }
}

#[derive(Debug)]
enum UserEvent {
    Ui(String),
    PageUrl {
        id: u64,
        url: String,
    },
    PageTitle {
        id: u64,
        title: String,
    },
    UpdateCheck(Result<Option<String>, String>),
    DownloadStarted {
        id: u64,
        url: String,
        name: String,
        path: PathBuf,
    },
    DownloadCompleted {
        url: String,
        path: Option<PathBuf>,
        success: bool,
    },
    DropFiles(Vec<PathBuf>),
    DragState(bool),
}

struct Tab {
    id: u64,
    title: String,
    url: String,
    webview: Option<WebView>,
    last_used: u64,
}
#[derive(Debug, Deserialize, Serialize)]
struct SavedSession {
    tabs: Vec<SavedTab>,
    active_tab: Option<u64>,
    #[serde(default = "default_theme")]
    theme: String,
    #[serde(default = "default_telex_enabled")]
    telex_enabled: bool,
}

#[derive(Serialize)]
struct DownloadsPanelState {
    downloads: Vec<ToolbarDownload>,
}

#[derive(Debug, Deserialize, Serialize)]
struct SavedTab {
    id: u64,
    title: String,
    url: String,
}

#[derive(Debug, Deserialize, Serialize)]
struct DownloadRecord {
    id: u64,
    name: String,
    path: PathBuf,
    #[serde(skip)]
    url: String,
    #[serde(skip)]
    preview: Option<String>,
    status: DownloadStatus,
}

#[derive(Debug, Deserialize, Serialize)]
struct Bookmark {
    title: String,
    url: String,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum DownloadStatus {
    InProgress,
    Complete,
    Failed,
}

struct Browser {
    window: Option<Window>,
    toolbar: Option<WebView>,
    download_panel: Option<WebView>,
    tabs: Vec<Tab>,
    active_tab: Option<u64>,
    next_tab_id: u64,
    usage_clock: u64,
    modifiers: ModifiersState,
    theme: String,
    telex_enabled: bool,
    update_message: Option<String>,
    update_available: bool,
    update_check_started: bool,
    downloads_open: bool,
    drag_over: bool,
    downloads: Vec<DownloadRecord>,
    bookmarks: Vec<Bookmark>,
    utilities_open: bool,
    startup_animation_pending: bool,
    download_ids: Arc<AtomicU64>,
    proxy: EventLoopProxy<UserEvent>,
}

impl Browser {
    fn new(proxy: EventLoopProxy<UserEvent>) -> Self {
        Self {
            window: None,
            toolbar: None,
            download_panel: None,
            tabs: Vec::new(),
            active_tab: None,
            next_tab_id: 1,
            usage_clock: 0,
            modifiers: ModifiersState::empty(),
            theme: default_theme(),
            telex_enabled: default_telex_enabled(),
            update_message: Some("Đang kiểm tra cập nhật...".to_owned()),
            update_available: false,
            update_check_started: false,
            downloads_open: false,
            drag_over: false,
            downloads: Vec::new(),
            bookmarks: Vec::new(),
            utilities_open: false,
            startup_animation_pending: true,
            download_ids: Arc::new(AtomicU64::new(1)),
            proxy,
        }
    }

    fn create_tab(&mut self, url: &str) {
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        let Some(webview) = self.create_tab_webview(id, url) else {
            return;
        };
        self.tabs.push(Tab {
            id,
            title: "New tab".to_owned(),
            url: url.to_owned(),
            webview: Some(webview),
            last_used: 0,
        });
        self.activate_tab(id);
    }

    fn create_tab_webview(&mut self, id: u64, url: &str) -> Option<WebView> {
        let window = self.window.as_ref()?;
        let size = window.inner_size();
        let scale = window.scale_factor();
        let toolbar_height = self.toolbar_height(scale);
        let show_startup_animation = self.startup_animation_pending;
        let proxy_for_url = self.proxy.clone();
        let proxy_for_title = self.proxy.clone();
        let proxy_for_download = self.proxy.clone();
        let proxy_for_download_completion = self.proxy.clone();
        let download_ids = Arc::clone(&self.download_ids);
        let startup_script = if show_startup_animation {
            STARTUP_ANIMATION_SCRIPT
        } else {
            ""
        };
        let builder = WebViewBuilder::new()
            .with_bounds(page_bounds(size, toolbar_height))
            .with_visible(false)
            .with_url(url)
            .with_initialization_script(format!(
                "window.__chromeeTelexDefault={};{TELEX_SCRIPT}{startup_script}",
                self.telex_enabled,
            ))
            .with_on_page_load_handler(move |event, page_url| {
                if matches!(event, PageLoadEvent::Finished) {
                    let _ = proxy_for_url.send_event(UserEvent::PageUrl { id, url: page_url });
                }
            })
            .with_document_title_changed_handler(move |title| {
                let _ = proxy_for_title.send_event(UserEvent::PageTitle { id, title });
            })
            .with_download_started_handler(move |url, path| {
                let download_id = download_ids.fetch_add(1, Ordering::Relaxed);
                let suggested_name = path.file_name().and_then(|name| name.to_str());
                match download_target(&url, download_id, suggested_name) {
                    Ok((name, target)) => {
                        *path = target.clone();
                        match proxy_for_download.send_event(UserEvent::DownloadStarted {
                            id: download_id,
                            url,
                            name,
                            path: target,
                        }) {
                            Ok(()) => true,
                            Err(error) => {
                                eprintln!("Could not record browser download: {error}");
                                false
                            }
                        }
                    }
                    Err(error) => {
                        eprintln!("Could not prepare browser download: {error}");
                        false
                    }
                }
            })
            .with_download_completed_handler(move |url, path, success| {
                if let Err(error) = proxy_for_download_completion
                    .send_event(UserEvent::DownloadCompleted { url, path, success })
                {
                    eprintln!("Could not record browser download completion: {error}");
                }
            });

        match builder.build_as_child(window) {
            Ok(webview) => {
                if show_startup_animation {
                    self.startup_animation_pending = false;
                }
                let script = format!("window.__chromeeSetTelexEnabled?.({});", self.telex_enabled);
                if let Err(error) = webview.evaluate_script(&script) {
                    eprintln!("Could not initialize Vietnamese typing conversion: {error}");
                }
                Some(webview)
            }
            Err(error) => {
                eprintln!("Could not create browser tab: {error}");
                None
            }
        }
    }

    fn create_download_panel(&self) -> Option<WebView> {
        let window = self.window.as_ref()?;
        let proxy = self.proxy.clone();
        let drop_proxy = self.proxy.clone();
        let builder = WebViewBuilder::new()
            .with_html(DOWNLOADS_PANEL_HTML)
            .with_bounds(download_panel_bounds(
                window.inner_size(),
                window.scale_factor(),
            ))
            .with_visible(false)
            .with_transparent(true)
            .with_drag_drop_handler(move |event| match event {
                wry::DragDropEvent::Drop { paths, .. } => {
                    if let Err(error) = drop_proxy.send_event(UserEvent::DropFiles(paths)) {
                        eprintln!("Could not open dropped files: {error}");
                    }
                    true
                }
                wry::DragDropEvent::Enter { .. }
                | wry::DragDropEvent::Over { .. }
                | wry::DragDropEvent::Leave => true,
                _ => false,
            })
            .with_ipc_handler(move |request| {
                if let Err(error) = proxy.send_event(UserEvent::Ui(request.body().clone())) {
                    eprintln!("Could not dispatch downloads action: {error}");
                }
            });

        match builder.build_as_child(window) {
            Ok(webview) => Some(webview),
            Err(error) => {
                eprintln!("Could not create downloads panel: {error}");
                None
            }
        }
    }

    fn show_download_panel(&mut self) {
        if self.download_panel.is_none() {
            self.download_panel = self.create_download_panel();
        }
        if let (Some(panel), Some(window)) = (self.download_panel.as_ref(), self.window.as_ref()) {
            if let Err(error) = panel.set_bounds(download_panel_bounds(
                window.inner_size(),
                window.scale_factor(),
            )) {
                eprintln!("Could not position downloads panel: {error}");
            }
            if let Err(error) = panel.set_visible(true) {
                eprintln!("Could not show downloads panel: {error}");
            }
        }
        self.update_download_panel();
    }

    fn update_download_panel(&self) {
        let Some(panel) = self.download_panel.as_ref() else {
            return;
        };
        let state = DownloadsPanelState {
            downloads: self
                .downloads
                .iter()
                .map(|download| ToolbarDownload {
                    id: download.id,
                    name: download.name.clone(),
                    preview: download.preview.clone(),
                    status: match download.status {
                        DownloadStatus::InProgress => "in_progress",
                        DownloadStatus::Complete => "complete",
                        DownloadStatus::Failed => "failed",
                    },
                })
                .collect(),
        };
        match serde_json::to_string(&state) {
            Ok(json) => {
                if let Err(error) =
                    panel.evaluate_script(&format!("window.setDownloadsState({json});"))
                {
                    eprintln!("Could not update downloads panel: {error}");
                }
            }
            Err(error) => eprintln!("Could not serialize downloads panel state: {error}"),
        }
    }

    fn activate_tab(&mut self, id: u64) {
        if !self.tabs.iter().any(|tab| tab.id == id) {
            return;
        }
        let needs_webview = self
            .tabs
            .iter()
            .find(|tab| tab.id == id)
            .is_some_and(|tab| tab.webview.is_none());
        let recreate_download_panel =
            self.downloads_open && (needs_webview || self.active_tab != Some(id));
        if needs_webview {
            let url = self
                .tabs
                .iter()
                .find(|tab| tab.id == id)
                .map(|tab| tab.url.clone())
                .unwrap_or_else(|| START_URL.to_owned());
            let Some(webview) = self.create_tab_webview(id, &url) else {
                return;
            };
            if let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == id) {
                tab.webview = Some(webview);
            }
        }

        self.active_tab = Some(id);
        self.usage_clock = self.usage_clock.wrapping_add(1);
        for tab in &self.tabs {
            if let Some(webview) = &tab.webview {
                if let Err(error) = webview.set_visible(tab.id == id) {
                    eprintln!("Could not change tab visibility: {error}");
                }
            }
        }
        if let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == id) {
            tab.last_used = self.usage_clock;
        }
        self.evict_inactive_tabs();
        self.update_toolbar();
        self.save_session();
        if self.downloads_open {
            if recreate_download_panel {
                self.download_panel = None;
            }
            self.show_download_panel();
        }
    }

    fn evict_inactive_tabs(&mut self) {
        while self.tabs.iter().filter(|tab| tab.webview.is_some()).count() > MAX_LIVE_TABS {
            let candidate = self
                .tabs
                .iter()
                .enumerate()
                .filter(|(_, tab)| Some(tab.id) != self.active_tab)
                .filter(|(_, tab)| tab.webview.is_some())
                .min_by_key(|(_, tab)| tab.last_used)
                .map(|(index, _)| index);
            let Some(index) = candidate else {
                break;
            };
            if let Some(tab) = self.tabs.get_mut(index) {
                tab.webview = None;
            }
        }
    }

    fn close_active_tab(&mut self) {
        let Some(id) = self.active_tab else {
            return;
        };
        self.close_tab(id);
    }

    fn close_tab(&mut self, id: u64) {
        let Some(index) = self.tabs.iter().position(|tab| tab.id == id) else {
            return;
        };

        self.tabs.remove(index);
        if self.active_tab == Some(id) {
            let next_active = self
                .tabs
                .get(index.saturating_sub(1))
                .or_else(|| self.tabs.first())
                .map(|tab| tab.id);
            if let Some(next_active) = next_active {
                self.activate_tab(next_active);
            } else {
                self.active_tab = None;
                self.create_tab(START_URL);
            }
        } else {
            self.update_toolbar();
            self.save_session();
        }
    }

    fn navigate_active(&mut self, address: &str) {
        let normalized = match normalize_address(address) {
            Ok(url) => url,
            Err(error) => {
                eprintln!("Invalid address: {error}");
                return;
            }
        };
        if let Some(tab) = self.active_tab_mut() {
            tab.url = normalized.clone();
            if let Some(webview) = tab.webview.as_ref() {
                if let Err(error) = webview.load_url(&normalized) {
                    eprintln!("Could not navigate to {normalized}: {error}");
                }
            }
        }
        self.update_toolbar();
        self.save_session();
    }

    fn active_tab_mut(&mut self) -> Option<&mut Tab> {
        let id = self.active_tab?;
        self.tabs.iter_mut().find(|tab| tab.id == id)
    }

    fn handle_action(&mut self, action: UiAction) {
        match action {
            UiAction::Navigate { url } => self.navigate_active(&url),
            UiAction::NewTab => self.create_tab(START_URL),
            UiAction::CloseTab { id } => self.close_tab(id),
            UiAction::SelectTab { id } => self.activate_tab(id),
            UiAction::Back => self.navigate_history(HistoryAction::Back),
            UiAction::Forward => self.navigate_history(HistoryAction::Forward),
            UiAction::OpenUpdate => {
                if self.update_available {
                    if let Err(error) = open::that(RELEASES_URL) {
                        eprintln!("Could not open the Chromee release page: {error}");
                        self.update_message = Some("Không mở được trang cập nhật".to_owned());
                        self.update_toolbar();
                    }
                }
            }
            UiAction::SetTheme { theme } => {
                if is_supported_theme(&theme) {
                    self.theme = theme;
                    self.update_toolbar();
                    self.save_session();
                } else {
                    eprintln!("Ignoring unsupported browser theme");
                }
            }
            UiAction::ToggleDownloads => {
                self.downloads_open = !self.downloads_open;
                self.utilities_open = false;
                if self.downloads_open {
                    self.prepare_gif_previews();
                } else {
                    for download in &mut self.downloads {
                        download.preview = None;
                    }
                }
                self.update_toolbar();
                if self.downloads_open {
                    self.show_download_panel();
                } else if let Some(panel) = self.download_panel.as_ref() {
                    if let Err(error) = panel.set_visible(false) {
                        eprintln!("Could not hide downloads panel: {error}");
                    }
                }
            }
            UiAction::OpenDownload { id } => self.open_download(id),
            UiAction::OpenDownloadsFolder => self.open_downloads_folder(),
            UiAction::ToggleBookmark => self.toggle_bookmark(),
            UiAction::ToggleUtilities => {
                self.utilities_open = !self.utilities_open;
                if self.utilities_open && self.downloads_open {
                    self.downloads_open = false;
                    self.hide_download_panel();
                    for download in &mut self.downloads {
                        download.preview = None;
                    }
                }
                if let Some(window) = self.window.as_ref() {
                    self.resize_webviews(window.inner_size());
                }
                self.update_toolbar();
            }
            UiAction::SetTelex { enabled } => self.set_telex_enabled(enabled),
            UiAction::OpenFacebook => {
                self.utilities_open = false;
                if let Some(window) = self.window.as_ref() {
                    self.resize_webviews(window.inner_size());
                }
                self.create_tab("https://www.facebook.com");
            }
            UiAction::Reload => {
                if let Some(tab) = self.active_tab_mut() {
                    if let Some(webview) = tab.webview.as_ref() {
                        if let Err(error) = webview.reload() {
                            eprintln!("Could not reload page: {error}");
                        }
                    }
                }
            }
        }
    }

    fn toggle_bookmark(&mut self) {
        let Some(tab) = self.tabs.iter().find(|tab| Some(tab.id) == self.active_tab) else {
            return;
        };
        let url = tab.url.clone();
        if !is_restorable_url(&url) || url == "about:blank" {
            return;
        }
        if let Some(index) = self
            .bookmarks
            .iter()
            .position(|bookmark| bookmark.url == url)
        {
            self.bookmarks.remove(index);
        } else {
            self.bookmarks.push(Bookmark {
                title: tab.title.clone(),
                url,
            });
        }
        self.save_bookmarks();
        self.update_toolbar();
    }

    fn save_bookmarks(&self) {
        let Some(path) = bookmarks_path() else {
            eprintln!("Could not find a local data directory to save bookmarks");
            return;
        };
        let result = (|| {
            let parent = path.parent().ok_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid bookmarks path")
            })?;
            fs::create_dir_all(parent)?;
            let contents = serde_json::to_vec_pretty(&self.bookmarks)?;
            fs::write(path, contents)
        })();
        if let Err(error) = result {
            eprintln!("Could not save browser bookmarks: {error}");
        }
    }

    fn set_telex_enabled(&mut self, enabled: bool) {
        self.telex_enabled = enabled;
        for tab in &self.tabs {
            if let Some(webview) = tab.webview.as_ref() {
                let script = format!("window.__chromeeSetTelexEnabled?.({enabled});");
                if let Err(error) = webview.evaluate_script(&script) {
                    eprintln!("Could not update Vietnamese typing suggestions: {error}");
                }
            }
        }
        self.update_toolbar();
        self.save_session();
    }

    fn open_dropped_files(&mut self, paths: Vec<PathBuf>) {
        for path in paths {
            if !path.is_file() {
                eprintln!("Ignoring dropped path that is not a regular file");
                continue;
            }
            match Url::from_file_path(&path) {
                Ok(url) => self.create_tab(url.as_str()),
                Err(()) => eprintln!("Could not open dropped file path"),
            }
        }
    }

    fn navigate_history(&mut self, action: HistoryAction) {
        if let Some(tab) = self.active_tab_mut() {
            if let Some(webview) = tab.webview.as_ref() {
                let script = match action {
                    HistoryAction::Back => "history.back()",
                    HistoryAction::Forward => "history.forward()",
                };
                if let Err(error) = webview.evaluate_script(script) {
                    eprintln!("Could not navigate browser history: {error}");
                }
            }
        }
    }

    fn update_toolbar(&self) {
        let (Some(toolbar), Some(active_id)) = (self.toolbar.as_ref(), self.active_tab) else {
            return;
        };
        let state = ToolbarState {
            active_tab: active_id,
            theme: self.theme.clone(),
            telex_enabled: self.telex_enabled,
            is_bookmarked: self
                .tabs
                .iter()
                .find(|tab| tab.id == active_id)
                .is_some_and(|tab| {
                    self.bookmarks
                        .iter()
                        .any(|bookmark| bookmark.url == tab.url)
                }),
            utilities_open: self.utilities_open,
            bookmarks: self
                .bookmarks
                .iter()
                .map(|bookmark| ToolbarBookmark {
                    title: bookmark.title.clone(),
                    url: bookmark.url.clone(),
                })
                .collect(),
            update_message: self.update_message.clone(),
            update_available: self.update_available,
            downloads_open: self.downloads_open,
            drag_over: self.drag_over,
            tabs: self
                .tabs
                .iter()
                .map(|tab| ToolbarTab {
                    id: tab.id,
                    title: tab.title.clone(),
                    url: tab.url.clone(),
                })
                .collect(),
        };
        match serde_json::to_string(&state) {
            Ok(json) => {
                let script = format!("window.setBrowserState({json});");
                if let Err(error) = toolbar.evaluate_script(&script) {
                    eprintln!("Could not update browser toolbar: {error}");
                }
            }
            Err(error) => eprintln!("Could not serialize browser state: {error}"),
        }
        self.update_download_panel();
    }

    fn save_session(&self) {
        let Some(path) = session_path() else {
            eprintln!("Could not find a local data directory to save the browser session");
            return;
        };
        let session = SavedSession {
            tabs: self
                .tabs
                .iter()
                .map(|tab| SavedTab {
                    id: tab.id,
                    title: tab.title.clone(),
                    url: tab.url.clone(),
                })
                .collect(),
            active_tab: self.active_tab,
            theme: self.theme.clone(),
            telex_enabled: self.telex_enabled,
        };
        let result = (|| {
            let parent = path.parent().ok_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid session path")
            })?;
            fs::create_dir_all(parent)?;
            let contents = serde_json::to_vec_pretty(&session)?;
            fs::write(path, contents)
        })();
        if let Err(error) = result {
            eprintln!("Could not save browser session: {error}");
        }
    }

    fn save_downloads(&self) {
        let Some(path) = downloads_history_path() else {
            eprintln!("Could not find a local data directory to save download history");
            return;
        };
        let result = (|| {
            let parent = path.parent().ok_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid downloads path")
            })?;
            fs::create_dir_all(parent)?;
            let contents = serde_json::to_vec_pretty(&self.downloads)?;
            fs::write(path, contents)
        })();
        if let Err(error) = result {
            eprintln!("Could not save download history: {error}");
        }
    }

    fn prepare_gif_previews(&mut self) {
        for download in &mut self.downloads {
            download.preview = None;
        }
        let mut previews = 0;
        for download in &mut self.downloads {
            if previews == MAX_GIF_PREVIEWS {
                break;
            }
            if download.status == DownloadStatus::Complete {
                download.preview = gif_preview(&download.path);
                if download.preview.is_some() {
                    previews += 1;
                }
            }
        }
    }

    fn restore_downloads(&mut self) {
        let Some(downloads) = load_downloads() else {
            return;
        };
        let max_id = downloads
            .iter()
            .map(|download| download.id)
            .max()
            .unwrap_or(0);
        self.download_ids
            .store(max_id.saturating_add(1).max(1), Ordering::Relaxed);
        self.downloads = downloads
            .into_iter()
            .map(|mut download| {
                if download.status == DownloadStatus::InProgress {
                    download.status = DownloadStatus::Failed;
                }
                download.preview = None;
                download
            })
            .take(MAX_DOWNLOAD_HISTORY)
            .collect();
        self.save_downloads();
    }

    fn record_download_started(&mut self, id: u64, url: String, name: String, path: PathBuf) {
        self.downloads.insert(
            0,
            DownloadRecord {
                id,
                name,
                path,
                url,
                preview: None,
                status: DownloadStatus::InProgress,
            },
        );
        self.downloads.truncate(MAX_DOWNLOAD_HISTORY);
        self.save_downloads();
        self.update_toolbar();
    }

    fn record_download_completed(&mut self, url: String, path: Option<PathBuf>, success: bool) {
        let download = self.downloads.iter_mut().find(|download| {
            download.status == DownloadStatus::InProgress
                && (path.as_ref().is_some_and(|path| path == &download.path) || download.url == url)
        });
        let Some(download) = download else {
            eprintln!("Could not match completed download to its history entry");
            return;
        };
        if let Some(path) = path {
            download.path = path.clone();
            if let Some(name) = path.file_name().and_then(|name| name.to_str()) {
                download.name = name.to_owned();
            }
        }
        download.status = if success {
            DownloadStatus::Complete
        } else {
            DownloadStatus::Failed
        };
        download.preview = None;
        if self.downloads_open {
            self.prepare_gif_previews();
        }
        self.save_downloads();
        self.update_toolbar();
    }

    fn open_download(&self, id: u64) {
        let Some(download) = self.downloads.iter().find(|download| download.id == id) else {
            eprintln!("Ignoring request to open an unknown download");
            return;
        };
        if download.status != DownloadStatus::Complete {
            eprintln!("Ignoring request to open an incomplete download");
            return;
        }
        let Some(download_directory) = downloads_directory() else {
            eprintln!("Could not locate the downloads directory");
            return;
        };
        let result = (|| {
            let root = download_directory.canonicalize()?;
            let file = download.path.canonicalize()?;
            if file.parent() != Some(root.as_path()) || !file.is_file() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "download is not a file directly inside the downloads directory",
                ));
            }
            open::that(file)
        })();
        if let Err(error) = result {
            eprintln!("Could not open downloaded file: {error}");
        }
    }

    fn open_downloads_folder(&self) {
        let Some(path) = downloads_directory() else {
            eprintln!("Could not locate the downloads directory");
            return;
        };
        if let Err(error) = fs::create_dir_all(&path) {
            eprintln!("Could not create the downloads directory: {error}");
            return;
        }
        if let Err(error) = open::that(path) {
            eprintln!("Could not open the downloads directory: {error}");
        }
    }

    fn hide_download_panel(&self) {
        if let Some(panel) = self.download_panel.as_ref() {
            if let Err(error) = panel.set_visible(false) {
                eprintln!("Could not hide downloads panel: {error}");
            }
        }
    }

    fn toolbar_height(&self, scale: f64) -> u32 {
        let logical_height = TOOLBAR_HEIGHT
            + if self.utilities_open {
                UTILITIES_PANEL_EXTRA_HEIGHT
            } else {
                0
            };
        (logical_height as f64 * scale) as u32
    }

    fn restore_session(&mut self, session: SavedSession) {
        self.theme = if is_supported_theme(&session.theme) {
            session.theme
        } else {
            default_theme()
        };
        self.telex_enabled = session.telex_enabled;
        self.tabs = session
            .tabs
            .into_iter()
            .filter(|tab| is_restorable_url(&tab.url))
            .map(|tab| Tab {
                id: tab.id,
                title: tab.title,
                url: tab.url,
                webview: None,
                last_used: 0,
            })
            .collect();
        self.next_tab_id = self
            .tabs
            .iter()
            .map(|tab| tab.id)
            .max()
            .unwrap_or(0)
            .saturating_add(1)
            .max(1);
        self.active_tab = session
            .active_tab
            .filter(|id| self.tabs.iter().any(|tab| tab.id == *id))
            .or_else(|| self.tabs.first().map(|tab| tab.id));

        if let Some(active_tab) = self.active_tab {
            self.activate_tab(active_tab);
        } else {
            self.create_tab(START_URL);
        }
    }

    fn start_update_check(&mut self) {
        if self.update_check_started {
            return;
        }
        self.update_check_started = true;
        let proxy = self.proxy.clone();
        thread::spawn(move || {
            let result = check_for_update();
            if let Err(error) = &result {
                eprintln!("Could not check for Chromee updates: {error}");
            }
            if let Err(error) = proxy.send_event(UserEvent::UpdateCheck(result)) {
                eprintln!("Could not notify browser about update check: {error}");
            }
        });
    }

    fn handle_update_result(&mut self, result: Result<Option<String>, String>) {
        match result {
            Ok(Some(version)) => {
                self.update_message = Some(format!("Có bản mới: {version}"));
                self.update_available = true;
            }
            Ok(None) => {
                self.update_message = Some("Chromee đã mới nhất".to_owned());
                self.update_available = false;
            }
            Err(_) => {
                self.update_message = Some("Chưa kiểm tra được cập nhật".to_owned());
                self.update_available = false;
            }
        }
        self.update_toolbar();
    }

    fn resize_webviews(&self, size: PhysicalSize<u32>) {
        let Some(window) = self.window.as_ref() else {
            return;
        };
        let toolbar_height = self.toolbar_height(window.scale_factor());
        if let Some(toolbar) = self.toolbar.as_ref() {
            if let Err(error) = toolbar.set_bounds(toolbar_bounds(size, toolbar_height)) {
                eprintln!("Could not resize browser toolbar: {error}");
            }
        }
        let bounds = page_bounds(size, toolbar_height);
        for tab in &self.tabs {
            if let Some(webview) = &tab.webview {
                if let Err(error) = webview.set_bounds(bounds) {
                    eprintln!("Could not resize browser tab: {error}");
                }
            }
            if let Some(panel) = self.download_panel.as_ref() {
                if let Err(error) =
                    panel.set_bounds(download_panel_bounds(size, window.scale_factor()))
                {
                    eprintln!("Could not resize downloads panel: {error}");
                }
            }
        }
    }

    fn handle_shortcut(&mut self, key: &Key) {
        if !self
            .modifiers
            .intersects(ModifiersState::CONTROL | ModifiersState::SUPER)
        {
            return;
        }
        match key {
            Key::Character(character) if character.eq_ignore_ascii_case("t") => {
                self.create_tab(START_URL);
            }
            Key::Character(character) if character.eq_ignore_ascii_case("w") => {
                self.close_active_tab();
            }
            Key::Character(character) if character.eq_ignore_ascii_case("l") => {
                if let Some(toolbar) = self.toolbar.as_ref() {
                    if let Err(error) = toolbar.evaluate_script(
                        "document.getElementById('address').focus();document.getElementById('address').select();",
                    ) {
                        eprintln!("Could not focus address bar: {error}");
                    }
                }
            }
            _ => {}
        }
    }
}

impl ApplicationHandler<UserEvent> for Browser {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }

        #[cfg(target_os = "linux")]
        if let Err(error) = gtk::init() {
            eprintln!("Could not initialize GTK for the Linux webview: {error}");
            event_loop.exit();
            return;
        }

        let window = match event_loop.create_window(
            Window::default_attributes()
                .with_title("Chromee")
                .with_inner_size(LogicalSize::new(1120.0, 780.0))
                .with_min_inner_size(LogicalSize::new(640.0, 420.0)),
        ) {
            Ok(window) => window,
            Err(error) => {
                eprintln!("Could not create browser window: {error}");
                event_loop.exit();
                return;
            }
        };

        let size = window.inner_size();
        let scale = window.scale_factor();
        let toolbar_height = (TOOLBAR_HEIGHT as f64 * scale) as u32;
        let proxy = self.proxy.clone();
        let drop_proxy = self.proxy.clone();
        let drag_proxy = self.proxy.clone();
        let toolbar = WebViewBuilder::new()
            .with_html(TOOLBAR_HTML)
            .with_bounds(toolbar_bounds(size, toolbar_height))
            .with_drag_drop_handler(move |event| match event {
                wry::DragDropEvent::Drop { paths, .. } => {
                    if let Err(error) = drag_proxy.send_event(UserEvent::DragState(false)) {
                        eprintln!("Could not update file-drop state: {error}");
                    }
                    if let Err(error) = drop_proxy.send_event(UserEvent::DropFiles(paths)) {
                        eprintln!("Could not open dropped files: {error}");
                    }
                    true
                }
                wry::DragDropEvent::Enter { .. } => {
                    if let Err(error) = drag_proxy.send_event(UserEvent::DragState(true)) {
                        eprintln!("Could not update file-drop state: {error}");
                    }
                    true
                }
                wry::DragDropEvent::Over { .. } => true,
                wry::DragDropEvent::Leave => {
                    if let Err(error) = drag_proxy.send_event(UserEvent::DragState(false)) {
                        eprintln!("Could not update file-drop state: {error}");
                    }
                    true
                }
                _ => false,
            })
            .with_ipc_handler(move |request| {
                if let Err(error) = proxy.send_event(UserEvent::Ui(request.body().clone())) {
                    eprintln!("Could not dispatch browser action: {error}");
                }
            })
            .build_as_child(&window);

        match toolbar {
            Ok(toolbar) => {
                self.window = Some(window);
                self.toolbar = Some(toolbar);
                self.start_update_check();
                self.restore_downloads();
                self.bookmarks = load_bookmarks().unwrap_or_default();
                if let Some(session) = load_session() {
                    self.restore_session(session);
                } else {
                    self.create_tab(START_URL);
                }
            }
            Err(error) => {
                eprintln!("Could not create browser toolbar: {error}");
                event_loop.exit();
            }
        }
    }

    fn user_event(&mut self, _event_loop: &ActiveEventLoop, event: UserEvent) {
        match event {
            UserEvent::Ui(message) => match serde_json::from_str::<UiAction>(&message) {
                Ok(action) => self.handle_action(action),
                Err(error) => eprintln!("Ignoring invalid browser action: {error}"),
            },
            UserEvent::PageUrl { id, url } => {
                if let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == id) {
                    tab.url = url;
                }
                self.update_toolbar();
                self.save_session();
            }
            UserEvent::PageTitle { id, title } => {
                if let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == id) {
                    tab.title = if title.trim().is_empty() {
                        "New tab".to_owned()
                    } else {
                        title
                    };
                }
                self.update_toolbar();
                self.save_session();
            }
            UserEvent::UpdateCheck(result) => self.handle_update_result(result),
            UserEvent::DownloadStarted {
                id,
                url,
                name,
                path,
            } => self.record_download_started(id, url, name, path),
            UserEvent::DownloadCompleted { url, path, success } => {
                self.record_download_completed(url, path, success)
            }
            UserEvent::DropFiles(paths) => self.open_dropped_files(paths),
            UserEvent::DragState(drag_over) => {
                self.drag_over = drag_over;
                self.update_toolbar();
            }
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        match event {
            WindowEvent::CloseRequested => {
                self.save_session();
                event_loop.exit();
            }
            WindowEvent::Resized(size) => self.resize_webviews(size),
            WindowEvent::ModifiersChanged(modifiers) => self.modifiers = modifiers.state(),
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                self.handle_shortcut(&event.logical_key);
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, _event_loop: &ActiveEventLoop) {
        #[cfg(target_os = "linux")]
        while gtk::events_pending() {
            gtk::main_iteration_do(false);
        }
    }
}

#[derive(Serialize)]
struct ToolbarState {
    active_tab: u64,
    theme: String,
    telex_enabled: bool,
    is_bookmarked: bool,
    utilities_open: bool,
    update_message: Option<String>,
    update_available: bool,
    downloads_open: bool,
    drag_over: bool,
    tabs: Vec<ToolbarTab>,
    bookmarks: Vec<ToolbarBookmark>,
}

#[derive(Serialize)]
struct ToolbarDownload {
    id: u64,
    name: String,
    preview: Option<String>,
    status: &'static str,
}

#[derive(Serialize)]
struct ToolbarTab {
    id: u64,
    title: String,
    url: String,
}

#[derive(Serialize)]
struct ToolbarBookmark {
    title: String,
    url: String,
}

enum HistoryAction {
    Back,
    Forward,
}

#[derive(Deserialize)]
struct LatestRelease {
    tag_name: String,
}

fn default_theme() -> String {
    "classic".to_owned()
}

fn default_telex_enabled() -> bool {
    true
}

fn check_for_update() -> Result<Option<String>, String> {
    let client = reqwest::blocking::Client::builder()
        .connect_timeout(Duration::from_secs(2))
        .timeout(Duration::from_secs(4))
        .user_agent(concat!("Chromee/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|error| error.to_string())?;
    let release: LatestRelease = client
        .get(RELEASE_API_URL)
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .send()
        .and_then(reqwest::blocking::Response::error_for_status)
        .map_err(|error| error.to_string())?
        .json()
        .map_err(|error| error.to_string())?;
    let version = release.tag_name.trim_start_matches('v');
    is_newer_version(version, env!("CARGO_PKG_VERSION"))
        .map(|is_newer| is_newer.then(|| version.to_owned()))
}

fn is_newer_version(latest: &str, current: &str) -> Result<bool, String> {
    let latest = semver::Version::parse(latest.trim_start_matches('v'))
        .map_err(|error| error.to_string())?;
    let current = semver::Version::parse(current.trim_start_matches('v'))
        .map_err(|error| error.to_string())?;
    Ok(latest > current)
}

fn is_supported_theme(theme: &str) -> bool {
    THEMES.contains(&theme)
}

fn toolbar_bounds(size: PhysicalSize<u32>, toolbar_height: u32) -> Rect {
    Rect {
        position: Position::Physical(PhysicalPosition::new(0, 0)),
        size: PhysicalSize::new(size.width, toolbar_height).into(),
    }
}

fn page_bounds(size: PhysicalSize<u32>, toolbar_height: u32) -> Rect {
    Rect {
        position: Position::Physical(PhysicalPosition::new(0, toolbar_height as i32)),
        size: PhysicalSize::new(size.width, size.height.saturating_sub(toolbar_height)).into(),
    }
}

fn normalize_address(input: &str) -> Result<String, String> {
    let input = input.trim();
    if input.is_empty() {
        return Err("address is empty".to_owned());
    }

    if input.starts_with("about:") {
        return Ok(input.to_owned());
    }

    if input.contains("://") {
        let url = Url::parse(input).map_err(|error| error.to_string())?;
        if matches!(url.scheme(), "http" | "https" | "about") {
            return Ok(url.to_string());
        }
        return Err(format!("unsupported URL scheme '{}'", url.scheme()));
    }

    if input.starts_with("javascript:") || input.starts_with("data:") {
        return Err("unsupported URL scheme".to_owned());
    }

    let is_local_address =
        input == "localhost" || input.starts_with("localhost:") || input.starts_with("127.0.0.1");
    if input.chars().any(char::is_whitespace) || (!input.contains('.') && !is_local_address) {
        let query = url::form_urlencoded::byte_serialize(input.as_bytes()).collect::<String>();
        return Ok(format!("https://www.google.com/search?q={query}"));
    }

    let scheme = if is_local_address { "http" } else { "https" };
    let candidate = format!("{scheme}://{input}");
    Url::parse(&candidate)
        .map(|url| url.to_string())
        .map_err(|error| error.to_string())
}

fn session_path() -> Option<PathBuf> {
    dirs::data_local_dir().map(|directory| directory.join("Chromee").join("session.json"))
}

fn downloads_history_path() -> Option<PathBuf> {
    dirs::data_local_dir().map(|directory| directory.join("Chromee").join("downloads.json"))
}

fn bookmarks_path() -> Option<PathBuf> {
    dirs::data_local_dir().map(|directory| directory.join("Chromee").join("bookmarks.json"))
}

fn downloads_directory() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        Some(PathBuf::from(r"D:\Chromee\file"))
    }
    #[cfg(not(target_os = "windows"))]
    {
        dirs::download_dir()
    }
}

fn load_downloads() -> Option<Vec<DownloadRecord>> {
    let path = downloads_history_path()?;
    let contents = match fs::read(path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(error) => {
            eprintln!("Could not read download history: {error}");
            return None;
        }
    };
    match serde_json::from_slice(&contents) {
        Ok(downloads) => Some(downloads),
        Err(error) => {
            eprintln!("Could not parse download history: {error}");
            None
        }
    }
}

fn load_bookmarks() -> Option<Vec<Bookmark>> {
    let path = bookmarks_path()?;
    let contents = match fs::read(path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(error) => {
            eprintln!("Could not read browser bookmarks: {error}");
            return None;
        }
    };
    match serde_json::from_slice::<Vec<Bookmark>>(&contents) {
        Ok(bookmarks) => Some(
            bookmarks
                .into_iter()
                .filter(|bookmark| is_restorable_url(&bookmark.url))
                .collect(),
        ),
        Err(error) => {
            eprintln!("Could not parse browser bookmarks: {error}");
            None
        }
    }
}

fn gif_preview(path: &Path) -> Option<String> {
    if !path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("gif"))
    {
        return None;
    }
    let metadata = fs::metadata(path).ok()?;
    if metadata.len() > MAX_GIF_PREVIEW_BYTES {
        return None;
    }
    let contents = fs::read(path).ok()?;
    Some(format!(
        "data:image/gif;base64,{}",
        base64_encode(&contents)
    ))
}

fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut encoded = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let first = chunk[0];
        let second = chunk.get(1).copied().unwrap_or(0);
        let third = chunk.get(2).copied().unwrap_or(0);
        encoded.push(TABLE[(first >> 2) as usize] as char);
        encoded.push(TABLE[(((first & 0b11) << 4) | (second >> 4)) as usize] as char);
        if chunk.len() > 1 {
            encoded.push(TABLE[(((second & 0b1111) << 2) | (third >> 6)) as usize] as char);
        } else {
            encoded.push('=');
        }
        if chunk.len() > 2 {
            encoded.push(TABLE[(third & 0b111111) as usize] as char);
        } else {
            encoded.push('=');
        }
    }
    encoded
}

fn download_name(url: &str, id: u64, suggested_name: Option<&str>) -> String {
    let filename = suggested_name
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            Url::parse(url).ok().and_then(|url| {
                url.path_segments()
                    .and_then(|mut segments| segments.next_back())
                    .map(str::to_owned)
            })
        })
        .unwrap_or_default();
    let mut sanitized = filename
        .chars()
        .map(|character| {
            if character.is_control() || "<>:\"/\\|?*".contains(character) {
                '_'
            } else {
                character
            }
        })
        .collect::<String>();
    while sanitized.len() > 180 {
        sanitized.pop();
    }
    let sanitized = sanitized.trim_matches(&[' ', '.'][..]);
    if sanitized.is_empty() || sanitized == "." || sanitized == ".." {
        format!("download-{id}")
    } else {
        sanitized.to_owned()
    }
}

fn download_target(
    url: &str,
    id: u64,
    suggested_name: Option<&str>,
) -> Result<(String, PathBuf), String> {
    let directory =
        downloads_directory().ok_or_else(|| "downloads directory is unavailable".to_owned())?;
    fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
    let directory = directory
        .canonicalize()
        .map_err(|error| error.to_string())?;
    let original_name = download_name(url, id, suggested_name);
    let (stem, extension) = {
        let filename = Path::new(&original_name);
        (
            filename
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or("download"),
            filename
                .extension()
                .and_then(|extension| extension.to_str()),
        )
    };
    let reserved_windows_name = matches!(
        stem.to_ascii_uppercase().as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    );
    let (stem, safe_original_name) = if reserved_windows_name {
        (
            format!("_{stem}"),
            extension.map_or_else(
                || format!("_{stem}"),
                |extension| format!("_{stem}.{extension}"),
            ),
        )
    } else {
        (stem.to_owned(), original_name.clone())
    };
    let mut suffix = 0_u64;
    loop {
        let name = match (suffix, extension) {
            (0, _) => safe_original_name.clone(),
            (_, Some(extension)) => format!("{stem} ({suffix}).{extension}"),
            (_, None) => format!("{stem} ({suffix})"),
        };
        let target = directory.join(&name);
        match fs::symlink_metadata(&target) {
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok((name, target));
            }
            Err(error) => return Err(error.to_string()),
        }
        suffix = suffix.saturating_add(1);
        if suffix == u64::MAX {
            return Err("could not find an unused download filename".to_owned());
        }
    }
}

fn load_session() -> Option<SavedSession> {
    let path = session_path()?;
    let contents = match fs::read(path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(error) => {
            eprintln!("Could not read saved browser session: {error}");
            return None;
        }
    };

    match serde_json::from_slice(&contents) {
        Ok(session) => Some(session),
        Err(error) => {
            eprintln!("Could not parse saved browser session: {error}");
            None
        }
    }
}

fn is_restorable_url(address: &str) -> bool {
    if address == "about:blank" {
        return true;
    }
    Url::parse(address)
        .map(|url| matches!(url.scheme(), "http" | "https"))
        .unwrap_or(false)
}

const TELEX_SCRIPT: &str = r#"(()=>{
 if(window.__chromeeTelexInit)return;
 window.__chromeeTelexInit=true;
 let enabled=window.__chromeeTelexDefault!==false;
 const convert=value=>value.replace(/uow|aw|ow|uw/gi,match=>{
  const c=(letter,lower,upper)=>letter===letter.toUpperCase()?upper:lower;
  const lower=match.toLowerCase();
  if(lower==='uow')return c(match[0],'ư','Ư')+c(match[1],'ơ','Ơ');
  if(lower==='aw')return c(match[0],'ă','Ă');
  if(lower==='ow')return c(match[0],'ơ','Ơ');
  return c(match[0],'ư','Ư');
 });
 const editable=element=>{
  if(!(element instanceof HTMLElement))return false;
  if(element.isContentEditable)return true;
  if(element instanceof HTMLTextAreaElement)return true;
  if(element instanceof HTMLInputElement)return /^(text|search|email|url|tel)$/i.test(element.type);
  return false;
 };
 const readBeforeCaret=element=>{
  if(element instanceof HTMLInputElement||element instanceof HTMLTextAreaElement){
   if(element.selectionStart===null||element.selectionStart!==element.selectionEnd)return null;
   return {text:element.value.slice(0,element.selectionStart),start:element.selectionStart,end:element.selectionStart};
  }
  const selection=window.getSelection();
  if(!selection||!selection.isCollapsed||!selection.anchorNode||!element.contains(selection.anchorNode))return null;
  const range=document.createRange();range.selectNodeContents(element);
  range.setEnd(selection.anchorNode,selection.anchorOffset);
  const text=range.toString();return {text,start:text.length,end:text.length};
 };
 const nodeAt=(root,offset)=>{
  const walker=document.createTreeWalker(root,NodeFilter.SHOW_TEXT);let node,remaining=offset,last=null;
  while((node=walker.nextNode())){
   last=node;
   if(remaining<=node.length)return {node,offset:remaining};
   remaining-=node.length;
  }
  return last?{node:last,offset:last.length}:null;
 };
 const update=event=>{
  const element=event.target;
  if(!enabled||!editable(element))return;
  const cursor=readBeforeCaret(element);
  if(!cursor)return;
  const match=cursor.text.match(/[^\s]+$/);
  if(!match||!/[w]/i.test(match[0]))return;
  const converted=convert(match[0]);
  if(converted===match[0])return;
  const start=cursor.start-match[0].length;
  if(element instanceof HTMLInputElement||element instanceof HTMLTextAreaElement){
   element.setRangeText(converted,start,cursor.end,'end');
   element.dispatchEvent(new InputEvent('input',{bubbles:true,inputType:'insertReplacementText',data:converted}));
  }else{
   const from=nodeAt(element,start),to=nodeAt(element,cursor.end);
   if(from&&to){
    const range=document.createRange();range.setStart(from.node,from.offset);range.setEnd(to.node,to.offset);
    range.deleteContents();const inserted=document.createTextNode(converted);range.insertNode(inserted);
    range.setStartAfter(inserted);range.collapse(true);const selection=window.getSelection();selection.removeAllRanges();selection.addRange(range);
    element.dispatchEvent(new InputEvent('input',{bubbles:true,inputType:'insertReplacementText',data:converted}));
   }
  }
 };
 document.addEventListener('input',update,true);
 window.__chromeeSetTelexEnabled=value=>{enabled=Boolean(value)};
})();"#;

const STARTUP_ANIMATION_SCRIPT: &str = r#"(()=>{
 const host=document.createElement('div');
 const shadow=host.attachShadow({mode:'closed'});
 shadow.innerHTML='<style>:host{all:initial}.scene{position:fixed;inset:0;z-index:2147483647;display:grid;place-items:center;overflow:hidden;background:radial-gradient(ellipse at 18% 82%,#55c8d544,transparent 42%),radial-gradient(ellipse at 86% 16%,#c46cff55,transparent 40%),linear-gradient(135deg,#101827,#202e50 52%,#111b30);color:white;font:14px system-ui,-apple-system,sans-serif;opacity:1;transition:opacity .65s cubic-bezier(.22,1,.36,1)}.scene:before,.scene:after{content:"";position:absolute;width:58vmax;height:58vmax;border:1px solid #ffffff18;border-radius:50%;animation:orbit 7s ease-in-out infinite alternate}.scene:after{width:78vmax;height:78vmax;animation-delay:-3.5s}.content{position:relative;display:grid;justify-items:center;gap:14px;animation:arrive .85s cubic-bezier(.16,1,.3,1) both}.mark{width:74px;height:74px;display:grid;place-items:center;border:1px solid #ffffff55;border-radius:24px;background:linear-gradient(145deg,#ffffff33,#ffffff08);box-shadow:0 18px 60px #060b1880;font-size:40px;font-weight:750;backdrop-filter:blur(12px)}.title{font-size:23px;font-weight:650;letter-spacing:.14em}.line{width:110px;height:2px;overflow:hidden;border-radius:2px;background:#ffffff25}.line:after{content:"";display:block;width:45%;height:100%;border-radius:inherit;background:#d7eaff;animation:load .9s ease-in-out infinite alternate}.scene.leaving{opacity:0;pointer-events:none}@keyframes arrive{from{opacity:0;transform:translateY(12px) scale(.97)}to{opacity:1;transform:translateY(0) scale(1)}}@keyframes orbit{from{transform:translate3d(-2%,1%,0) scale(.98)}to{transform:translate3d(2%,-1%,0) scale(1.02)}}@keyframes load{from{transform:translateX(-20%)}to{transform:translateX(145%)}}@media(prefers-reduced-motion:reduce){.content,.scene:before,.scene:after,.line:after{animation:none}.scene{transition:opacity .15s}}</style><div class="scene"><div class="content"><div class="mark">C</div><div class="title">CHROMEE</div><div class="line"></div></div></div>';
 const scene=shadow.querySelector('.scene');
 const remove=()=>{scene.classList.add('leaving');setTimeout(()=>host.remove(),700)};
 const attach=()=>{
  document.documentElement?.append(host);
  const started=Date.now();let finished=false;
  const finish=()=>{
   if(finished)return;
   finished=true;
   setTimeout(remove,Math.max(0,700-(Date.now()-started)));
  };
  window.addEventListener('load',finish,{once:true});
  setTimeout(finish,4000);
 };
 if(document.documentElement)attach();else document.addEventListener('DOMContentLoaded',attach,{once:true});
})();"#;

const DOWNLOADS_PANEL_HTML: &str = r#"<!doctype html>
<html>
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<style>
*{box-sizing:border-box}
html,body{width:100%;height:100%;margin:0;overflow:hidden;background:transparent;font:13px system-ui,-apple-system,sans-serif}
.panel{height:100%;display:flex;flex-direction:column;overflow:hidden;border:1px solid #48433f;border-radius:12px;background:#24211f;color:#f5f2ef;box-shadow:0 6px 24px #0007}
.heading{height:48px;flex:none;display:flex;align-items:center;justify-content:space-between;padding:0 14px;border-bottom:1px solid #403c38;font-size:14px;font-weight:650}
.heading-actions{display:flex;align-items:center;gap:8px}
.folder,.close,.open{border:0;cursor:pointer}
.folder{background:transparent;color:#c5d5ff;font:12px system-ui;white-space:nowrap}
.close{width:28px;height:28px;border-radius:50%;background:transparent;color:#d4d0cd;font-size:20px}
.list{flex:1;min-height:0;overflow-y:auto;padding:2px 0}
.row{min-height:58px;display:flex;align-items:center;gap:12px;padding:7px 12px;border-bottom:1px solid #383431}
.row:hover{background:#393532}
.icon{width:42px;height:42px;flex:none;display:grid;place-items:center;border-radius:6px;background:#34312e;color:#d9e2d4}
.preview{width:42px;height:42px;flex:none;object-fit:cover;border-radius:6px;background:#34312e}
.details{min-width:0;flex:1}
.name{overflow:hidden;text-overflow:ellipsis;white-space:nowrap;font-size:13px}
.status{margin-top:2px;color:#b9b4af;font-size:11px}
.open{flex:none;padding:7px 11px;border-radius:7px;background:#3d453b;color:#f5f7f2;font:12px system-ui}
.empty{padding:28px 14px;color:#b9b4af;text-align:center}
.footer{height:44px;flex:none;display:flex;align-items:center;padding:0 14px;border-top:1px solid #403c38}
.footer button{border:0;background:transparent;color:#c5d5ff;font:12px system-ui;cursor:pointer}
button:hover{filter:brightness(1.12)}
</style>
</head>
<body>
<main class="panel">
<header class="heading"><span>Tải xuống gần đây</span><div class="heading-actions"><button class="folder" onclick="send({action:'open_downloads_folder'})">Mở thư mục</button><button class="close" onclick="send({action:'toggle_downloads'})" aria-label="Đóng">×</button></div></header>
<div class="list" id="downloadsList"></div>
<footer class="footer"><button onclick="send({action:'open_downloads_folder'})">Xem tất cả nội dung tải xuống</button></footer>
</main>
<script>
function send(value){window.ipc.postMessage(JSON.stringify(value))}
window.setDownloadsState=state=>{
 const list=document.getElementById('downloadsList');list.replaceChildren();
 if(state.downloads.length===0){
  const empty=document.createElement('div');empty.className='empty';empty.textContent='Chưa có nội dung tải xuống';list.append(empty);return;
 }
 for(const item of state.downloads){
  const row=document.createElement('div');row.className='row';
  const icon=item.preview?document.createElement('img'):document.createElement('span');
  icon.className=item.preview?'preview':'icon';
  if(item.preview){icon.src=item.preview;icon.alt='GIF';icon.draggable=true}else icon.textContent='↓';
  const details=document.createElement('div');details.className='details';
  const name=document.createElement('div');name.className='name';name.textContent=item.name;
  const status=document.createElement('div');status.className='status';
  status.textContent=item.status==='complete'?'Đã tải xuống':item.status==='in_progress'?'Đang tải xuống':'Tải xuống không thành công';
  details.append(name,status);row.append(icon,details);
  if(item.status==='complete'){
   const open=document.createElement('button');open.className='open';open.textContent='Mở';
   open.onclick=()=>send({action:'open_download',id:item.id});row.append(open);
  }
  list.append(row);
 }
};
</script>
</body>
</html>"#;

const TOOLBAR_HTML: &str = r#"<!doctype html>
<html>
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<style>
*{box-sizing:border-box}body{margin:0;background:#f4f6fa;color:#192230;font:14px system-ui,-apple-system,sans-serif}
.tabs{height:42px;display:flex;align-items:center;gap:6px;padding:5px 10px 0;overflow:hidden;position:relative;isolation:isolate;background:#eef2f8}
.tabs::before,.tabs::after{content:"";position:absolute;inset:-30%;z-index:-1;pointer-events:none;opacity:0}
.tabs::before{background-size:cover;animation:scene-drift 18s ease-in-out infinite alternate}
.tabs::after{inset:0;background-size:180px 42px;animation:scene-sparkle 5s ease-in-out infinite alternate}
body[data-theme="sakura"] .tabs::before{opacity:1;background-image:radial-gradient(ellipse at 18% 120%,#ffb8d5aa 0 14%,transparent 15%),radial-gradient(ellipse at 82% -15%,#f4a8d277 0 12%,transparent 13%),linear-gradient(110deg,#fff1f6,#fbd7e8 52%,#fff5fa)}
body[data-theme="sakura"] .tabs::after{opacity:.8;background-image:radial-gradient(ellipse 4px 7px at 18px 12px,#e77eaeaa 45%,transparent 55%),radial-gradient(ellipse 3px 5px at 102px 30px,#f09bc0bb 45%,transparent 58%),radial-gradient(ellipse 3px 5px at 151px 8px,#db74a188 45%,transparent 58%)}
body[data-theme="starlight"] .tabs::before{opacity:1;background-image:radial-gradient(ellipse at 78% 130%,#463f8d 0,transparent 48%),linear-gradient(115deg,#10182f,#27375d 56%,#131c38)}
body[data-theme="starlight"] .tabs::after{opacity:.9;background-image:radial-gradient(1px 1px at 15px 10px,#fff 98%,transparent),radial-gradient(2px 2px at 55px 28px,#b9e8ff 98%,transparent),radial-gradient(1px 1px at 93px 15px,#fff 98%,transparent),radial-gradient(1px 1px at 142px 32px,#fff 98%,transparent)}
body[data-theme="aurora"] .tabs::before{opacity:1;background-image:radial-gradient(ellipse at 30% 120%,#35d9bd99 0,transparent 52%),radial-gradient(ellipse at 80% -20%,#8556e699 0,transparent 45%),linear-gradient(110deg,#101b38,#15294a 60%,#151b3d)}
body[data-theme="aurora"] .tabs::after{opacity:.55;background-image:linear-gradient(115deg,transparent 15%,#75ffe255 34%,transparent 54%),linear-gradient(70deg,transparent 40%,#cc7cff44 55%,transparent 72%);background-size:220px 60px;animation:aurora-flow 9s ease-in-out infinite alternate}
body[data-theme="sunset"] .tabs::before{opacity:1;background-image:radial-gradient(circle at 78% 30%,#fff0b8 0 9px,transparent 10px),linear-gradient(180deg,#fa9c9b 0%,#ffcfaa 58%,#77608c 100%)}
body[data-theme="sunset"] .tabs::after{opacity:.55;background-image:linear-gradient(165deg,transparent 0 53%,#594b72 54% 66%,transparent 67%),linear-gradient(175deg,transparent 0 67%,#403c65 68% 82%,transparent 83%);background-size:190px 42px}
body[data-theme="neon"] .tabs::before{opacity:1;background-image:radial-gradient(ellipse at 20% 140%,#ff2aab88 0,transparent 48%),radial-gradient(ellipse at 84% -10%,#24eaff88 0,transparent 46%),linear-gradient(115deg,#15162d,#28214d 52%,#101e35)}
body[data-theme="neon"] .tabs::after{opacity:.55;background-image:linear-gradient(90deg,transparent 48%,#53e7ff66 49%,transparent 50%),linear-gradient(0deg,transparent 48%,#ff43c866 49%,transparent 50%);background-size:32px 32px}
@keyframes scene-drift{from{transform:translateX(-2%) scale(1)}to{transform:translateX(2%) scale(1.05)}}
@keyframes scene-sparkle{from{opacity:.35;transform:translateY(-2px)}to{opacity:.9;transform:translateY(2px)}}
@keyframes aurora-flow{from{transform:translateX(-7%);opacity:.25}to{transform:translateX(7%);opacity:.75}}
.tab{height:34px;min-width:100px;max-width:210px;padding:0 10px;border:0;border-radius:9px 9px 0 0;background:#e6eaf1;color:#384455;display:flex;align-items:center;gap:8px;cursor:pointer}
.tab.active{background:#fff;color:#111827}.tab span{overflow:hidden;text-overflow:ellipsis;white-space:nowrap;flex:1}
.close{border:0;background:transparent;color:#738095;font-size:17px;cursor:pointer}
.new{width:30px;height:30px;border:0;background:transparent;font-size:22px;color:#516074;cursor:pointer}
.bar{height:54px;padding:7px 12px;display:flex;align-items:center;gap:7px;background:#fff}
.nav{width:34px;height:34px;border:0;border-radius:50%;background:#f2f4f8;color:#354052;font-size:17px;cursor:pointer}
form{display:flex;align-items:center;flex:1;height:36px;border-radius:18px;background:#f2f4f8;padding:0 12px}
input{width:100%;border:0;outline:0;background:transparent;color:#1d2735;font:14px system-ui}
select,.update{height:34px;border:1px solid #dfe4ec;border-radius:9px;background:#fff;color:#354052;padding:0 9px;font:12px system-ui}
.update{background:#3348a5;color:#fff;border:0;cursor:pointer;font-weight:600;white-space:nowrap}
.status{font-size:11px;color:#718096;white-space:nowrap}
.downloads-toggle{width:36px;height:34px;border:1px solid #dfe4ec;border-radius:9px;background:#fff;color:#354052;font-size:17px;cursor:pointer}
.bookmarks{height:28px;padding:0 12px;display:flex;align-items:center;gap:6px;overflow-x:auto;background:#fff;border-top:1px solid #f0f2f5}
.bookmark-save{height:23px;flex:none;padding:0 8px;border:1px solid #dfe4ec;border-radius:7px;background:#fff;color:#354052;font:11px system-ui;cursor:pointer}
.bookmark-save.saved{color:#3155bd;background:#edf2ff}
.bookmark-link{max-width:170px;height:23px;flex:none;padding:0 8px;border:0;border-radius:6px;background:transparent;color:#354052;font:11px system-ui;cursor:pointer;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.bookmark-link:hover{background:#f0f3f8}
.utilities{height:34px;padding:0 9px;border:1px solid #dfe4ec;border-radius:9px;background:#fff;color:#354052;font:12px system-ui;cursor:pointer}
.utilities-menu{position:absolute;z-index:5;right:10px;top:82px;width:280px;padding:12px;border:1px solid #353535;border-radius:12px;background:#202020;color:#f5f5f5;box-shadow:0 8px 26px #0006}
.utilities-menu[hidden]{display:none}
.utilities-heading{font-size:14px;font-weight:650;margin-bottom:10px}
.utility-row{display:flex;align-items:center;justify-content:space-between;gap:12px;padding:8px 2px;border-top:1px solid #383838;font-size:12px}
.utility-action{border:0;border-radius:7px;background:#393939;color:#f5f5f5;padding:7px 10px;font:12px system-ui;cursor:pointer}
.utility-note{color:#bbb;font-size:11px;line-height:1.45;padding-top:8px}
#telexEnabled{width:auto}
.download-preview{width:42px;height:34px;object-fit:cover;border-radius:5px;background:#343832}
.drag-overlay{position:absolute;inset:0;z-index:10;display:grid;place-items:center;background:#1a233ddd;color:#fff;pointer-events:none;opacity:1;transition:opacity .15s ease}
.drag-overlay[hidden]{display:grid;opacity:0;visibility:hidden}
.drag-message{padding:18px 26px;border:2px dashed #cbd6ff;border-radius:16px;background:#293553;font-size:15px;font-weight:650;box-shadow:0 10px 32px #0005}
button:hover{filter:brightness(.94)}
@media(prefers-reduced-motion:reduce){.tabs::before,.tabs::after{animation:none}}
@media(max-width:760px){.status{display:none}select{max-width:110px}.update{padding:0 7px}}
</style>
</head>
<body>
<div class="tabs" id="tabs"></div>
<div class="bar">
<button class="nav" onclick="send({action:'back'})" title="Back">‹</button>
<button class="nav" onclick="send({action:'forward'})" title="Forward">›</button>
<button class="nav" onclick="send({action:'reload'})" title="Reload">↻</button>
<form id="form"><input id="address" autocomplete="off" spellcheck="false" placeholder="Search or enter address"></form>
<button class="nav" onclick="send({action:'new_tab'})" title="New tab">＋</button>
<select id="theme" aria-label="Anime theme">
<option value="classic">Giao diện gốc</option><option value="sakura">Hoa anh đào</option>
<option value="starlight">Trời sao</option><option value="aurora">Cực quang</option>
<option value="sunset">Hoàng hôn</option><option value="neon">Neon anime</option>
</select>
<button class="utilities" id="utilitiesToggle" onclick="send({action:'toggle_utilities'})" aria-expanded="false">Tiện ích</button>
<span class="status" id="updateMessage"></span>
<button class="update" id="updateButton" hidden onclick="send({action:'open_update'})">Cập nhật</button>
<button class="downloads-toggle" id="downloadsToggle" onclick="send({action:'toggle_downloads'})" title="Tải xuống gần đây" aria-label="Tải xuống gần đây">↓</button>
</div>
<div class="bookmarks" id="bookmarks">
<button class="bookmark-save" id="bookmarkSave" onclick="send({action:'toggle_bookmark'})">☆ Lưu tab</button>
</div>
<section class="utilities-menu" id="utilitiesMenu" hidden>
<div class="utilities-heading">Tiện ích Chromee</div>
<label class="utility-row">Tự chuyển Telex aw/ow/uw/uow<input id="telexEnabled" type="checkbox"></label>
<div class="utility-row"><span>Mở Facebook trong tab mới</span><button class="utility-action" onclick="send({action:'open_facebook'})">Mở</button></div>
<div class="utility-row"><span>Tải xuống gần đây</span><button class="utility-action" onclick="send({action:'toggle_downloads'})">Mở</button></div>
<div class="utility-note">Chromee chưa hỗ trợ cài tiện ích Chrome. Để tải GIF lên Facebook, mở thư mục tải xuống rồi kéo tệp vào bài viết.</div>
</section>
<div class="drag-overlay" id="dragOverlay" hidden><div class="drag-message">Thả tệp để mở trong tab mới</div></div>
<script>
function send(value){window.ipc.postMessage(JSON.stringify(value))}
document.getElementById('form').addEventListener('submit',e=>{e.preventDefault();send({action:'navigate',url:document.getElementById('address').value})});
document.getElementById('theme').addEventListener('change',e=>send({action:'set_theme',theme:e.target.value}));
document.getElementById('telexEnabled').addEventListener('change',e=>send({action:'set_telex',enabled:e.target.checked}));
window.setBrowserState=state=>{
 document.body.dataset.theme=state.theme;
 document.getElementById('theme').value=state.theme;
 document.getElementById('telexEnabled').checked=state.telex_enabled;
 document.getElementById('utilitiesMenu').hidden=!state.utilities_open;
 document.getElementById('utilitiesToggle').setAttribute('aria-expanded',String(state.utilities_open));
 const bookmarkSave=document.getElementById('bookmarkSave');
 bookmarkSave.classList.toggle('saved',state.is_bookmarked);
 bookmarkSave.textContent=state.is_bookmarked?'★ Đã lưu':'☆ Lưu tab';
 const bookmarkBar=document.getElementById('bookmarks');
 for(const old of [...bookmarkBar.querySelectorAll('.bookmark-link')])old.remove();
 for(const item of state.bookmarks){
  const link=document.createElement('button');link.className='bookmark-link';link.textContent=item.title||item.url;
  link.title=item.url;link.onclick=()=>send({action:'navigate',url:item.url});bookmarkBar.append(link);
 }
 document.getElementById('updateMessage').textContent=state.updateMessage||'';
 const updateButton=document.getElementById('updateButton');
 updateButton.hidden=!state.updateAvailable;
 document.getElementById('downloadsToggle').setAttribute('aria-expanded',String(state.downloads_open));
 document.getElementById('dragOverlay').hidden=!state.drag_over;
 const tabs=document.getElementById('tabs');tabs.replaceChildren();
 for(const item of state.tabs){
  const tab=document.createElement('button');tab.className='tab'+(item.id===state.active_tab?' active':'');
  tab.onclick=()=>send({action:'select_tab',id:item.id});
  const label=document.createElement('span');label.textContent=item.title||'New tab';tab.append(label);
  const close=document.createElement('button');close.className='close';close.textContent='×';close.title='Close tab';
  close.onclick=e=>{e.stopPropagation();send({action:'close_tab',id:item.id})};tab.append(close);tabs.append(tab);
 }
 document.getElementById('address').value=(state.tabs.find(tab=>tab.id===state.active_tab)||{}).url||'';
 const add=document.createElement('button');add.className='new';add.textContent='+';add.title='New tab';add.onclick=()=>send({action:'new_tab'});tabs.append(add);
};
</script>
</body>
</html>"#;

fn main() {
    let event_loop = match EventLoop::<UserEvent>::with_user_event().build() {
        Ok(event_loop) => event_loop,
        Err(error) => {
            eprintln!("Could not start browser event loop: {error}");
            return;
        }
    };
    let mut browser = Browser::new(event_loop.create_proxy());
    if let Err(error) = event_loop.run_app(&mut browser) {
        eprintln!("Browser stopped with an error: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::{
        base64_encode, download_name, download_panel_bounds, downloads_directory, is_newer_version,
        is_restorable_url, is_supported_theme, normalize_address, DownloadRecord, DownloadStatus,
        SavedSession, SavedTab,
    };
    use winit::dpi::{PhysicalPosition, PhysicalSize};

    #[test]
    fn keeps_http_urls_and_adds_https_for_domains() {
        assert_eq!(
            normalize_address("http://example.com").unwrap(),
            "http://example.com/"
        );
        assert_eq!(
            normalize_address("example.com").unwrap(),
            "https://example.com/"
        );
        assert_eq!(
            normalize_address("localhost:3000").unwrap(),
            "http://localhost:3000/"
        );
    }

    #[test]
    fn searches_plain_text_and_rejects_non_web_schemes() {
        assert_eq!(
            normalize_address("fast browser").unwrap(),
            "https://www.google.com/search?q=fast+browser"
        );
        assert!(normalize_address("javascript:alert(1)").is_err());
    }

    #[test]
    fn restores_only_web_urls_and_round_trips_saved_tabs() {
        assert!(is_restorable_url("https://example.com/path"));
        assert!(is_restorable_url("about:blank"));
        assert!(!is_restorable_url("javascript:alert(1)"));
        assert!(!is_restorable_url("file:///private/data"));

        let session = SavedSession {
            tabs: vec![SavedTab {
                id: 7,
                title: "Example".to_owned(),
                url: "https://example.com/".to_owned(),
            }],
            active_tab: Some(7),
            theme: "sakura".to_owned(),
            telex_enabled: true,
        };
        let encoded = serde_json::to_vec(&session).unwrap();
        let decoded: SavedSession = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(decoded.active_tab, Some(7));
        assert_eq!(decoded.tabs[0].url, "https://example.com/");
        assert_eq!(decoded.theme, "sakura");
        assert!(decoded.telex_enabled);
        assert!(is_supported_theme(&decoded.theme));
        assert!(is_supported_theme("neon"));
        assert!(!is_supported_theme("untrusted-theme"));
    }

    #[test]
    fn compares_releases_without_treating_the_current_version_as_an_update() {
        assert!(is_newer_version("v0.3.0", "0.2.0").unwrap());
        assert!(!is_newer_version("0.2.0", "0.2.0").unwrap());
        assert!(!is_newer_version("0.1.9", "0.2.0").unwrap());
        assert!(is_newer_version("not-a-version", "0.2.0").is_err());
    }

    #[test]
    fn creates_safe_names_for_recent_downloads() {
        assert_eq!(
            download_name("https://example.com/files/report.pdf", 4, None),
            "report.pdf"
        );
        assert_eq!(
            download_name("https://example.com/files/", 4, None),
            "download-4"
        );
        assert_eq!(
            download_name("https://example.com/download", 4, Some("server-name.zip")),
            "server-name.zip"
        );
        assert_eq!(
            download_name("https://example.com/files/a%3Ab.txt", 4, None),
            "a%3Ab.txt"
        );

        let record = DownloadRecord {
            id: 4,
            name: "report.pdf".to_owned(),
            path: "downloads/report.pdf".into(),
            url: "https://example.com/files/report.pdf".to_owned(),
            preview: None,
            status: DownloadStatus::Complete,
        };
        let encoded = serde_json::to_vec(&record).unwrap();
        let decoded: DownloadRecord = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(decoded.status, DownloadStatus::Complete);
        assert_eq!(decoded.path, record.path);
    }

    #[test]
    fn base64_encodes_gif_preview_bytes() {
        assert_eq!(base64_encode(b"GIF"), "R0lG");
        assert_eq!(base64_encode(b"GIF8"), "R0lGOA==");
    }

    #[test]
    fn old_saved_sessions_keep_telex_suggestions_enabled() {
        let session: SavedSession =
            serde_json::from_str(r#"{"tabs":[],"active_tab":null,"theme":"classic"}"#).unwrap();
        assert!(session.telex_enabled);
    }

    #[test]
    fn uses_the_configured_download_directory() {
        #[cfg(target_os = "windows")]
        assert_eq!(
            downloads_directory(),
            Some(std::path::PathBuf::from(r"D:\Chromee\file"))
        );

        #[cfg(not(target_os = "windows"))]
        assert_eq!(downloads_directory(), dirs::download_dir());
    }

    #[test]
    fn keeps_downloads_as_a_right_aligned_popup_without_expanding_the_toolbar() {
        let bounds = download_panel_bounds(PhysicalSize::new(1120, 780), 1.0);
        assert_eq!(
            bounds.position.to_physical(1.0),
            PhysicalPosition::new(748, 96)
        );
        assert_eq!(
            bounds.size.to_physical::<u32>(1.0),
            PhysicalSize::new(360, 430)
        );

        let small_bounds = download_panel_bounds(PhysicalSize::new(300, 220), 1.0);
        assert_eq!(
            small_bounds.position.to_physical(1.0),
            PhysicalPosition::new(12, 96)
        );
        assert_eq!(
            small_bounds.size.to_physical::<u32>(1.0),
            PhysicalSize::new(276, 112)
        );
    }
}
