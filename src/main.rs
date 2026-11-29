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

const TOOLBAR_HEIGHT: u32 = 96;
const DOWNLOADS_PANEL_HEIGHT: u32 = 260;
const MAX_DOWNLOAD_HISTORY: usize = 20;
const START_URL: &str = "https://www.google.com";
const MAX_LIVE_TABS: usize = 2;
const RELEASES_URL: &str = "https://github.com/03c1xdlkz1/chromee/releases/latest";
const RELEASE_API_URL: &str = "https://api.github.com/repos/03c1xdlkz1/chromee/releases/latest";
const THEMES: [&str; 5] = ["classic", "sakura", "starlight", "aurora", "sunset"];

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
}

#[derive(Debug)]
enum UserEvent {
    Ui(String),
    PageUrl { id: u64, url: String },
    PageTitle { id: u64, title: String },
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
    status: DownloadStatus,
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
    tabs: Vec<Tab>,
    active_tab: Option<u64>,
    next_tab_id: u64,
    usage_clock: u64,
    modifiers: ModifiersState,
    theme: String,
    update_message: Option<String>,
    update_available: bool,
    update_check_started: bool,
    downloads_open: bool,
    downloads: Vec<DownloadRecord>,
    download_ids: Arc<AtomicU64>,
    proxy: EventLoopProxy<UserEvent>,
}

