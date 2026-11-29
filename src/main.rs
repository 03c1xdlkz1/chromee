use serde::{Deserialize, Serialize};
use std::{fs, path::PathBuf};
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
const START_URL: &str = "https://www.google.com";
const MAX_LIVE_TABS: usize = 2;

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
}

#[derive(Debug)]
enum UserEvent {
    Ui(String),
    PageUrl { id: u64, url: String },
    PageTitle { id: u64, title: String },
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
}

#[derive(Debug, Deserialize, Serialize)]
struct SavedTab {
    id: u64,
    title: String,
    url: String,
}

struct Browser {
    window: Option<Window>,
    toolbar: Option<WebView>,
    tabs: Vec<Tab>,
    active_tab: Option<u64>,
    next_tab_id: u64,
    usage_clock: u64,
    modifiers: ModifiersState,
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
        let toolbar_height = (TOOLBAR_HEIGHT as f64 * scale) as u32;
        let proxy_for_url = self.proxy.clone();
        let proxy_for_title = self.proxy.clone();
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

    fn restore_session(&mut self, session: SavedSession) {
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

    fn resize_webviews(&self, size: PhysicalSize<u32>) {
        let Some(window) = self.window.as_ref() else {
            return;
        };
        let toolbar_height = (TOOLBAR_HEIGHT as f64 * window.scale_factor()) as u32;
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
    tabs: Vec<ToolbarTab>,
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
.tabs{height:42px;display:flex;align-items:center;gap:6px;padding:5px 10px 0;overflow:hidden}
.tab{height:34px;min-width:100px;max-width:210px;padding:0 10px;border:0;border-radius:9px 9px 0 0;background:#e6eaf1;color:#384455;display:flex;align-items:center;gap:8px;cursor:pointer}
.tab.active{background:#fff;color:#111827}.tab span{overflow:hidden;text-overflow:ellipsis;white-space:nowrap;flex:1}
.close{border:0;background:transparent;color:#738095;font-size:17px;cursor:pointer}
.new{width:30px;height:30px;border:0;background:transparent;font-size:22px;color:#516074;cursor:pointer}
.bar{height:54px;padding:7px 12px;display:flex;align-items:center;gap:7px;background:#fff}
.nav{width:34px;height:34px;border:0;border-radius:50%;background:#f2f4f8;color:#354052;font-size:17px;cursor:pointer}
form{display:flex;align-items:center;flex:1;height:36px;border-radius:18px;background:#f2f4f8;padding:0 12px}
input{width:100%;border:0;outline:0;background:transparent;color:#1d2735;font:14px system-ui}
button:hover{filter:brightness(.94)}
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
</div>
<script>
function send(value){window.ipc.postMessage(JSON.stringify(value))}
document.getElementById('form').addEventListener('submit',e=>{e.preventDefault();send({action:'navigate',url:document.getElementById('address').value})});
window.setBrowserState=state=>{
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
    use super::{is_restorable_url, normalize_address, SavedSession, SavedTab};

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
        };
        let encoded = serde_json::to_vec(&session).unwrap();
        let decoded: SavedSession = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(decoded.active_tab, Some(7));
        assert_eq!(decoded.tabs[0].url, "https://example.com/");
    }
}