impl Browser {
    fn new(proxy: EventLoopProxy<UserEvent>) -> Self {
        Self {
            window: None,
            toolbar: None,
            tabs: Vec::new(),
            active_tab: None,
            next_tab_id: 1,
            usage_clock: 0,
            modifiers: ModifiersState::empty(),
            theme: default_theme(),
            update_message: Some("Đang kiểm tra cập nhật...".to_owned()),
            update_available: false,
            update_check_started: false,
            downloads_open: false,
            downloads: Vec::new(),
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

    fn create_tab_webview(&self, id: u64, url: &str) -> Option<WebView> {
        let window = self.window.as_ref()?;
        let size = window.inner_size();
        let scale = window.scale_factor();
        let toolbar_height = self.toolbar_height(scale);
        let proxy_for_url = self.proxy.clone();
        let proxy_for_title = self.proxy.clone();
        let proxy_for_download = self.proxy.clone();
        let proxy_for_download_completion = self.proxy.clone();
        let download_ids = Arc::clone(&self.download_ids);
        let builder = WebViewBuilder::new()
            .with_bounds(page_bounds(size, toolbar_height))
            .with_visible(false)
            .with_url(url)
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
                if let Err(error) = proxy_for_download_completion.send_event(
                    UserEvent::DownloadCompleted { url, path, success },
                ) {
                    eprintln!("Could not record browser download completion: {error}");
                }
            });

        match builder.build_as_child(window) {
            Ok(webview) => Some(webview),
            Err(error) => {
                eprintln!("Could not create browser tab: {error}");
                None
            }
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
                if let Some(window) = self.window.as_ref() {
                    self.resize_webviews(window.inner_size());
                }
                self.update_toolbar();
            }
            UiAction::OpenDownload { id } => self.open_download(id),
            UiAction::OpenDownloadsFolder => self.open_downloads_folder(),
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
            update_message: self.update_message.clone(),
            update_available: self.update_available,
            downloads_open: self.downloads_open,
            downloads: self
                .downloads
                .iter()
                .map(|download| ToolbarDownload {
                    id: download.id,
                    name: download.name.clone(),
                    status: match download.status {
                        DownloadStatus::InProgress => "in_progress",
                        DownloadStatus::Complete => "complete",
                        DownloadStatus::Failed => "failed",
                    },
                })
                .collect(),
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

    fn restore_downloads(&mut self) {
        let Some(downloads) = load_downloads() else {
            return;
        };
        let max_id = downloads.iter().map(|download| download.id).max().unwrap_or(0);
        self.download_ids
            .store(max_id.saturating_add(1).max(1), Ordering::Relaxed);
        self.downloads = downloads
            .into_iter()
            .map(|mut download| {
                if download.status == DownloadStatus::InProgress {
                    download.status = DownloadStatus::Failed;
                }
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
                && (path.as_ref().is_some_and(|path| path == &download.path)
                    || download.url == url)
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

    fn toolbar_height(&self, scale: f64) -> u32 {
        let logical_height = TOOLBAR_HEIGHT
            + if self.downloads_open {
                DOWNLOADS_PANEL_HEIGHT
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
        let toolbar = WebViewBuilder::new()
            .with_html(TOOLBAR_HTML)
            .with_bounds(toolbar_bounds(size, toolbar_height))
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
    update_message: Option<String>,
    update_available: bool,
    downloads_open: bool,
    downloads: Vec<ToolbarDownload>,
    tabs: Vec<ToolbarTab>,
}

#[derive(Serialize)]
struct ToolbarDownload {
    id: u64,
    name: String,
    status: &'static str,
}

#[derive(Serialize)]
struct ToolbarTab {
    id: u64,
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

fn download_name(url: &str, id: u64, suggested_name: Option<&str>) -> String {
    let filename = suggested_name
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            Url::parse(url)
                .ok()
                .and_then(|url| {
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
    let directory = downloads_directory()
        .ok_or_else(|| "downloads directory is unavailable".to_owned())?;
    fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
    let directory = directory.canonicalize().map_err(|error| error.to_string())?;
    let original_name = download_name(url, id, suggested_name);
    let (stem, extension) = {
        let filename = Path::new(&original_name);
        (
            filename
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or("download"),
            filename.extension().and_then(|extension| extension.to_str()),
        )
    };
    let reserved_windows_name = matches!(
        stem.to_ascii_uppercase().as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "COM1" | "COM2" | "COM3" | "COM4" | "COM5"
            | "COM6" | "COM7" | "COM8" | "COM9" | "LPT1" | "LPT2" | "LPT3" | "LPT4"
            | "LPT5" | "LPT6" | "LPT7" | "LPT8" | "LPT9"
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
.downloads-panel{height:260px;padding:12px 16px;background:#20231f;color:#f5f5f2;overflow:auto}
.downloads-panel[hidden]{display:none}
.downloads-heading{display:flex;align-items:center;justify-content:space-between;margin-bottom:8px;font-size:14px;font-weight:650}
.downloads-folder{border:0;background:transparent;color:#a8c7fa;font:12px system-ui;cursor:pointer}
.download-row{min-height:44px;display:flex;align-items:center;gap:12px;padding:6px 4px;border-top:1px solid #383b37}
.download-icon{width:28px;height:28px;border-radius:50%;display:grid;place-items:center;background:#343832;color:#d9e2d4}
.download-details{min-width:0;flex:1}
.download-name{overflow:hidden;text-overflow:ellipsis;white-space:nowrap;font-size:13px}
.download-status{color:#afb5ac;font-size:11px}
.download-open{border:0;border-radius:7px;background:#3a4237;color:#e8f0e2;padding:6px 10px;cursor:pointer}
.downloads-empty{padding:18px 4px;color:#afb5ac;text-align:center}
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
<span class="status" id="updateMessage"></span>
<button class="update" id="updateButton" hidden onclick="send({action:'open_update'})">Cập nhật</button>
<button class="downloads-toggle" id="downloadsToggle" onclick="send({action:'toggle_downloads'})" title="Tải xuống gần đây" aria-label="Tải xuống gần đây">↓</button>
</div>
<section class="downloads-panel" id="downloadsPanel" hidden>
<div class="downloads-heading"><span>Tải xuống gần đây</span><button class="downloads-folder" onclick="send({action:'open_downloads_folder'})">Mở thư mục tải xuống</button></div>
<div id="downloadsList"></div>
</section>
<script>
function send(value){window.ipc.postMessage(JSON.stringify(value))}
document.getElementById('form').addEventListener('submit',e=>{e.preventDefault();send({action:'navigate',url:document.getElementById('address').value})});
document.getElementById('theme').addEventListener('change',e=>send({action:'set_theme',theme:e.target.value}));
window.setBrowserState=state=>{
 document.body.dataset.theme=state.theme;
 document.getElementById('theme').value=state.theme;
 document.getElementById('updateMessage').textContent=state.updateMessage||'';
 const updateButton=document.getElementById('updateButton');
 updateButton.hidden=!state.updateAvailable;
 const downloadsPanel=document.getElementById('downloadsPanel');
 downloadsPanel.hidden=!state.downloads_open;
 document.getElementById('downloadsToggle').setAttribute('aria-expanded',String(state.downloads_open));
 const downloadsList=document.getElementById('downloadsList');downloadsList.replaceChildren();
 if(state.downloads.length===0){
  const empty=document.createElement('div');empty.className='downloads-empty';empty.textContent='Chưa có nội dung tải xuống';downloadsList.append(empty);
 }else for(const item of state.downloads){
  const row=document.createElement('div');row.className='download-row';
  const icon=document.createElement('span');icon.className='download-icon';icon.textContent='↓';
  const details=document.createElement('div');details.className='download-details';
  const name=document.createElement('div');name.className='download-name';name.textContent=item.name;
  const status=document.createElement('div');status.className='download-status';
  status.textContent=item.status==='complete'?'Đã tải xuống':item.status==='in_progress'?'Đang tải xuống':'Tải xuống không thành công';
  details.append(name,status);row.append(icon,details);
  if(item.status==='complete'){
   const open=document.createElement('button');open.className='download-open';open.textContent='Mở';
   open.onclick=()=>send({action:'open_download',id:item.id});row.append(open);
  }
  downloadsList.append(row);
 }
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
        download_name, downloads_directory, is_newer_version, is_restorable_url,
        is_supported_theme, normalize_address, DownloadRecord, DownloadStatus, SavedSession,
        SavedTab,
    };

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
        };
        let encoded = serde_json::to_vec(&session).unwrap();
        let decoded: SavedSession = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(decoded.active_tab, Some(7));
        assert_eq!(decoded.tabs[0].url, "https://example.com/");
        assert_eq!(decoded.theme, "sakura");
        assert!(is_supported_theme(&decoded.theme));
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
            status: DownloadStatus::Complete,
        };
        let encoded = serde_json::to_vec(&record).unwrap();
        let decoded: DownloadRecord = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(decoded.status, DownloadStatus::Complete);
        assert_eq!(decoded.path, record.path);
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
}
